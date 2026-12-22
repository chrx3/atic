//! Elegir varias reuniones en la lista y hacer algo con todas: la selección
//! (⌘clic, ⇧clic, ⌘A, ⇧↑/↓), la barra que ocupa el lugar de la fila de orden y
//! la exportación a una carpeta. Lo que se decide sin dibujar está en `picks`;
//! eliminar y «Deshacer», en `actions`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atic_core::{Recording, RecordingStatus};
use gpui::{
    actions, anchored, deferred, div, prelude::*, px, Anchor, AnyElement, App, ClickEvent, Context,
    KeyBinding, Modifiers, PathPromptOptions, SharedString, Window,
};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use super::data::{self, Source};
use super::export::{self, Format};
use super::picks::{self, Blocker, Facts, Picks};
use super::{hsla, pipeline, MeetingsView, KEY_CONTEXT, SURFACE_ON};
use crate::i18n::{t, tf};

actions!(meetings_pick, [PickAll, PickPrev, PickNext, PickCancel]);

pub(super) fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    // En un campo de texto ⌘A es suyo: su contexto va más adentro.
    cx.bind_keys([
        KeyBinding::new(&crate::keymap::primary("ctrl-a"), PickAll, context),
        KeyBinding::new("shift-up", PickPrev, context),
        KeyBinding::new("shift-down", PickNext, context),
        KeyBinding::new("escape", PickCancel, context),
    ]);
}

/// El alto de la barra: el del chip de orden, así la lista no se mueve.
const BAR_H: f32 = 32.0;
/// El menú de formatos.
const MENU_W: f32 = 200.0;

#[derive(Default)]
pub(super) struct Multi {
    picks: Picks,
    export_open: bool,
    /// El menú se cerró con un clic afuera: el mismo clic sobre su botón no lo reabre.
    export_closed: Option<Instant>,
    /// Hay una exportación en marcha (o su diálogo abierto).
    exporting: bool,
    /// La selección de muestra (`lista+varias`) se pone una sola vez.
    demo_done: bool,
}

impl MeetingsView {
    /// ¿Se está eligiendo? (Hay alguna elegida.)
    pub(super) fn picking(&self) -> bool {
        !self.multi.picks.is_empty()
    }

    pub(super) fn picked(&self, id: &str) -> bool {
        self.multi.picks.contains(id)
    }

    fn visible_ids(&self) -> Vec<String> {
        self.visible_rows().iter().filter_map(|&ix| self.items.get(ix)).map(|r| r.id.clone()).collect()
    }

    /// La abierta, si se ve.
    fn open_visible(&self) -> Option<String> {
        let ix = self.selected.filter(|ix| self.visible_rows().contains(ix))?;
        self.items.get(ix).map(|r| r.id.clone())
    }

