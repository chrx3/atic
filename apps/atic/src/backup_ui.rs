//! La copia en carpeta en Ajustes → General: lo que dice su tarjeta (puro, ver
//! [`card`]) y cómo se dibuja. El estado y el disco están en `backup.rs`; la
//! tarjeta y el selector son los mismos del traspaso (`migrate_ui.rs`).

use atic_core::migrate::Selection;
use chrono::{DateTime, Utc};
use gpui::{div, prelude::*, px, ClickEvent, Context, PathPromptOptions, Window};

use crate::backup::{Reason, Review, Stage, Task};
use crate::general_settings::GeneralPane;
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, card as tile_card, heading, row};
use crate::migrate::{self, Preview, Tally};
use crate::migrate_ui::{
    action_button, action_row, ask_lines, ask_warnings, blocked, card_body, countable, fraction, line, listed, picker,
    progress_text, size_text, warn, Card, PickIds,
};

/// Lo que se puede tocar en la tarjeta de la copia.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Import,
    /// Volver a mirar el espacio, Flip y si hay un traspaso.
    Recheck,
    Cancel,
    Dismiss,
    /// Mostrar la copia en su carpeta.
    Reveal,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Import => t("pill.backup.import"),
            Action::Recheck => t("pill.migrate.recheck"),
            Action::Cancel => t("pill.kvm.cancel"),
            Action::Dismiss => t("pill.migrate.ok"),
            Action::Reveal if cfg!(target_os = "macos") => t("pill.backup.revealFinder"),
            Action::Reveal => t("pill.backup.revealExplorer"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Action::Import => "backup-import",
            Action::Recheck => "backup-recheck",
            Action::Cancel => "backup-cancel",
            Action::Dismiss => "backup-dismiss",
            Action::Reveal => "backup-reveal",
        }
    }

    /// Lo principal va lleno.
    fn primary(self) -> bool {
        matches!(self, Action::Import)
    }
}

fn review_card(review: &Review, now: DateTime<Utc>) -> Card<Action> {
    let backup = &review.backup;
    let date = backup.created_at.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string();
    let title = tf("pill.backup.reviewTitle", &[("name", &backup.computer), ("date", &date)]);
    let mut lines = vec![line(tf("pill.backup.brings", &[("list", &listed(Tally::of(&backup.items)))]))];
    let ask = review.ask(now);
    let mut actions = vec![Action::Cancel];
    if ask.arriving.is_empty() {
        // Nada elegido, o ya está todo aquí.
        let already = countable(ask.already);
        if !already.is_empty() {
            lines.push(line(tf("pill.migrate.already", &[("list", &listed(already))])));
        }
        lines.push(line(t("pill.backup.nothingNew")));
    } else {
        lines.extend(ask_lines(&ask));
        lines.extend(ask_warnings(&ask, Action::Import.label()));
        if review.busy {
            lines.push(warn(t("pill.backup.busy")));
        }
        actions.push(if review.busy || blocked(&ask) { Action::Recheck } else { Action::Import });
    }
    Card { title, lines, progress: None, actions }
}

