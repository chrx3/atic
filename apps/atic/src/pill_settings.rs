//! Las secciones Pill y Portapapeles de la ventana de Ajustes.
//!
//! Lo que es de la pill (la letra, el orden de las herramientas, lo borrado en
//! el portapapeles) se cambia en la pill abierta, no en un archivo: ella lo
//! tiene en memoria y lo guarda sola. Lo que es de Atic va a `config.json`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use atic_clipboard::Stats;
use atic_core::{AppDirs, Config};
use gpui::{div, prelude::*, px, App, ClickEvent, Context, Entity, SharedString, Window, WindowHandle};

use crate::dictation_settings::shortcut_label;
use crate::i18n::{t, tf};
use crate::meetings::settings::save_config;
use crate::settings::{card, hsla, row, switch_row, text_button, MUTED};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use crate::Pill;

fn pill(cx: &App) -> Option<WindowHandle<Pill>> {
    cx.windows().into_iter().find_map(|w| w.downcast::<Pill>())
}

fn no_pill() -> impl IntoElement {
    card().child(
        div()
            .type_style(type_scale::BODY_MEDIUM)
            .text_color(hsla(MUTED))
            .child(t("pill.settings.noPill")),
    )
}

// --- Pill ----------------------------------------------------------------------------

pub struct PillPane {
    /// `None` sin la carpeta de datos de Atic: no se ofrece usar la nativa.
    config: Option<(PathBuf, Config)>,
}

impl PillPane {
    pub fn new() -> Self {
        let config = AppDirs::new().ok().map(|dirs| {
            let path = dirs.config_path();
            (path.clone(), Config::load(&path))
        });
        Self { config }
    }
}

impl Render for PillPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(handle) = pill(cx) else {
            return no_pill().into_any_element();
        };
        let Ok((lyrics, quiet, resizing, (width, height), customized, large, no_notch)) = handle.read(cx).map(|pill| {
            (
                pill.media.show_lyrics(),
                pill.quiet_on(),
                pill.resizing_tab(),
                pill.tab_scale(),
                pill.tab_customized(),
                pill.strip_large,
                pill.menu_mode,
            )
        })
        else {
            return no_pill().into_any_element();
        };
        let native = self.config.as_ref().map(|(_, cfg)| cfg.native_pill);
        card()
            .when_some(native, |card, native| {
                card.child(switch_row(
                    "pill-native",
                    t("pill.settings.nativePill"),
                    t("pill.settings.nativePillHint"),
                    native,
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        if let Some((path, cfg)) = pane.config.as_mut() {
                            *cfg = save_config(path, |cfg| cfg.native_pill = !native);
                        }
                        cx.notify();
                    }),
                ))
            })
            .when(cfg!(target_os = "macos"), |card| {
                card.child(switch_row(
                    "pill-no-notch",
                    t("pill.settings.noNotch"),
                    t("pill.settings.noNotchHint"),
                    no_notch,
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let _ = handle.update(cx, |pill, _, cx| pill.save_menu_mode(!no_notch, cx));
                        cx.notify();
                    }),
                ))
            })
            .child(row(
                t("pill.settings.tools"),
                t("pill.settings.toolsHint"),
                None,
                div().flex().child(text_button(
                    "pill-customize",
                    t("pill.settings.arrangeInPill"),
                    move |_: &ClickEvent, _, cx: &mut App| {
                        let _ = handle.update(cx, |pill, window, cx| pill.open_customize(window, cx));
                    },
                )),
            ))
            .child(switch_row(
                "pill-strip-large",
                t("pill.settings.stripLarge"),
                t("pill.settings.stripLargeHint"),
                large,
                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    if let Some((path, cfg)) = pane.config.as_mut() {
                        *cfg = save_config(path, |cfg| cfg.pill_strip_large = !large);
                    }
                    let _ = handle.update(cx, |pill, _, cx| pill.set_strip_large(!large, cx));
                    cx.notify();
                }),
            ))
            .child(switch_row(
                "pill-lyrics",
                t("pill.settings.lyrics"),
                t("pill.settings.lyricsHint"),
                lyrics,
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let _ = handle.update(cx, |pill, _, cx| {
                        pill.media.set_show_lyrics(!lyrics);
                        cx.notify();
                    });
                    cx.notify();
                }),
            ))
            .child(switch_row(
                "pill-quiet",
                t("pill.settings.quiet"),
                t("pill.settings.quietHint"),
                quiet,
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let _ = handle.update(cx, |pill, _, cx| pill.set_quiet(!quiet, cx));
                    cx.notify();
                }),
            ))
            .child(row(
                t("pill.settings.tabSize"),
                t("pill.settings.tabSizeHint"),
                Some(format!("{:.0} × {:.0} %", width * 100.0, height * 100.0).into()),
                div()
                    .flex()
                    .gap(px(8.))
                    .when(customized, |el| {
                        el.child(text_button(
                            "pill-size-reset",
                            t("pill.settings.tabSizeReset"),
                            cx.listener(move |_, _: &ClickEvent, _, cx| {
                                let _ = handle.update(cx, |pill, _, cx| pill.reset_tab_size(cx));
                                cx.notify();
                            }),
                        ))
                    })
                    .child(text_button(
                        "pill-size",
                        if resizing { t("pill.settings.tabSizeDone") } else { t("pill.settings.tabSizeEdit") },
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            let _ = handle.update(cx, |pill, _, cx| {
                                if resizing {
                                    pill.finish_resize(cx);
                                } else {
                                    pill.start_resize(cx);
                                }
                            });
                            cx.notify();
                        }),
                    )),
            ))
            .into_any_element()
    }
}