    /// Un clic en una fila. `true` si eligió o soltó (con ⌘, con ⇧ o mientras
    /// se elige): el detalle sigue mostrando la abierta.
    pub(super) fn click_picks(&mut self, id: &str, modifiers: Modifiers, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let primary = crate::keymap::primary_held(&modifiers);
        if !(modifiers.shift || primary || self.picking()) {
            return false;
        }
        let visible = self.visible_ids();
        let open = self.open_visible();
        if modifiers.shift {
            self.multi.picks.range(&visible, id, open.as_deref());
        } else {
            self.multi.picks.toggle(id, open.as_deref());
        }
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// «Elegir varias», del menú ⋯: el atajo no se descubre solo.
    pub(super) fn pick_from_menu(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.multi.picks.add(id);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// ↑/↓ mientras se elige: ⇧ sigue desde la fila a la que se llegó.
    pub(super) fn pick_follow(&mut self, ix: usize) {
        if let Some(rec) = self.items.get(ix) {
            self.multi.picks.point_at(&rec.id);
        }
    }

    pub(super) fn stop_picking(&mut self) {
        self.multi.picks.clear();
        self.multi.export_open = false;
    }

    /// Se llama al dibujar: lo que ya no se ve (una búsqueda, una eliminada)
    /// sale de la selección.
    pub(super) fn sync_multi(&mut self, cx: &mut Context<Self>) {
        if !self.multi.demo_done && data::demo_picks() {
            self.pick_demo();
        }
        if self.picking() {
            let visible = self.visible_ids();
            let seen: HashSet<&str> = visible.iter().map(String::as_str).collect();
            self.multi.picks.retain(&seen);
        }
        if !self.picking() {
            self.multi.export_open = false;
        }
        // Con los ajustes encima el aviso no se ve: la cuenta de «Deshacer» sigue.
        if self.settings.is_some() {
            self.hold_undo(false, cx);
        }
    }

    /// Tres elegidas para revisar en una captura: las dos primeras y otra sin
    /// transcribir.
    fn pick_demo(&mut self) {
        let rows = self.visible_rows();
        if rows.len() < 3 {
            return;
        }
        let third = rows[2..]
            .iter()
            .copied()
            .find(|&ix| self.items[ix].status == RecordingStatus::Recorded)
            .unwrap_or(rows[2]);
        let ids: Vec<String> = [rows[0], rows[1], third].iter().map(|&ix| self.items[ix].id.clone()).collect();
        for id in ids {
            self.multi.picks.add(&id);
        }
        self.multi.demo_done = true;
    }

    // --- Lo que se sabe de cada una ---

    /// `listed`: las que corren o esperan en la cola de transcripción.
    fn facts(&self, rec: &Recording, listed: &HashSet<String>, cx: &App) -> Facts {
        let demo = self.source.as_ref().is_some_and(|s| s.paths().is_none());
        let queued = pipeline::queued(&rec.id) || (demo && rec.id == data::DEMO_QUEUED);
        let transcript = match rec.status {
            RecordingStatus::Transcribed | RecordingStatus::Summarized | RecordingStatus::Summarizing => true,
            RecordingStatus::Recorded | RecordingStatus::Transcribing => false,
            // Con error puede haber quedado una transcripción anterior.
            RecordingStatus::Error => self
                .source
                .as_ref()
                .and_then(|s| s.paths())
                .is_some_and(|paths| paths.transcript_path(&rec.id).exists()),
        };
        Facts {
            audio: rec.mic_path.is_some() || rec.system_path.is_some(),
            transcript,
            queued,
            running: queued
                || listed.contains(&rec.id)
                || self.has_job(&rec.id)
                || self.studio.read(cx).job(&rec.id).is_some(),
            busy: pipeline::busy(rec.status),
        }
    }

    /// Las de `rows` que pasan `keep`, con lo que se sabe de cada una.
    fn facts_of(&self, rows: &[usize], keep: impl Fn(&str) -> bool, cx: &App) -> Vec<(usize, Facts)> {
        let listed: HashSet<String> = pipeline::transcriptions().into_iter().collect();
        rows.iter()
            .filter_map(|&ix| {
                let rec = self.items.get(ix)?;
                keep(&rec.id).then(|| (ix, self.facts(rec, &listed, cx)))
            })
            .collect()
    }

    /// Las elegidas, en el orden que se ven.
    fn picked_facts(&self, cx: &App) -> Vec<(usize, Facts)> {
        self.facts_of(self.visible_rows(), |id| self.picked(id), cx)
    }

    /// De `ids`, las que hoy se pueden eliminar: nada las está escribiendo.
    pub(super) fn deletable(&self, ids: &[String], cx: &App) -> HashSet<String> {
        let all: Vec<usize> = (0..self.items.len()).collect();
        self.facts_of(&all, |id| ids.iter().any(|wanted| wanted == id), cx)
            .into_iter()
            .filter(|(_, facts)| facts.can_delete())
            .map(|(ix, _)| self.items[ix].id.clone())
            .collect()
    }

    /// Las elegidas cuyo dato cumple `keep`.
    fn picked_ids(&self, keep: impl Fn(Facts) -> bool, cx: &App) -> Vec<String> {
        self.picked_facts(cx)
            .into_iter()
            .filter(|&(_, facts)| keep(facts))
            .map(|(ix, _)| self.items[ix].id.clone())
            .collect()
    }

    // --- Teclado ---

    fn pick_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keys_free(window) {
            cx.propagate();
            return;
        }
        let visible = self.visible_ids();
        let open = self.open_visible();
        self.multi.picks.all(&visible, open.as_deref());
        cx.notify();
    }

    fn pick_step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keys_free(window) {
            cx.propagate();
            return;
        }
        let visible = self.visible_ids();
        let open = self.open_visible();
        let reached = self.multi.picks.extend(&visible, delta, open.as_deref());
        if let Some(ix) = reached.and_then(|id| self.index_of(&id)) {
            self.keep_row_in_view(ix);
        }
        cx.notify();
    }