/// Lo que dice la tarjeta de la copia en cada momento.
pub fn card(stage: &Stage, now: DateTime<Utc>) -> Card<Action> {
    let mut card = Card { title: String::new(), lines: Vec::new(), progress: None, actions: Vec::new() };
    let going = |task| {
        t(match task {
            Task::Save => "pill.backup.savingTitle",
            Task::Load => "pill.backup.loadingTitle",
        })
        .to_string()
    };
    match stage {
        Stage::Preparing(task) => {
            card.title = going(*task);
            card.lines.push(line(t(match task {
                Task::Save => "pill.migrate.preparing",
                Task::Load => "pill.backup.reading",
            })));
            card.actions.push(Action::Cancel);
        }
        Stage::Review(review) => return review_card(review, now),
        Stage::Copying { task, progress, stopping } => {
            let p = progress;
            card.title = going(*task);
            card.lines.push(line(progress_text(p.done, p.total, p.bytes, p.total_bytes, 0)));
            card.progress = Some(fraction(p.done, p.total, p.bytes, p.total_bytes));
            if *stopping {
                card.lines.push(line(t("pill.backup.stopping")));
            } else {
                card.actions.push(Action::Cancel);
            }
        }
        Stage::Done { task, moved, summary, board_skipped, folder } => {
            let saving = *task == Task::Save;
            card.title = t(match task {
                _ if summary.cancelled => "pill.backup.cancelledTitle",
                Task::Save => "pill.backup.savedTitle",
                Task::Load => "pill.backup.loadedTitle",
            })
            .to_string();
            if summary.cancelled {
                card.lines.push(line(t("pill.backup.cancelledLine")));
            } else if summary.passed > 0 {
                let key = if saving { "pill.backup.saved" } else { "pill.migrate.arrived" };
                card.lines.push(line(tf(key, &[("list", &listed(*moved))])));
            } else if summary.failed == 0 {
                // Todo estaba ya, o no había nada que guardar.
                let key = match (saving, moved.is_empty()) {
                    (false, _) => "pill.backup.nothingNew",
                    (true, false) => "pill.backup.upToDate",
                    (true, true) => "pill.migrate.none",
                };
                card.lines.push(line(t(key)));
            }
            if summary.failed > 0 {
                card.lines.push(warn(t(if saving { "pill.backup.saveFailedSome" } else { "pill.backup.loadFailedSome" })));
            }
            if *board_skipped {
                card.lines.push(warn(t("pill.backup.boardSkipped")));
            }
            if !saving && moved.settings {
                card.lines.push(line(t("pill.migrate.restart")));
            }
            if folder.is_some() {
                card.actions.push(Action::Reveal);
            }
            card.actions.push(Action::Dismiss);
        }
        Stage::Failed { task, reason } => {
            card.title = t(match task {
                Task::Save => "pill.backup.saveFailedTitle",
                Task::Load => "pill.backup.loadFailedTitle",
            })
            .to_string();
            card.lines.push(warn(match reason {
                Reason::Space(missing) => tf("pill.backup.reasonSpace", &[("size", &size_text(*missing))]),
                Reason::Busy => t("pill.backup.reasonBusy").to_string(),
                Reason::Read => t("pill.backup.reasonRead").to_string(),
                Reason::NotACopy => t("pill.backup.reasonNotCopy").to_string(),
                Reason::Empty => t("pill.backup.reasonEmpty").to_string(),
                Reason::Inside => t("pill.backup.reasonInside").to_string(),
                Reason::Write => t("pill.backup.reasonWrite").to_string(),
                Reason::Import => t("pill.backup.reasonImport").to_string(),
                Reason::Cleanup => t("pill.backup.reasonCleanup").to_string(),
                Reason::Core(message) => message.clone(),
            }));
            card.actions.push(Action::Dismiss);
        }
    }
    card
}

// --- El dibujo ----------------------------------------------------------------------

/// «Guardar una copia», antes de elegir la carpeta: qué hay y qué se lleva.
pub(crate) struct SaveDialog {
    /// `None` mientras se cuenta.
    pub preview: Option<Result<Preview, ()>>,
    pub selection: Selection,
}

const SAVE_IDS: PickIds = PickIds {
    meetings: "backup-save-meetings",
    captures: "backup-save-captures",
    texts: "backup-save-texts",
    board: "backup-save-board",
    settings: "backup-save-settings",
};

const LOAD_IDS: PickIds = PickIds {
    meetings: "backup-load-meetings",
    captures: "backup-load-captures",
    texts: "backup-load-texts",
    board: "backup-load-board",
    settings: "backup-load-settings",
};