// --- Portapapeles --------------------------------------------------------------------

/// Los plazos de «Borrar lo copiado después de…», en días (0: nunca).
const RETENTION: [(&str, u32); 5] = [
    ("pill.settings.clipKeepForever", 0),
    ("pill.settings.clipKeepWeek", 7),
    ("pill.settings.clipKeepMonth", 30),
    ("pill.settings.clipKeepQuarter", 90),
    ("pill.settings.clipKeepYear", 365),
];
/// Cada cuánto vale la pena volver a contar lo guardado.
const RECOUNT_AFTER: Duration = Duration::from_secs(3);

/// Lo que espera la confirmación.
#[derive(Clone, Copy, PartialEq)]
enum Asking {
    /// Activar un plazo que borraría `count` ítems (`None`: contando).
    Retention { days: u32, count: Option<u64> },
    Clear,
}

pub struct ClipboardPane {
    path: PathBuf,
    cfg: Config,
    /// Cuánto hay guardado; `None` mientras se cuenta por primera vez.
    stats: Option<Stats>,
    counted: Option<Instant>,
    asking: Option<Asking>,
}

/// La sección, o `None` si no se encuentra la carpeta de datos de Atic.
pub fn clipboard_pane(cx: &mut App) -> Option<Entity<ClipboardPane>> {
    let path = AppDirs::new().ok()?.config_path();
    Some(cx.new(|_| ClipboardPane { cfg: Config::load(&path), path, stats: None, counted: None, asking: None }))
}

impl ClipboardPane {
    /// Cuenta lo guardado en otro hilo, si hace rato que no se mira.
    fn count(&mut self, cx: &mut Context<Self>) {
        if self.counted.is_some_and(|at| at.elapsed() < RECOUNT_AFTER) {
            return;
        }
        self.counted = Some(Instant::now());
        cx.spawn(async move |this, cx| {
            let stats = cx.background_spawn(async move { crate::clipboard_owner::stats() }).await;
            let _ = this.update(cx, |pane, cx| {
                pane.stats = stats;
                cx.notify();
            });
        })
        .detach();
    }