    /// Esc: primero cierra el menú de formatos y después suelta todo.
    fn pick_cancel(&mut self, cx: &mut Context<Self>) {
        if self.multi.export_open {
            self.multi.export_open = false;
        } else if self.picking() && self.settings.is_none() {
            self.stop_picking();
        } else {
            cx.propagate();
            return;
        }
        cx.notify();
    }

    pub(super) fn multi_actions(el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_action(cx.listener(|v, _: &PickAll, window, cx| v.pick_all(window, cx)))
            .on_action(cx.listener(|v, _: &PickPrev, window, cx| v.pick_step(-1, window, cx)))
            .on_action(cx.listener(|v, _: &PickNext, window, cx| v.pick_step(1, window, cx)))
            .on_action(cx.listener(|v, _: &PickCancel, _, cx| v.pick_cancel(cx)))
    }

    // --- Lo que se hace con todas ---

    fn transcribe_picked(&mut self, cx: &mut Context<Self>) {
        // Esperan su turno en la cola, a lo más dos a la vez.
        for id in self.picked_ids(Facts::can_transcribe, cx) {
            self.start_transcribe_auto(id, cx);
        }
        cx.notify();
    }

    fn unqueue_picked(&mut self, cx: &mut Context<Self>) {
        for id in self.picked_ids(|facts| facts.queued, cx) {
            pipeline::unqueue(&id);
        }
        cx.notify();
    }

    pub(super) fn delete_picked(&mut self, cx: &mut Context<Self>) {
        let ids = self.picked_ids(|_| true, cx);
        self.stop_picking();
        self.delete_many(ids, cx);
        cx.notify();
    }

