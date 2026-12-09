//! El chip «Subagentes» bajo la caja de texto y su panel rápido (`Menu::Subagents`):
//! orquestación (modelo, tope y quién contesta los permisos), las carpetas fuera
//! del proyecto con las ya permitidas en esta conversación, y las carpetas de los
//! worktrees de subagentes. Reutiliza los mismos ajustes y guardado que Ajustes
//! (`set_model_mode`, `set_subagent_limit`, `set_orchestrator_decides`,
//! `set_outside_folders` en `settings_m3.rs`): sin estado propio de configuración.
//!
//! Nada continuo aquí: los resortes de los controles se asientan solos y el
//! cálculo de carpetas va en segundo plano, cacheado en la vista.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Corner, FontWeight, Point, Pixels};
use gpui_m3::{Button, ButtonSize, Chip, Icon, IconButton, Segment, SegmentedButtons, Switch};

use super::config::{ModelMode, OutsideFolders, MAX_SUBAGENT_LIMIT};
use super::split::Fit;
use super::CodeView;
use crate::i18n::{t as tr, tf};

/// El texto del chip según lo que hay en vuelo y el ancho que queda (`Fit`):
/// con algo trabajando o en cola lo dice; si no, solo «Subagentes». Angosto
/// cede el texto y muestra solo el número; muy angosto y sin nada en vuelo, el
/// chip entero se va. Pura, para probarla sin UI.
pub(super) fn subagents_chip_label(working: usize, queued: usize, fit: Fit) -> Option<String> {
    let estado = if working > 0 {
        Some(tf("pill.code.subagents.working", &[("n", &working)]))
    } else if queued > 0 {
        Some(tf("pill.code.subagents.queued", &[("n", &queued)]))
    } else {
        None
    };
    match fit {
        Fit::Wide => Some(estado.unwrap_or_else(|| tr("pill.code.subagents.chip").to_string())),
        Fit::Narrow => Some(match (working, queued) {
            (n, _) if n > 0 => n.to_string(),
            (_, n) if n > 0 => n.to_string(),
            _ => tr("pill.code.subagents.chip").to_string(),
        }),
        Fit::Tight => match (working, queued) {
            (n, _) if n > 0 => Some(n.to_string()),
            (_, n) if n > 0 => Some(n.to_string()),
            _ => None,
        },
    }
}

/// Un tamaño en bytes como «12,3 MB» abreviado («1.2 MB»): para la línea de carpetas.
pub(super) fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes < KB {
        format!("{} B", bytes)
    } else if bytes < MB {
        format!("{} KB", bytes / KB)
    } else if bytes < GB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}

impl CodeView {
    /// Cuántos subagentes de la conversación activa trabajan y cuántos esperan un cupo.
    fn subagent_counts(&self) -> (usize, usize) {
        let Some(chat) = self.active_chat() else {
            return (0, 0);
        };
        let working = self.busy_children(&chat.key);
        let queued = self
            .queued_children
            .iter()
            .filter(|(key, _)| self.chats.iter().any(|c| &c.key == key && c.delegation.as_ref().is_some_and(|d| d.parent == chat.key)))
            .count();
        (working, queued)
    }

    /// El chip «Subagentes» de la fila bajo la caja: a la derecha de Remote Control.
    /// Clic abre el panel rápido anclado al chip; si el usuario lo escondió en
    /// Apariencia (`subagents`), no sale.
    pub(super) fn subagents_chip(&self, fit: Fit, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.configs.status_shown("subagents") {
            return Vec::new();
        }
        let (working, queued) = self.subagent_counts();
        let Some(label) = subagents_chip_label(working, queued, fit) else {
            return Vec::new();
        };
        let open = self.menu.is_some_and(|(menu, _)| menu == super::Menu::Subagents);
        vec![
            div()
                .id("status-subagents-wrap")
                .flex_none()
                .tooltip(crate::hover::tip(tr("pill.code.subagents.tip")))
                .child(
                    Chip::new("status-subagents", label)
                        .icon("layers")
                        .open(open)
                        .pulse_icon(false)
                        .tone(if working > 0 { gpui_m3::Tone::Primary } else { gpui_m3::Tone::Secondary })
                        .on_click(cx.listener(|view, event: &ClickEvent, _, cx| view.toggle_subagents_menu(event.position(), cx))),
                )
                .into_any_element(),
        ]
    }