fn choose_folder(prompt: &'static str, cx: &mut Context<GeneralPane>, then: impl FnOnce(std::path::PathBuf) + 'static) {
    let paths = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(t(prompt).into()) });
    cx.spawn(async move |pane, cx| {
        let Ok(Ok(Some(picked))) = paths.await else { return };
        let Some(folder) = picked.into_iter().next() else { return };
        then(folder);
        let _ = pane.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// El botón de una tarjeta: el toque va a `run` y se vuelve a dibujar.
fn tap(
    id: &'static str,
    label: &'static str,
    primary: bool,
    cx: &mut Context<GeneralPane>,
    run: impl Fn(&mut GeneralPane, &mut Context<GeneralPane>) + 'static,
) -> gpui::AnyElement {
    let click = cx.listener(move |pane: &mut GeneralPane, _: &ClickEvent, _: &mut Window, cx| {
        run(pane, cx);
        cx.notify();
    });
    action_button(id, label, primary, click)
}

impl GeneralPane {
    /// «Guardar…»: abre el diálogo y cuenta lo que hay, fuera del hilo de la ventana.
    pub(crate) fn open_save(&mut self, cx: &mut Context<Self>) {
        self.save_dialog = Some(SaveDialog { preview: None, selection: Preview::default().defaults() });
        cx.spawn(async move |pane, cx| {
            let preview = cx
                .background_executor()
                .spawn(async {
                    migrate::preview().map_err(|error| tracing::warn!(%error, "copia: no se pudo contar lo que hay"))
                })
                .await;
            let _ = pane.update(cx, |pane, cx| {
                if let Some(dialog) = pane.save_dialog.as_mut() {
                    dialog.preview = Some(preview);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn set_save_selection(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if let Some(dialog) = self.save_dialog.as_mut() {
            dialog.selection = selection;
            cx.notify();
        }
    }

    fn set_load_selection(&mut self, selection: Selection, cx: &mut Context<Self>) {
        crate::backup::select(selection);
        cx.notify();
    }

    /// Elegir la carpeta y guardar lo del diálogo.
    fn save_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.save_dialog.as_ref().map(|dialog| dialog.selection) else { return };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("pill.backup.chooseDest").into()),
        });
        cx.spawn(async move |pane, cx| {
            let Ok(Ok(Some(picked))) = paths.await else { return };
            let Some(folder) = picked.into_iter().next() else { return };
            crate::backup::save(selection, folder);
            let _ = pane.update(cx, |pane, cx| {
                pane.save_dialog = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// El diálogo de «Guardar una copia».
    fn save_block(&self, dialog: &SaveDialog, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut actions = vec![tap("backup-close", t("pill.kvm.cancel"), false, cx, |pane, _| pane.save_dialog = None)];
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        match &dialog.preview {
            None => lines.push(line(t("pill.migrate.counting"))),
            Some(Err(())) => lines.push(line(t("pill.migrate.reasonRead"))),
            Some(Ok(preview)) if preview.is_empty() => lines.push(line(t("pill.migrate.none"))),
            Some(Ok(preview)) => {
                lines.push(line(t("pill.migrate.copied")));
                rows = picker(
                    &SAVE_IDS,
                    preview,
                    dialog.selection,
                    true,
                    t("pill.backup.settingsHint"),
                    GeneralPane::set_save_selection,
                    cx,
                );
                if preview.picks_something(&dialog.selection) {
                    actions.push(tap("backup-save", t("pill.backup.pickFolder"), true, cx, |pane, cx| pane.save_to_folder(cx)));
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .child(card_body(t("pill.backup.saveTitle").to_string(), lines, None, Vec::new(), cx))
            .children(rows)
            .child(div().px(px(16.)).pb(px(12.)).child(action_row(actions)))
            .into_any_element()
    }

    /// La tarjeta de la copia que se está leyendo o haciendo.
    fn stage_block(&self, stage: &Stage, cx: &mut Context<Self>) -> gpui::AnyElement {
        let card = card(stage, Utc::now());
        let folder = match stage {
            Stage::Done { folder, .. } => folder.clone(),
            _ => None,
        };
        let actions: Vec<gpui::AnyElement> = card
            .actions
            .iter()
            .map(|&action| {
                let folder = folder.clone();
                tap(action.id(), action.label(), action.primary(), cx, move |_, _| match action {
                    Action::Import => crate::backup::confirm(),
                    Action::Recheck => crate::backup::recheck(),
                    Action::Cancel | Action::Dismiss => crate::backup::cancel(),
                    Action::Reveal => {
                        if let Some(Err(error)) = folder.as_deref().map(crate::paths::reveal) {
                            tracing::warn!(%error, "copia: no se pudo mostrar la carpeta");
                        }
                    }
                })
            })
            .collect();
        let progress = card.progress.map(|value| ("backup-progress", value));
        let Stage::Review(review) = stage else {
            return card_body(card.title, card.lines, progress, actions, cx);
        };
        // Lo que se trae se elige antes de confirmar; los ajustes parten apagados.
        let preview = Preview::of(&review.backup.items, 0);
        let rows = picker(
            &LOAD_IDS,
            &preview,
            review.selection,
            false,
            t("pill.backup.loadSettingsHint"),
            GeneralPane::set_load_selection,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .child(card_body(card.title, card.lines, None, Vec::new(), cx))
            .children(rows)
            .child(div().px(px(16.)).pb(px(12.)).child(action_row(actions)))
            .into_any_element()
    }

    /// La sección «Llevar tus datos a otro equipo».
    pub(crate) fn backup_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let stage = crate::backup::view();
        let content = if let Some(dialog) = &self.save_dialog {
            tile_card().child(self.save_block(dialog, cx))
        } else if let Some(stage) = &stage {
            tile_card().child(self.stage_block(stage, cx))
        } else {
            // Con un traspaso andando no se puede empezar otra cosa.
            let busy = migrate::busy();
            let save = if busy {
                div().into_any_element()
            } else {
                button("backup-start-save".into(), t("pill.backup.save"), cx.listener(|pane: &mut GeneralPane, _: &ClickEvent, _, cx| pane.open_save(cx)))
            };
            let load = if busy {
                div().into_any_element()
            } else {
                button(
                    "backup-start-load".into(),
                    t("pill.backup.pickFolder"),
                    cx.listener(|_: &mut GeneralPane, _: &ClickEvent, _, cx| choose_folder("pill.backup.chooseSource", cx, crate::backup::load)),
                )
            };
            tile_card()
                .child(row(t("pill.backup.saveTitle"), t(if busy { "pill.backup.busy" } else { "pill.backup.saveHint" }), save))
                .child(row(t("pill.backup.loadTitle"), t(if busy { "pill.backup.busy" } else { "pill.backup.loadHint" }), load))
                .child(row(t("pill.backup.networkTitle"), t("pill.backup.networkHint"), div()))
        };
        div().flex().flex_col().child(heading(t("pill.backup.heading"))).child(content).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::Demo;
    use atic_core::backup::{Progress, Summary};

    fn text(card: &Card<Action>) -> String {
        card.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    fn done(task: Task, summary: Summary, moved: Tally) -> Stage {
        let folder = (task == Task::Save).then(|| "/disco/Atic copia".into());
        Stage::Done { task, moved, summary, board_skipped: false, folder }
    }

    fn review() -> Review {
        let Some(Stage::Review(review)) = Demo::Load.stage() else { panic!("sin copia de ejemplo") };
        review
    }

    #[test]
    fn la_copia_leida_dice_de_quien_es_y_pide_confirmar() {
        let mut review = review();
        let shown = card(&Stage::Review(review.clone()), Utc::now());
        assert!(shown.title.contains(migrate::DEMO_NAME));
        assert_eq!(shown.actions, [Action::Cancel, Action::Import]);
        // La limpieza de capturas se avisa con el nombre del botón.
        assert!(shown.lines.iter().any(|l| l.warn && l.text.contains(Action::Import.label())));
        review.busy = true;
        assert_eq!(card(&Stage::Review(review.clone()), Utc::now()).actions, [Action::Cancel, Action::Recheck]);
        review.busy = false;
        review.free = Some(0);
        assert_eq!(card(&Stage::Review(review.clone()), Utc::now()).actions, [Action::Cancel, Action::Recheck]);
        review.selection = Selection { meetings: None, captures: false, texts: false, board: false, settings: false };
        assert_eq!(card(&Stage::Review(review), Utc::now()).actions, [Action::Cancel]);
    }

    #[test]
    fn cancelando_no_queda_nada_que_tocar() {
        let progress = Progress { done: 1, total: 4, bytes: 25, total_bytes: 100 };
        let going = |stopping| card(&Stage::Copying { task: Task::Save, progress, stopping }, Utc::now());
        assert_eq!(going(false).actions, [Action::Cancel]);
        assert_eq!(going(false).progress, Some(0.25));
        assert!(going(true).actions.is_empty());
    }

    #[test]
    fn al_terminar_se_dice_que_quedo_y_la_copia_se_puede_mostrar() {
        let moved = Tally { meetings: 3, ..Tally::default() };
        let saved = card(&done(Task::Save, Summary { passed: 3, ..Summary::default() }, moved), Utc::now());
        assert_eq!(saved.actions, [Action::Reveal, Action::Dismiss]);
        assert!(text(&saved).contains('3'));
        let again = card(&done(Task::Save, Summary { already: 3, ..Summary::default() }, moved), Utc::now());
        assert_eq!(text(&again), t("pill.backup.upToDate"));
        let loaded = card(&done(Task::Load, Summary { already: 3, ..Summary::default() }, moved), Utc::now());
        assert_eq!(text(&loaded), t("pill.backup.nothingNew"));
        assert_eq!(loaded.actions, [Action::Dismiss]);
        let cut = card(&done(Task::Load, Summary { passed: 1, cancelled: true, ..Summary::default() }, moved), Utc::now());
        assert_eq!(cut.title, t("pill.backup.cancelledTitle"));
    }

    #[test]
    fn sin_espacio_se_dice_cuanto_falta() {
        let failed = Stage::Failed { task: Task::Save, reason: Reason::Space(3 << 30) };
        let shown = card(&failed, Utc::now());
        assert!(text(&shown).contains("GB"));
        assert_eq!(shown.actions, [Action::Dismiss]);
    }
}