    pub(super) fn toggle_pick_export(&mut self, cx: &mut Context<Self>) {
        let just_closed = self.multi.export_closed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(250));
        let can = !self.multi.exporting && self.picked_facts(cx).iter().any(|(_, facts)| facts.can_export());
        self.multi.export_open = !self.multi.export_open && !just_closed && can;
        cx.notify();
    }

    /// Pide una carpeta una sola vez y escribe ahí un archivo por reunión.
    fn export_picked(&mut self, format: Format, cx: &mut Context<Self>) {
        self.multi.export_open = false;
        if self.multi.exporting {
            return;
        }
        // `Source` no se clona: se arma otra igual (son solo rutas).
        let source = match self.source.as_ref() {
            Some(source) => match source.paths() {
                Some(paths) => Source::Atic(paths.clone()),
                None => Source::Demo,
            },
            None => return,
        };
        let recordings: Vec<Recording> =
            self.picked_facts(cx).into_iter().map(|(ix, _)| self.items[ix].clone()).collect();
        if recordings.is_empty() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("pill.meetings.pick.exportHere").into()),
        });
        self.multi.exporting = true;
        cx.spawn(async move |this, cx| {
            // Si el diálogo falla, a Descargas (y se avisa).
            let (dir, fallback) = match picked.await {
                Ok(Ok(Some(paths))) => (paths.into_iter().next(), false),
                Ok(Ok(None)) => (None, false),
                _ => (Some(super::actions::downloads_dir()), true),
            };
            let Some(dir) = dir else {
                let _ = this.update(cx, |view, cx| {
                    view.multi.exporting = false;
                    cx.notify();
                });
                return;
            };
            let _ = this.update(cx, |view, cx| view.toast(t("pill.meetings.pick.exporting"), None, cx));
            let done = cx.background_spawn(async move { write_all(&source, &recordings, format, &dir) }).await;
            let _ = this.update(cx, |view, cx| {
                view.multi.exporting = false;
                let mut text = match (done.written.len(), done.failed) {
                    (0, _) => tf("page.meetings.exportFail", &[("error", &done.error.unwrap_or_default())]),
                    (1, 0) => t("pill.meetings.pick.exportedOne").to_string(),
                    (n, 0) => tf("pill.meetings.pick.exported", &[("count", &n)]),
                    (n, failed) => tf("pill.meetings.pick.exportedSome", &[("count", &n), ("failed", &failed)]),
                };
                if fallback && !done.written.is_empty() {
                    text = format!("{text} {}", t("pill.meetings.pick.inDownloads"));
                }
                view.toast(text, done.written.into_iter().next(), cx);
            });
        })
        .detach();
        cx.notify();
    }

    // --- Dibujo ---

    /// «3 elegidas» y lo que se hace con ellas, donde va la fila de orden.
    pub(super) fn pick_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let facts: Vec<Facts> = self.picked_facts(cx).into_iter().map(|(_, facts)| facts).collect();
        let count = self.multi.picks.len();
        let label: SharedString = match count {
            1 => t("pill.meetings.pick.countOne").into(),
            n => tf("pill.meetings.pick.count", &[("count", &n)]).into(),
        };
        let transcribe_tip: SharedString = match picks::transcribe_blocker(&facts) {
            None => {
                let ready = facts.iter().filter(|f| f.can_transcribe()).count();
                tf("pill.meetings.pick.transcribe", &[("count", &ready)]).into()
            }
            Some(Blocker::Done) => t("pill.meetings.pick.alreadyTranscribed").into(),
            Some(Blocker::Waiting) => t("pill.meetings.pick.alreadyWaiting").into(),
            Some(Blocker::NoAudio) => t("pill.meetings.pick.noAudio").into(),
        };
        let can_transcribe = facts.iter().any(|f| f.can_transcribe());
        let queued = facts.iter().any(|f| f.queued);
        let can_export = !self.multi.exporting && facts.iter().any(|f| f.can_export());
        let export_tip = if facts.iter().any(|f| f.can_export()) {
            crate::keymap::hint(t("pill.meetings.pick.export"))
        } else {
            t("pill.meetings.pick.nothingToExport")
        };
        let can_delete = facts.iter().any(|f| f.can_delete());
        let delete_tip = if can_delete { t("pill.meetings.pick.delete") } else { t("pill.meetings.pick.inUseAll") };
        // Todo botón devuelve el teclado a la lista: si la barra se va, ⌘Z
        // tiene que seguir llegando.
        let button = |id: &'static str, icon: &'static str| gpui_m3::IconButton::new(id, icon).size(px(BAR_H));

        let export_open = self.multi.export_open;
        let export = div()
            .relative()
            .child(
                button("meetings-pick-export", "icons/download.svg")
                    .disabled(!can_export)
                    .when(export_open, |el| el.selected(true))
                    .when(!export_open, |el| el.tooltip(export_tip))
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.toggle_pick_export(cx);
                    })),
            )
            .when(export_open, |el| el.child(self.pick_export_menu(cx)));

        let bar = div()
            .h(px(BAR_H))
            .w_full()
            .pl(px(12.))
            .flex()
            .items_center()
            .map(|el| match crate::theme::expressive() {
                Some(theme) => el.rounded_full().bg(theme.control2).font_family(theme.font),
                None => el.rounded(px(BAR_H / 2.)).bg(hsla(SURFACE_ON)),
            })
            .child(div().flex_1().min_w_0().truncate().type_style(type_scale::LABEL_LARGE).child(label))
            .child(
                button("meetings-pick-transcribe", "icons/audio-lines.svg")
                    .disabled(!can_transcribe)
                    .tooltip(transcribe_tip)
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.transcribe_picked(cx);
                    })),
            )
            .when(queued, |el| {
                el.child(
                    button("meetings-pick-unqueue", "icons/circle-x.svg")
                        .tooltip(t("pill.meetings.pick.unqueue"))
                        .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                            window.focus(&v.focus, cx);
                            v.unqueue_picked(cx);
                        })),
                )
            })
            .child(export)
            .child(
                button("meetings-pick-delete", "icons/trash.svg")
                    .disabled(!can_delete)
                    .tooltip(delete_tip)
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.delete_picked(cx);
                    })),
            )
            .child(
                button("meetings-pick-close", "icons/x.svg")
                    .tooltip(t("pill.meetings.pick.close"))
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.stop_picking();
                        cx.notify();
                    })),
            );
        div().flex_none().px(px(8.)).pt(px(8.)).child(bar).into_any_element()
    }

    /// Los formatos, colgando del botón de exportar.
    fn pick_export_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut menu = gpui_m3::Menu::new("meetings-pick-export-menu")
            .origin(Anchor::TopRight)
            .width(MENU_W)
            .section(t("pill.meetings.pick.exportAs"));
        for (n, format) in Format::ALL.into_iter().enumerate() {
            menu = menu.item(
                gpui_m3::MenuItem::new(("meetings-pick-format", n), format.label()).on_click(cx.listener(
                    move |v, _: &ClickEvent, window, cx| {
                        window.focus(&v.focus, cx);
                        v.export_picked(format, cx);
                    },
                )),
            );
        }
        let panel = div()
            .id("meetings-pick-export-panel")
            .occlude()
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                v.multi.export_open = false;
                v.multi.export_closed = Some(Instant::now());
                cx.notify();
            }))
            .child(menu);
        div()
            .absolute()
            .top(px(BAR_H + 4.))
            .right_0()
            .child(deferred(anchored().anchor(Anchor::TopRight).snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2))
            .into_any_element()
    }
}