    /// Abre o cierra el panel; al abrirlo se lanza (una vez) el cálculo de carpetas.
    fn toggle_subagents_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(super::Menu::Subagents, at, cx);
        if self.menu.is_some_and(|(menu, _)| menu == super::Menu::Subagents) {
            self.ensure_subagent_stats(cx);
        }
    }

    /// Calcula cuántos worktrees hay, cuánto ocupan y cuántos esperan fusión, en
    /// segundo plano y cacheado: el dibujo nunca toca el disco.
    fn ensure_subagent_stats(&mut self, cx: &mut Context<Self>) {
        if self.sub_stats_loading {
            return;
        }
        self.sub_stats_loading = true;
        let scan = cx.background_executor().spawn(async move { super::child_worktree::managed_stats() });
        cx.spawn(async move |this, cx| {
            let stats = scan.await;
            let _ = this.update(cx, |view, cx| {
                view.sub_stats = Some(stats);
                view.sub_stats_loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// «Limpiar las fusionadas»: purga en segundo plano los worktrees de hijos ya
    /// fusionados (la misma purga del arranque, `cleanup_orphans`) y avisa el resultado.
    fn cleanup_merged_worktrees(&mut self, cx: &mut Context<Self>) {
        if self.sub_cleaning {
            return;
        }
        self.sub_cleaning = true;
        let live: HashSet<String> = self.chats.iter().map(|c| c.key.clone()).collect();
        let orphans = super::child_worktree::prune_orphans(&live);
        let keep: HashSet<PathBuf> = self
            .chats
            .iter()
            .filter_map(|chat| chat.delegation.as_ref()?.worktree.as_ref())
            .filter(|work| work.keep)
            .map(|work| work.path.clone())
            .collect();
        let scan = cx.background_executor().spawn(async move { super::child_worktree::cleanup_orphans(orphans, &keep) });
        cx.spawn(async move |this, cx| {
            let report = scan.await;
            let _ = this.update(cx, |view, cx| {
                view.sub_cleaning = false;
                let text = if report.cleaned.is_empty() && report.kept.is_empty() {
                    tr("pill.code.subagents.cleanupNothing").to_string()
                } else if report.cleaned.is_empty() {
                    tf("pill.code.worktree.orphansLeft", &[("n", &report.kept.len())])
                } else {
                    tf("pill.code.subagents.cleanupDone", &[("cleaned", &report.cleaned.len()), ("left", &report.kept.len())])
                };
                view.show_toast_for(text, 7000, cx);
                // Las cuentas cambian tras limpiar: se recalculan sin bloquear.
                view.sub_stats = None;
                view.ensure_subagent_stats(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// El panel rápido «Subagentes»: tres secciones y los enlaces a Ajustes abajo.
    pub(super) fn subagents_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let view = cx.weak_entity();
        let mut menu = gpui_m3::Menu::new("subagents-panel").width(360.).max_h(px(560.)).origin(Corner::BottomLeft).pin_to_anchor(true);

        // --- Orquestar ---
        menu = menu.section(tr("pill.code.subagents.orchestrateTitle"));
        let model_modes = [ModelMode::Orchestrator, ModelMode::Configured, ModelMode::Single];
        let model_labels = [
            tr("pill.code.subagents.modeOrchestrator"),
            tr("pill.code.subagents.modeConfigured"),
            tr("pill.code.subagents.modeSingle"),
        ];
        let current_mode = model_modes.iter().position(|m| *m == self.configs.model_prefs.mode).unwrap_or(0);
        let model_mode = {
            let view = view.clone();
            SegmentedButtons::new("subagents-model-mode", model_labels.iter().map(|l| Segment::label(*l)).collect::<Vec<_>>(), current_mode).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_model_mode(model_modes[index], cx));
            })
        };
        menu = menu.item(
            div()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_size(px(13.)).text_color(scheme.on_surface).child(tr("pill.code.settingsM3.modelPrefs.mode")))
                .child(model_mode)
                .when(self.configs.model_prefs.mode == ModelMode::Single, |el| {
                    let single = &self.configs.model_prefs.single;
                    let chosen = if !single.model.trim().is_empty() {
                        single.model.clone()
                    } else if !single.backend.trim().is_empty() && single.backend != "auto" {
                        single.backend.clone()
                    } else {
                        tr("pill.code.settingsM3.modelPrefs.none").to_string()
                    };
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w(px(0.)).flex().flex_col().child(div().text_size(px(12.)).text_color(scheme.on_surface_variant).child(tr("pill.code.settingsM3.modelPrefs.singleRow"))).child(
                                div().text_size(px(13.)).text_color(scheme.on_surface).truncate().child(chosen),
                            ))
                            .child(
                                Button::new("subagents-single-change", tr("pill.code.subagents.changeInSettings"))
                                    .text()
                                    .size(ButtonSize::Small)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.menu = None;
                                        view.open_settings_at("agents", None, cx);
                                    })),
                            ),
                    )
                })
                .into_any_element(),
        );
        // El tope con − / +: el mismo `set_subagent_limit` de Ajustes.
        let limit = self.configs.subagent_limit();
        let limit_row = {
            let minus_view = view.clone();
            let minus = Button::new("subagents-limit-minus", "−")
                .tonal()
                .size(ButtonSize::Small)
                .disabled(limit <= 1)
                .tooltip(tr("pill.code.subagents.limitMinus"))
                .on_click(move |_, _, cx| {
                    let _ = minus_view.update(cx, |view, cx| view.set_subagent_limit(limit.saturating_sub(1).max(1), cx));
                });
            let plus_view = view.clone();
            let plus = Button::new("subagents-limit-plus", "+")
                .tonal()
                .size(ButtonSize::Small)
                .disabled(limit >= MAX_SUBAGENT_LIMIT)
                .tooltip(tr("pill.code.subagents.limitPlus"))
                .on_click(move |_, _, cx| {
                    let _ = plus_view.update(cx, |view, cx| view.set_subagent_limit((limit + 1).min(MAX_SUBAGENT_LIMIT), cx));
                });
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().child(div().text_size(px(13.)).text_color(scheme.on_surface).child(tr("pill.code.settingsM3.subagentLimit"))).child(
                    div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(tr("pill.code.settingsM3.subagentLimitDesc")),
                ))
                .child(minus)
                .child(div().w(px(28.)).flex_none().text_center().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(scheme.on_surface).child(limit.to_string()))
                .child(plus)
        };
        menu = menu.item(div().px(px(12.)).py(px(8.)).child(limit_row).into_any_element());
        let decides = {
            let view = view.clone();
            Switch::new("subagents-decides-switch", self.configs.orchestrator_decides).on_toggle(move |on, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_orchestrator_decides(on, cx));
            })
        };
        menu = menu.item(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(13.)).text_color(scheme.on_surface).child(tr("pill.code.settingsM3.orchestratorDecides")))
                        .child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(tr("pill.code.settingsM3.orchestratorDecidesDesc"))),
                )
                .child(decides)
                .into_any_element(),
        );

        // --- Carpetas fuera del proyecto ---
        menu = menu.section(tr("pill.code.subagents.outsideTitle"));
        let outside_values = OutsideFolders::ALL;
        let outside_labels = [
            tr("pill.code.subagents.outsideAsk"),
            tr("pill.code.subagents.outsideAllow"),
            tr("pill.code.subagents.outsideDeny"),
        ];
        let current_outside = outside_values.iter().position(|v| *v == self.configs.outside_folders).unwrap_or(0);
        let outside_control = {
            let view = view.clone();
            SegmentedButtons::new("subagents-outside-folders", outside_labels.iter().map(|l| Segment::label(*l)).collect::<Vec<_>>(), current_outside).on_change(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| view.set_outside_folders(outside_values[index], cx));
            })
        };
        menu = menu.item(
            div()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_size(px(12.)).line_height(px(16.)).text_color(scheme.on_surface_variant).child(tr("pill.code.subagents.outsideDesc")))
                .child(outside_control)
                .into_any_element(),
        );
        // Las ya permitidas en la conversación activa, con su botón de quitar.
        let active_key = self.active_chat().map(|chat| chat.key.clone());
        let grants: Vec<PathBuf> = active_key
            .as_ref()
            .map(|key| self.outside_grants.iter().filter(|(owner, _)| owner == key).map(|(_, dir)| dir.clone()).collect())
            .unwrap_or_default();
        menu = menu.item(
            div()
                .px(px(12.))
                .pt(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(scheme.on_surface_variant)
                .child(tr("pill.code.subagents.grantsTitle"))
                .into_any_element(),
        );
        if grants.is_empty() {
            menu = menu.item(
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(12.5))
                    .text_color(scheme.on_surface_variant)
                    .child(tr("pill.code.subagents.grantsEmpty"))
                    .into_any_element(),
            );
        } else {
            for (index, dir) in grants.into_iter().enumerate() {
                let owner = active_key.clone().unwrap_or_default();
                let remove_dir = dir.clone();
                menu = menu.item(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_h(px(40.))
                        .px(px(12.))
                        .py(px(4.))
                        .child(Icon::new("folder").size(px(16.)).color(scheme.on_surface_variant))
                        .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(12.5)).text_color(scheme.on_surface).child(dir.display().to_string()))
                        .child(
                            IconButton::new(grant_remove_id(index), "x")
                                .size(px(24.))
                                .tooltip(tr("pill.code.subagents.removeGrant"))
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    view.outside_grants.retain(|(key, granted)| !(key == &owner && granted == &remove_dir));
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
        }

        // --- Carpetas de subagentes ---
        menu = menu.section(tr("pill.code.subagents.worktreesTitle"));
        let stats_line = match &self.sub_stats {
            Some(stats) => {
                let size = format_bytes(stats.bytes);
                let line = if stats.count == 1 {
                    tf("pill.code.subagents.worktreesStatsOne", &[("size", &size)])
                } else {
                    tf("pill.code.subagents.worktreesStats", &[("count", &stats.count), ("size", &size)])
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(13.)).text_color(scheme.on_surface).child(line))
                    .when(stats.unmerged > 0, |el| {
                        el.child(div().text_size(px(12.)).text_color(scheme.warning).child(tf("pill.code.subagents.worktreesUnmerged", &[("n", &stats.unmerged)])))
                    })
            }
            None => div().text_size(px(12.5)).text_color(scheme.on_surface_variant).child(tr("pill.code.subagents.worktreesReading")),
        };
        menu = menu.item(div().px(px(12.)).py(px(6.)).child(stats_line).into_any_element());
        let root = self.sub_stats.as_ref().and_then(|stats| stats.root.clone());
        let open_root = root.clone();
        menu = menu.item(
            div()
                .flex()
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .child(
                    Button::new("subagents-clean-merged", if self.sub_cleaning { tr("pill.code.subagents.cleaning") } else { tr("pill.code.subagents.cleanMerged") })
                        .tonal()
                        .size(ButtonSize::Small)
                        .disabled(self.sub_cleaning)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.cleanup_merged_worktrees(cx))),
                )
                .child(
                    Button::new("subagents-open-folder", tr("pill.code.subagents.openFolder"))
                        .text()
                        .size(ButtonSize::Small)
                        .disabled(open_root.is_none())
                        .on_click(move |_, _, _| {
                            if let Some(dir) = &open_root {
                                let _ = crate::paths::open(dir);
                            }
                        }),
                )
                .into_any_element(),
        );
        let _ = root;

        // --- Abajo: a Ajustes ---
        menu = menu.footer(
            div()
                .flex()
                .flex_col()
                .px(px(6.))
                .py(px(6.))
                .child(footer_row("subagents-open-settings-sub", tr("pill.code.subagents.settingsSubagents"), scheme.on_surface, cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.menu = None;
                    view.open_settings_at("agents", None, cx);
                })))
                .child(footer_row("subagents-open-settings-general", tr("pill.code.subagents.settingsGeneral"), scheme.on_surface, cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.menu = None;
                    view.open_settings_at("general", None, cx);
                }))),
        );
        menu.into_any_element()
    }
}