    /// Elegir un plazo: si borraría algo, primero se dice cuánto y se pide
    /// confirmación.
    fn choose(&mut self, days: u32, cx: &mut Context<Self>) {
        if days == 0 || days == self.cfg.clipboard_retention_days {
            self.asking = None;
            self.keep_for(days);
            cx.notify();
            return;
        }
        self.asking = Some(Asking::Retention { days, count: None });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let count = cx.background_spawn(async move { crate::clipboard_owner::expiring(days) }).await;
            let _ = this.update(cx, |pane, cx| {
                // Ya se eligió otra cosa.
                if pane.asking != Some(Asking::Retention { days, count: None }) {
                    return;
                }
                if count == Some(0) {
                    pane.asking = None;
                    pane.keep_for(days);
                } else {
                    pane.asking = Some(Asking::Retention { days, count });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn keep_for(&mut self, days: u32) {
        // Con los datos de prueba no se toca la configuración real.
        if crate::history::demo_dir().is_some() {
            self.cfg.clipboard_retention_days = days;
        } else {
            self.cfg = save_config(&self.path, |cfg| cfg.clipboard_retention_days = days);
        }
    }

    /// Confirmado: se borra en otro hilo y se vuelve a contar.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        let days = match asking {
            Asking::Retention { days, .. } => {
                self.keep_for(days);
                Some(days)
            }
            Asking::Clear => None,
        };
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move {
                match days {
                    Some(days) => crate::clipboard_owner::apply_retention(days),
                    None => crate::clipboard_owner::clear(),
                }
            })
            .await;
            let _ = this.update(cx, |pane, cx| {
                pane.counted = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// El aviso de lo que se va a borrar, con «Cancelar» y la acción.
    fn question(&self, message: String, action: &'static str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let warning = gpui_m3::Theme::of(cx).error;
        let cancel = gpui_m3::Button::new("clip-ask-cancel", t("pill.settings.clipCancel")).tonal().on_click(cx.listener(
            |pane, _: &ClickEvent, _, cx| {
                pane.asking = None;
                cx.notify();
            },
        ));
        let confirm = gpui_m3::Button::new("clip-ask-confirm", action)
            .filled()
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.confirm(cx)));
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().type_style(type_scale::BODY_MEDIUM).text_color(warning).child(message))
            .child(div().flex().flex_wrap().gap(px(8.)).child(cancel).child(confirm))
            .into_any_element()
    }

    /// Los plazos como botones segmentados.
    fn retention_control(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let shown = match self.asking {
            Some(Asking::Retention { days, .. }) => days,
            _ => self.cfg.clipboard_retention_days,
        };
        // Un plazo puesto a mano se muestra en el siguiente de la lista.
        let selected = RETENTION.iter().position(|&(_, days)| days >= shown).unwrap_or(RETENTION.len() - 1);
        let view = cx.entity().downgrade();
        let buttons = gpui_m3::SegmentedButtons::new(
            "clip-retention",
            RETENTION.iter().map(|&(label, _)| gpui_m3::Segment::label(t(label))),
            selected,
        )
        .sliding(crate::theme::sliding_segments())
        .on_change(move |ix, _, cx| {
            let Some(&(_, days)) = RETENTION.get(ix) else {
                return;
            };
            let _ = view.update(cx, |pane, cx| pane.choose(days, cx));
        });
        let question = match self.asking {
            Some(Asking::Retention { count: Some(count), .. }) => {
                let message = if count == 1 {
                    t("pill.settings.clipRetentionAskOne").to_string()
                } else {
                    tf("pill.settings.clipRetentionAsk", &[("n", &count)])
                };
                Some(self.question(message, t("pill.settings.clipRetentionConfirm"), cx))
            }
            _ => None,
        };
        div().flex().flex_col().items_start().gap(px(8.)).child(buttons).children(question).into_any_element()
    }

    /// «Vaciar historial…» y su confirmación.
    fn clear_control(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let loose = self.stats.map_or(0, |stats| stats.items.saturating_sub(stats.pinned));
        if self.asking == Some(Asking::Clear) {
            let message = if loose == 1 {
                t("pill.settings.clipClearAskOne").to_string()
            } else {
                tf("pill.settings.clipClearAsk", &[("n", &loose)])
            };
            return self.question(message, t("pill.settings.clipClearConfirm"), cx);
        }
        let button = gpui_m3::Button::new("clip-clear", t("pill.settings.clipClear"))
            .tonal()
            .disabled(loose == 0 || !crate::clipboard_owner::owns())
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.asking = Some(Asking::Clear);
                cx.notify();
            }));
        div().flex().child(button).into_any_element()
    }

    /// «1234 ítems · 56 MB».
    fn stored(&self) -> SharedString {
        let Some(stats) = self.stats else {
            return t("pill.settings.clipCounting").into();
        };
        let size = crate::migrate_ui::size_text(stats.bytes);
        if stats.items == 1 {
            tf("pill.settings.clipStoredOne", &[("size", &size)]).into()
        } else {
            tf("pill.settings.clipStoredValue", &[("n", &stats.items), ("size", &size)]).into()
        }
    }
}

impl Render for ClipboardPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.count(cx);
        let retention = self.retention_control(cx);
        let clear = self.clear_control(cx);
        let stored = self.stored();
        let on = self.cfg.clipboard_history;
        let handle = pill(cx);
        let hidden = handle
            .and_then(|handle| handle.read(cx).ok().map(|pill| pill.panel.read(cx).hidden_count()))
            .unwrap_or(0);

        card()
            .child(switch_row(
                "clip-history",
                t("pill.settings.clipHistory"),
                t("pill.settings.clipHistoryHint"),
                on,
                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.cfg = save_config(&pane.path, |cfg| cfg.clipboard_history = !on);
                    cx.notify();
                }),
            ))
            .child(row(
                t("pill.settings.clipShortcut"),
                t("pill.settings.clipShortcutHint"),
                Some(shortcut_label(&self.cfg.clipboard_shortcut).into()),
                div(),
            ))
            .child(row(
                t("pill.settings.clipRetention"),
                t("pill.settings.clipRetentionHint"),
                None,
                retention,
            ))
            .child(row(
                t("pill.settings.clipStored"),
                t("pill.settings.clipStoredHint"),
                Some(stored),
                clear,
            ))
            .child(row(
                t("pill.settings.clipHidden"),
                t("pill.settings.clipHiddenHint"),
                Some(SharedString::from(hidden.to_string())),
                div().flex().when(hidden > 0, |el| {
                    el.child(text_button(
                        "clip-unhide",
                        t("pill.settings.clipUnhide"),
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if let Some(handle) = handle {
                                let _ = handle.update(cx, |pill, _, cx| {
                                    pill.panel.update(cx, |panel, cx| panel.unhide_all(cx));
                                });
                            }
                            cx.notify();
                        }),
                    ))
                }),
            ))
    }
}