// --- Exportar ------------------------------------------------------------------------

#[derive(Default)]
struct Exported {
    written: Vec<PathBuf>,
    failed: usize,
    /// El primer error, para cuando no salió ninguna.
    error: Option<String>,
}

/// Un archivo por reunión (en un hilo aparte). Un fallo no detiene a las demás.
fn write_all(source: &Source, recordings: &[Recording], format: Format, dir: &Path) -> Exported {
    let mut done = Exported::default();
    for recording in recordings {
        match write_one(source, recording, format, dir) {
            Ok(path) => done.written.push(path),
            Err(error) => {
                done.failed += 1;
                done.error.get_or_insert(error.to_string());
            }
        }
    }
    done
}

fn write_one(source: &Source, recording: &Recording, format: Format, dir: &Path) -> anyhow::Result<PathBuf> {
    let transcript = source.transcript(&recording.id)?;
    let summary = source.summary(&recording.id)?;
    if transcript.is_none() && summary.is_none() {
        anyhow::bail!(t("pill.meetings.export.nothing"));
    }
    // El nombre se aparta antes de escribir: nunca sobre un archivo que estaba.
    let path = picks::reserve(dir, &export::file_name(&recording.title, format))?;
    let document = export::Document { recording, transcript: transcript.as_ref(), summary: summary.as_ref() };
    export::write(&document, format, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })
}