/// Una fila de enlace del pie del panel (40 px, con hover).
fn footer_row(id: &'static str, label: &'static str, color: gpui::Hsla, on_click: impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static) -> gpui::Stateful<gpui::Div> {
    let scheme_hover = color;
    div()
        .id(id)
        .flex()
        .items_center()
        .min_h(px(40.))
        .px(px(10.))
        .rounded(px(12.))
        .cursor_pointer()
        .hover(move |el| el.bg(scheme_hover.opacity(0.08)))
        .text_size(px(13.))
        .text_color(color)
        .on_click(on_click)
        .child(label)
}

/// El id de un botón de quitar permiso, sin repetir el de Ajustes ni el de otra fila.
fn grant_remove_id(index: usize) -> gpui::SharedString {
    gpui::SharedString::from(format!("subagents-grant-remove-{index}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_chip_dice_cuanto_trabaja_o_espera_y_cede_con_poco_ancho() {
        // Ancho normal: el estado en palabras, o solo «Subagentes» si no hay nada.
        assert_eq!(subagents_chip_label(3, 0, Fit::Wide), Some(tf("pill.code.subagents.working", &[("n", &3)])));
        assert_eq!(subagents_chip_label(0, 1, Fit::Wide), Some(tf("pill.code.subagents.queued", &[("n", &1)])));
        assert_eq!(subagents_chip_label(0, 0, Fit::Wide), Some(tr("pill.code.subagents.chip").to_string()));
        // Trabajando manda sobre la cola.
        assert_eq!(subagents_chip_label(2, 5, Fit::Wide), Some(tf("pill.code.subagents.working", &[("n", &2)])));
        // Angosto: solo el número cuando hay estado.
        assert_eq!(subagents_chip_label(3, 0, Fit::Narrow), Some("3".to_string()));
        assert_eq!(subagents_chip_label(0, 2, Fit::Narrow), Some("2".to_string()));
        // Muy angosto: el número si hay estado; si no, el chip se va entero.
        assert_eq!(subagents_chip_label(1, 0, Fit::Tight), Some("1".to_string()));
        assert_eq!(subagents_chip_label(0, 0, Fit::Tight), None);
    }

    #[test]
    fn los_tamanos_se_abrevian() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.0 GB");
    }
}
