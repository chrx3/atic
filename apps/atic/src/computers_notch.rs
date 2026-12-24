//! «Mis equipos» dentro del panel Celular del notch: el mouse y el teclado
//! compartidos con otro computador (`computers.rs`), con la piel oscura del
//! notch y las piezas de «Vincular y permisos» (`phone_setup.rs`).
//!
//! Encabezado con el conteo y «Pausar», una tarjeta por equipo (mini mapa
//! estático, estado con ruta y latencia, y llevar el mouse / ver pantalla /
//! enviar a la vista), la actividad reciente y el pie con vincular y Ajustes.
//! Cuando otro equipo pide vincularse, el código va arriba, grande. Buscar y
//! vincular siguen en Ajustes → Computadores, a un clic.
//!
//! El panel de Agentes/Celular (`agents.rs`) la muestra con el botón de
//! Computadores de su franja, o sola cuando llega un código. Lee el estado
//! cada segundo mientras está a la vista.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use atic_kvm::Side;
use gpui::{
    div, prelude::*, px, rgb, svg, Animation, AnimationExt, App, ClickEvent, ClipboardItem, Context, FontWeight, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, SharedString, Window,
};

use crate::computers::{
    self, Activity, ActivityKind, ClipEntryRow, ClipViewKind, Notice, PeerRow, Route, ScreenAsk, Status, Transfer,
    TransferState,
};
use crate::computers_settings::{side_edge, side_label};
use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::phone_setup::{chip, header, ink, Ink, HEADER_H};

/// Los márgenes de las filas, como los de «Vincular y permisos». El alto de
/// los títulos de sección es el del dibujo (`phone_setup::header`).
pub(crate) const SIDE_PAD: f32 = 8.0;
/// El margen de arriba de las tarjetas con aire (`mt`): adentro van con
/// `h - 2 * CARD_MT`, así que aportan `H - CARD_MT` al alto total.
pub(crate) const CARD_MT: f32 = 3.0;
/// El encabezado de «Mis equipos»: título, conteo y el botón «Pausar».
const PANEL_HEADER_H: f32 = 36.0;
const NOTE_H: f32 = 34.0;
/// Sin equipos vinculados: el texto que invita a vincular, en dos renglones.
const EMPTY_H: f32 = 48.0;
/// Una tarjeta de equipo conectado (o conectando): arriba el mini mapa con
/// nombre y estado, abajo la fila de acciones. Alto total del envoltorio
/// (la tarjeta va adentro con `mt` y `h - 6`, como los pedidos de pantalla).
const PEER_CARD_H: f32 = 132.0;
/// Sin conexión el pie de la tarjeta es otro: el texto de la última vez visto
/// (dos renglones) y el botón «Reintentar».
const PEER_OFFLINE_H: f32 = 164.0;
/// El mini mapa estático de la tarjeta: este equipo y el otro según su lado.
const MAP_W: f32 = 124.0;
const MAP_H: f32 = 74.0;
/// Una fila de «Actividad reciente»: ícono, texto y el «hace …» a la derecha.
const ACTIVITY_H: f32 = 32.0;
/// La tarjeta de un envío de archivos en curso (o recién terminado/cortado),
/// arriba de la actividad: título, barra y velocidad/tiempo restante.
const TRANSFER_H: f32 = 82.0;
/// Una fila del historial del portapapeles: ícono, muestra y origen en dos
/// renglones, con el «llegó» a la derecha.
const CLIP_ROW_H: f32 = 40.0;
/// El pie de la sección: «Vincular otro equipo» y «Ajustes».
const PANEL_FOOTER_H: f32 = 34.0;
const CODE_H: f32 = 112.0;
/// La tarjeta de un pedido de pantalla: título, el aviso y las tres acciones.
const SCREEN_ASK_H: f32 = 132.0;
/// La franja «te están viendo» con el botón de dejar de compartir.
const WATCHING_H: f32 = 40.0;
/// La fila con los permisos de cada uno que mira, dentro de esa franja.
const GRANTS_H: f32 = 32.0;
/// Cada lado del dibujo.
const SLOT_W: f32 = 50.0;
const SLOT_H: f32 = 24.0;
const SLOT_GAP: f32 = 4.0;
/// Una fila de «Archivos recibidos»: una sola línea compacta (ícono, nombre y
/// detalle) con botones de ícono; el arrastre a otras apps sale de la fila.
const RECEIVED_H: f32 = 42.0;
/// El enlace «Ver todos (N)» bajo las filas del notch.
const MORE_H: f32 = 28.0;
/// Lo que hay que mover el mouse con el botón apretado para que sea arrastre.
const DRAG_THRESHOLD: f32 = 6.0;
/// El del vistazo de la tira, más chico.
const SLOT_W_COMPACT: f32 = 44.0;
const SLOT_H_COMPACT: f32 = 20.0;
const SLOT_GAP_COMPACT: f32 = 3.0;

pub struct ComputersNotch {
    status: Status,
    /// A la vista en el panel: solo entonces se lee el estado cada segundo.
    visible: bool,
    /// Armar el arrastre de una fila de recibidos: (índice, origen).
    received_press: Option<(usize, Point<Pixels>)>,
    /// Ya se soltó como arrastre: el clic que viene no abre nada.
    received_dragged: bool,
}

impl ComputersNotch {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let Ok(watch) = this.update(cx, |view: &mut ComputersNotch, _| view.visible) else {
                break;
            };
            if !watch {
                continue;
            }
            let status = cx.background_spawn(async { computers::status() }).await;
            let alive = this.update(cx, |view: &mut ComputersNotch, cx| {
                if view.status != status {
                    view.status = status;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        Self { status: computers::status(), visible: false, received_press: None, received_dragged: false }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.status = computers::status();
        cx.notify();
    }

    /// El panel la muestra o la esconde.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            if visible {
                self.status = computers::status();
            }
            cx.notify();
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Con un código a la vista, un pedido de pantalla o reuniones que esperan
    /// respuesta el notch no se cierra al hacer clic fuera: hay que atenderlo aquí.
    pub fn holds_open(&self) -> bool {
        let meetings_ask = self.status.migration.as_ref().is_some_and(|view| {
            view.role == crate::migrate::Role::Receiving && view.state == crate::migrate::State::Waiting
        });
        self.status.pair_code.is_some() || !self.status.screen_asks.is_empty() || meetings_ask
    }

    /// Lo que mide todo, sin la franja ni el pie del panel. Cada sumando es
    /// el alto fijo de la fila que dibuja el render, en el mismo orden.
    pub fn height(&self) -> f32 {
        Self::height_of(&self.status)
    }

    /// Lo mismo, para un estado dado (pura: la revisan las pruebas).
    fn height_of(s: &Status) -> f32 {
        let mut h = PANEL_HEADER_H;
        if !s.watched_by.is_empty() || s.controlled_by.is_some() {
            h += WATCHING_H - CARD_MT + s.watchers.len() as f32 * GRANTS_H;
        }
        h += s.screen_asks.len() as f32 * (SCREEN_ASK_H - CARD_MT);
        if let Some(view) = &s.migration {
            h += crate::migrate_ui::notch_height(view);
        }
        if s.pair_code.is_some() {
            h += CODE_H - CARD_MT;
        }
        if s.notice.is_some() {
            h += NOTE_H;
        }
        if !s.enabled {
            h += if s.paused { NOTE_H } else { EMPTY_H };
        } else if !s.running && !s.paused {
            h += NOTE_H;
        } else if s.peers.is_empty() {
            h += EMPTY_H;
        } else {
            // El cursor anda en otro equipo: la fila que dice cómo volver.
            if s.away.is_some() {
                h += NOTE_H;
            }
            h += s
                .peers
                .iter()
                .map(|peer| if peer.connected || peer.connecting { PEER_CARD_H } else { PEER_OFFLINE_H })
                .sum::<f32>();
        }
        if s.running && s.pairing.is_some() {
            h += NOTE_H;
        }
        // Un arrastre en el borde: el aviso de «suelta para mandar» en una fila.
        if s.drag_hint.is_some() {
            h += NOTE_H;
        }
        // Las tarjetas de envíos en curso o recién terminados, sobre la actividad.
        h += s.transfers.len() as f32 * (TRANSFER_H - CARD_MT);
        // Actividad reciente: su título y hasta cinco filas.
        if !s.activity.is_empty() {
            h += HEADER_H + s.activity.len().min(5) as f32 * ACTIVITY_H;
        }
        // El historial del portapapeles: su título y hasta cinco filas.
        if !s.clip_history.is_empty() {
            h += HEADER_H + s.clip_history.len().min(5) as f32 * CLIP_ROW_H;
        }
        h += PANEL_FOOTER_H;
        // Archivos recibidos: el título, el aviso de lo nuevo y las últimas filas.
        h += HEADER_H;
        if s.received_fresh && !s.received.is_empty() {
            h += NOTE_H;
        }
        h += crate::received_files::shown(&s.received).len() as f32 * RECEIVED_H;
        if crate::received_files::extra(&s.received) > 0 {
            h += MORE_H;
        }
        if s.received.is_empty() {
            h += NOTE_H;
        }
        h + 6.0
    }

    /// El código que hay que escribir en el otro equipo, grande y al centro.
    fn pair_code(&self, name: &str, code: &str, c: Ink) -> impl IntoElement {
        let spaced = spaced_code(code);
        div()
            .h(px(CODE_H - 2.0 * CARD_MT))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mt(px(CARD_MT))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .rounded(px(14.))
            .bg(c.text.opacity(0.08))
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(tf("pill.kvm.codeTitle", &[("name", &name)])))
            .child(
                div()
                    .text_size(px(36.))
                    .line_height(px(46.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_family(crate::fonts::MONO)
                    .text_color(c.text)
                    .child(spaced),
            )
            .child(div().text_size(px(11.)).text_color(c.muted).child(t("pill.kvm.codeHint")))
    }

    /// La franja de que otro equipo está viendo esta pantalla, arriba de todo,
    /// con el botón para dejar de compartir.
    fn screen_watching(&self, status: &Status, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let (names, controlled_by, watchers) = (&status.watched_by, status.controlled_by.as_ref(), &status.watchers);
        let text = match controlled_by {
            Some((name, true)) => tf("pill.screen.watchingControlPaused", &[("name", name)]),
            Some((name, false)) => tf("pill.screen.watchingControl", &[("name", name)]),
            None => watching_text(names),
        };
        // El contenedor de error y su texto, el par de M3 que se lee en claro y
        // en oscuro; sin M3, el peligro sobre el fondo apagado de la tinta.
        let (bg, fg) = match crate::pill_look::content_scheme() {
            Some(s) => (s.error_container, s.on_error_container),
            None => (c.danger.opacity(0.18), c.text),
        };
        // Un botón por permiso, prendido si lo tiene: se da o se quita en el momento.
        let grants = watchers.iter().enumerate().map(|(index, watcher)| {
            let (control_id, control) = (watcher.id.clone(), watcher.control);
            let (clip_id, clipboard) = (watcher.id.clone(), watcher.clipboard);
            div()
                .h(px(GRANTS_H))
                .flex()
                .items_center()
                .gap(px(6.))
                // Con uno solo, su nombre ya está arriba.
                .children((watchers.len() > 1).then(|| div().max_w(px(110.)).truncate().text_size(px(11.)).text_color(fg).child(watcher.name.clone())))
                .child(chip(
                    format!("kvm-notch-grant-control-{index}"),
                    Some("icons/mouse-pointer-2.svg"),
                    t("pill.screen.grantControl"),
                    control,
                    false,
                    c,
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        computers::allow_control_now(&control_id, !control);
                        view.refresh(cx);
                    }),
                ))
                .child(chip(
                    format!("kvm-notch-grant-clipboard-{index}"),
                    Some("icons/clipboard.svg"),
                    t("pill.screen.clipboard"),
                    clipboard,
                    false,
                    c,
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        computers::share_clipboard_with(&clip_id, !clipboard);
                        view.refresh(cx);
                    }),
                ))
        }).collect::<Vec<_>>();
        let head = div()
            .h(px(WATCHING_H - 2.0 * CARD_MT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .id("kvm-notch-screen-watching")
                    .tooltip(crate::hover::tip_text(text.clone().into()))
                    .child(text),
            )
            .child(chip(
                "kvm-notch-screen-stop",
                None,
                t("pill.screen.stop"),
                true,
                false,
                c,
                cx.listener(|view, _: &ClickEvent, _, cx| {
                    computers::stop_screen_share();
                    view.refresh(cx);
                }),
            ));
        div()
            .h(px(WATCHING_H - 2.0 * CARD_MT + watchers.len() as f32 * GRANTS_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mt(px(CARD_MT))
            .px(px(10.))
            .flex()
            .flex_col()
            .rounded(px(12.))
            .bg(bg)
            .child(head)
            .children(grants)
    }

    /// Un pedido de pantalla: quién, el aviso de que es mirar (o ver y
    /// controlar si tiene el permiso) y las tres respuestas. «Aceptar» va
    /// llena, como la acción principal.
    fn screen_ask(&self, ask: &ScreenAsk, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let ask_id = ask.ask;
        let (title, hint) = ask.texts();
        div()
            .h(px(SCREEN_ASK_H - 2.0 * CARD_MT))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mt(px(CARD_MT))
            .px(px(10.))
            .py(px(8.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(6.))
            .rounded(px(14.))
            .bg(c.text.opacity(0.08))
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_size(px(11.)).text_color(c.muted).child(hint))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(chip(
                        format!("kvm-notch-screen-refuse-{ask_id}"),
                        None,
                        t("pill.screen.refuse"),
                        false,
                        false,
                        c,
                        cx.listener(move |view, _: &ClickEvent, _, cx| {
                            computers::answer_screen(ask_id, computers::ScreenAnswer::Refuse);
                            view.refresh(cx);
                        }),
                    ))
                    .children(ask.can_view_only().then(|| {
                        chip(
                            format!("kvm-notch-screen-view-{ask_id}"),
                            None,
                            t("pill.screen.viewOnly"),
                            false,
                            false,
                            c,
                            cx.listener(move |view, _: &ClickEvent, _, cx| {
                                computers::answer_screen(ask_id, computers::ScreenAnswer::ViewOnly);
                                view.refresh(cx);
                            }),
                        )
                    }))
                    .child(chip(
                        format!("kvm-notch-screen-always-{ask_id}"),
                        None,
                        t(if ask.control { "pill.screen.alwaysShort" } else { "pill.screen.always" }),
                        false,
                        false,
                        c,
                        cx.listener(move |view, _: &ClickEvent, _, cx| {
                            computers::answer_screen(ask_id, computers::ScreenAnswer::Always);
                            view.refresh(cx);
                        }),
                    ))
                    .child(chip(
                        format!("kvm-notch-screen-accept-{ask_id}"),
                        None,
                        t("pill.screen.accept"),
                        true,
                        false,
                        c,
                        cx.listener(move |view, _: &ClickEvent, _, cx| {
                            computers::answer_screen(ask_id, computers::ScreenAnswer::Allow);
                            view.refresh(cx);
                        }),
                    )),
            )
    }

    /// Un texto corto en una fila, con algo a la derecha. Si se trunca (nombres
    /// largos, avisos largos), el globito muestra el texto entero.
    fn note(text: impl Into<SharedString>, color: Hsla, right: Option<gpui::AnyElement>) -> impl IntoElement {
        let text: SharedString = text.into();
        // Un id por texto (lo pide el globito): dos avisos distintos no comparten estado.
        let key = text.chars().fold(0usize, |acc, ch| acc.wrapping_mul(31).wrapping_add(ch as usize));
        div()
            .h(px(NOTE_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(SIDE_PAD + 8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(color)
                    .id(("kvm-notch-note", key))
                    .tooltip(crate::hover::tip_text(text.clone()))
                    .child(text),
            )
            .children(right)
    }

    fn notice(&self, notice: &Notice, c: Ink, cx: &mut Context<Self>) -> gpui::AnyElement {
        match notice {
            Notice::Permission => {
                // macOS: llevar a la sección de permisos de la pill.
                let open = cfg!(target_os = "macos").then(|| {
                    chip(
                        "kvm-notch-permissions",
                        None,
                        t("pill.kvm.openPermissions"),
                        true,
                        false,
                        c,
                        cx.listener(|view, _: &ClickEvent, _, cx| {
                            computers::dismiss_notice();
                            view.refresh(cx);
                            cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Permissions, cx));
                        }),
                    )
                    .into_any_element()
                });
                Self::note(t("pill.kvm.permissionShort"), c.danger, open).into_any_element()
            }
            Notice::Info(text) => Self::note(text.clone(), c.muted, None).into_any_element(),
            Notice::Error(text) => Self::note(text.clone(), c.danger, None).into_any_element(),
        }
    }

    /// El encabezado de la sección: cuántos hay conectados (o que está en
    /// pausa; el nombre ya lo pone el notch) y a la derecha el botón tonal «Pausar»/`Reanudar`.
    fn devices_header(&self, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let paused = self.status.paused;
        let connected = self.status.peers.iter().filter(|peer| peer.connected).count();
        let (count, count_color): (String, Hsla) = if paused {
            (t("pill.devices.panel.paused").to_string(), crate::pill_look::content_scheme().map_or(rgb(0xffc46b).into(), |s| s.warning))
        } else if connected == 1 {
            (tf("pill.devices.panel.connectedOne", &[("n", &connected)]), c.muted)
        } else {
            (tf("pill.devices.panel.connectedMany", &[("n", &connected)]), c.muted)
        };
        div()
            .h(px(PANEL_HEADER_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(SIDE_PAD + 8.))
            .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(count_color).child(count))
            .child(chip(
                "kvm-notch-paused",
                Some(if paused { "icons/play.svg" } else { "icons/pause.svg" }),
                if paused { t("pill.devices.panel.resume") } else { t("pill.devices.panel.pause") },
                false,
                false,
                c,
                cx.listener(move |view, _: &ClickEvent, _, cx| {
                    computers::set_paused(!paused);
                    view.refresh(cx);
                }),
            ))
    }

    /// Una tarjeta por equipo: el mini mapa a la izquierda y el nombre con su
    /// estado (ruta y latencia) a la derecha; abajo, las acciones a la vista
    /// o, sin conexión, cuándo se vio por última vez y «Reintentar». En pausa
    /// la tarjeta se atenúa y no lleva acciones. Soltar archivos sobre ella
    /// los manda a ese equipo, como siempre.
    fn peer(&self, index: usize, peer: &PeerRow, controlling: bool, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let paused = self.status.paused;
        let offline = !peer.connected && !peer.connecting;
        let card_h = if offline { PEER_OFFLINE_H } else { PEER_CARD_H };
        let m3 = crate::pill_look::content_scheme();
        let sharing = peer.sharing;
        let share_id = peer.id.clone();
        let hint: SharedString = match (sharing, peer.side) {
            (true, Some(side)) => tf("pill.kvm.sharingHint", &[("side", &side_edge(side))]).into(),
            _ => t("pill.kvm.shareHint").into(),
        };
        let mut status_text: String = if peer.connecting {
            t("pill.devices.panel.connecting").to_string()
        } else if controlling {
            t("pill.devices.panel.controlling").to_string()
        } else if peer.connected {
            let base = match &peer.route {
                Some(Route::Relay) => t("pill.devices.panel.routeRelay"),
                Some(Route::Direct) => t("pill.devices.panel.routeDirect"),
                None => t("pill.devices.panel.connected"),
            };
            match peer.rtt_ms {
                Some(ms) => format!("{base} · {ms} ms"),
                None => base.to_string(),
            }
        } else {
            t("pill.devices.panel.offline").to_string()
        };
        // Sin pantalla compatible, el aviso de actualizar va en el estado:
        // truncado a una línea, con el texto entero en el globito.
        if !peer.screen && !offline && !paused {
            status_text = format!("{status_text} · {}", tf("pill.devices.panel.updateAt", &[("name", &peer.name)]));
        }
        let dot_color: Hsla = if peer.connecting {
            m3.map_or(rgb(0xffc46b).into(), |s| s.warning)
        } else if controlling {
            m3.map_or(c.text, |s| s.primary)
        } else if peer.connected {
            c.ok
        } else {
            m3.map_or(c.faint, |s| s.outline)
        };
        // El anillo que pulsa solo mientras conecta (1,4 s): con movimiento
        // reducido queda un anillo quieto, y sin conectar no hay anillo ni
        // cuadros pedidos.
        let ring: Option<gpui::AnyElement> = if !peer.connecting {
            None
        } else if crate::anim::reduced_motion() {
            Some(
                div()
                    .absolute()
                    .left(px(2.))
                    .top(px(2.))
                    .size(px(14.))
                    .rounded_full()
                    .border_2()
                    .border_color(dot_color.opacity(0.55))
                    .into_any_element(),
            )
        } else {
            Some(
                div()
                    .absolute()
                    .rounded_full()
                    .border_2()
                    .border_color(dot_color)
                    .with_animation(
                        SharedString::from(format!("kvm-notch-connecting-ring-{index}")),
                        Animation::new(Duration::from_millis(1400)).repeat().with_easing(gpui::ease_in_out),
                        move |el, t| {
                            let side = 9.0 + 9.0 * t;
                            let at = (18.0 - side) / 2.0;
                            el.size(px(side)).left(px(at)).top(px(at)).opacity(0.85 * (1.0 - t))
                        },
                    )
                    .into_any_element(),
            )
        };
        let who = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(18.))
                            .flex_none()
                            .relative()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(9.)).flex_none().rounded_full().bg(dot_color))
                            .children(ring),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .id(SharedString::from(format!("kvm-notch-peer-name-{index}")))
                            .tooltip(crate::hover::tip_text(peer.name.clone().into()))
                            .child(peer.name.clone()),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(if offline { c.faint } else { c.muted })
                    .id(SharedString::from(format!("kvm-notch-peer-status-{index}")))
                    .tooltip(crate::hover::tip_text(status_text.clone().into()))
                    .child(status_text),
            );
        let (tonal_rest, tonal_fg) =
            m3.map_or((c.text.opacity(0.10), c.text), |s| (s.secondary_container, s.on_secondary_container));
        let bring = Self::action_btn(
            SharedString::from(format!("kvm-notch-bring-{index}")),
            "icons/mouse-pointer-2.svg",
            t("pill.devices.panel.bringMouse").into(),
            if sharing { m3.map_or(c.ok.opacity(0.92), |s| s.success) } else { tonal_rest },
            if sharing { crate::pill_look::ink(0x1a1a18) } else { tonal_fg },
            true,
            Some(hint),
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                computers::set_sharing(&share_id, !sharing);
                view.refresh(cx);
            }),
        );
        let view_id = peer.id.clone();
        let view_name = peer.name.clone();
        let view = cx.entity().downgrade();
        // «Controlar» pide el permiso al otro; si su Atic no lo entiende, queda en mirar.
        let control = peer.can_control;
        let view_btn = if peer.screen {
            Self::action_btn(
                SharedString::from(format!("kvm-notch-view-{index}")),
                "icons/monitor.svg",
                t(if control { "pill.screen.control" } else { "pill.screen.view" }).into(),
                tonal_rest,
                tonal_fg,
                true,
                control.then(|| tf("pill.devices.settings.controlPeer", &[("name", &peer.name)]).into()),
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    computers::view_screen(&view_id, &view_name, control, cx);
                    let _ = view.update(cx, |view, cx| view.refresh(cx));
                },
            )
        } else {
            Self::action_btn(
                SharedString::from(format!("kvm-notch-view-{index}")),
                "icons/monitor.svg",
                t("pill.screen.view").into(),
                m3.map_or(c.text.opacity(0.08), |s| s.surface_container_highest),
                c.muted,
                false,
                Some(tf("pill.devices.panel.updateAt", &[("name", &peer.name)]).into()),
                |_: &ClickEvent, _: &mut Window, _: &mut App| {},
            )
        };
        let send_id = peer.id.clone();
        let send_name = peer.name.clone();
        let send_view = cx.entity().downgrade();
        let send_btn = Self::action_btn(
            SharedString::from(format!("kvm-notch-send-{index}")),
            "icons/arrow-up.svg",
            t("pill.devices.panel.send").into(),
            tonal_rest,
            tonal_fg,
            true,
            Some(tf("pill.devices.panel.sendPrompt", &[("name", &peer.name)]).into()),
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some(tf("pill.devices.panel.sendPrompt", &[("name", &send_name)]).into()),
                });
                let target = send_id.clone();
                let view = send_view.clone();
                cx.spawn(async move |cx| {
                    let Ok(Ok(Some(paths))) = picked.await else {
                        return;
                    };
                    if !paths.is_empty() {
                        computers::send_files(&target, paths);
                    }
                    let _ = view.update(cx, |view, cx| view.refresh(cx));
                })
                .detach();
            },
        );
        let offline_text: String = match peer.last_seen {
            Some(at) => tf("pill.devices.panel.offlineDetail", &[("ago", &computers::ago_text(at))]),
            None => t("pill.devices.panel.offlineNever").to_string(),
        };
        let retry_id = peer.id.clone();
        let bottom: gpui::AnyElement = if paused {
            if offline {
                div().text_size(px(11.)).line_height(px(15.)).text_color(c.muted).child(offline_text).into_any_element()
            } else {
                div()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .text_color(c.muted)
                    .child(div().truncate().child(t("pill.devices.panel.pausedHint")))
                    .into_any_element()
            }
        } else if offline {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(11.)).line_height(px(15.)).text_color(c.muted).child(offline_text))
                .child(div().h(px(24.)).flex().items_center().child(chip(
                    SharedString::from(format!("kvm-notch-retry-{index}")),
                    Some("icons/rotate-cw.svg"),
                    t("pill.devices.panel.retry"),
                    false,
                    false,
                    c,
                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                        computers::retry(&retry_id);
                        view.refresh(cx);
                    }),
                )))
                .into_any_element()
        } else {
            div().h(px(28.)).flex_none().flex().items_center().gap(px(6.)).child(bring).child(view_btn).child(send_btn).into_any_element()
        };
        let drop_id = peer.id.clone();
        div()
            .h(px(card_h))
            .flex_none()
            .mx(px(SIDE_PAD))
            .child(
                div()
                    .h(px(card_h - 2.0 * CARD_MT))
                    .mt(px(CARD_MT))
                    .px(px(10.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(16.))
                    .bg(m3.map_or(c.text.opacity(0.08), |s| s.surface_container_high))
                    .when(paused, |el| el.opacity(0.55))
                    // Soltar archivos sobre una tarjeta los manda a ese equipo.
                    .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(c.text.opacity(0.08)))
                    .on_drop(cx.listener(move |view, paths: &gpui::ExternalPaths, _, cx| {
                        computers::send_files(&drop_id, paths.paths().to_vec());
                        view.refresh(cx);
                    }))
                    .child(
                        div()
                            .h(px(MAP_H))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(self.mini_map(index, peer, sharing, offline || paused, c))
                            .child(who),
                    )
                    .child(bottom),
            )
    }

    /// El mini mapa estático: esta pantalla («Este») y la del equipo, según el
    /// lado elegido (sin lado, a la derecha); el borde entre ambas se ilumina
    /// en primario cuando se lleva el mouse ahí. Sin arrastre: eso va en Ajustes.
    fn mini_map(&self, index: usize, peer: &PeerRow, sharing: bool, dim: bool, c: Ink) -> impl IntoElement {
        let m3 = crate::pill_look::content_scheme();
        let (me_bg, me_fg) =
            m3.map_or((c.text.opacity(0.9), crate::pill_look::ink(0x1a1a18)), |s| (s.primary_container, s.on_primary_container));
        let (ot_bg, ot_fg, ot_line) =
            m3.map_or((c.text.opacity(0.12), c.text, c.text.opacity(0.25)), |s| (s.surface_container_highest, s.on_surface, s.outline_variant));
        let edge_color: Hsla = if sharing { m3.map_or(c.text, |s| s.primary) } else { ot_line };
        // Rectángulos de 48×30: (este, el otro, el borde) según el lado.
        let (me_x, me_y, ot_x, ot_y, edge) = match peer.side.unwrap_or(Side::Right) {
            Side::Right => (12.0, 22.0, 64.0, 22.0, (60.0, 22.0, 4.0, 30.0)),
            Side::Left => (64.0, 22.0, 12.0, 22.0, (60.0, 22.0, 4.0, 30.0)),
            Side::Top => (38.0, 40.0, 38.0, 4.0, (38.0, 34.0, 48.0, 4.0)),
            Side::Bottom => (38.0, 4.0, 38.0, 40.0, (38.0, 34.0, 48.0, 4.0)),
        };
        let screen = |x: f32, y: f32, bg: Hsla, fg: Hsla, label: String, line: Option<Hsla>| {
            let el = div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(48.))
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .px(px(3.))
                .rounded(px(6.))
                .bg(bg)
                .text_size(px(9.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(div().min_w_0().truncate().child(label));
            match line {
                Some(line) => el.border_1().border_color(line).into_any_element(),
                None => el.into_any_element(),
            }
        };
        div()
            .w(px(MAP_W))
            .h(px(MAP_H))
            .flex_none()
            .relative()
            .rounded(px(10.))
            .bg(m3.map_or(c.text.opacity(0.05), |s| s.surface_container_lowest))
            .when(dim, |el| el.opacity(0.55))
            .id(SharedString::from(format!("kvm-notch-map-{index}")))
            .tooltip(crate::hover::tip_text(peer.name.clone().into()))
            .child(screen(me_x, me_y, me_bg, me_fg, t("pill.kvm.thisOne").to_string(), None))
            .child(screen(ot_x, ot_y, ot_bg, ot_fg, peer.name.clone(), Some(ot_line)))
            .child(div().absolute().left(px(edge.0)).top(px(edge.1)).w(px(edge.2)).h(px(edge.3)).rounded(px(2.)).bg(edge_color))
    }

    /// Un botón de acción de la tarjeta (28 px, píldora): `rest` es su fondo
    /// en reposo y al pasar el cursor se mezcla un poco hacia su texto.
    /// Apagado no lleva clic ni cursor y no pide cuadros.
    fn action_btn(
        id: SharedString,
        icon: &'static str,
        label: SharedString,
        rest: Hsla,
        fg: Hsla,
        enabled: bool,
        tip: Option<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        if !enabled {
            return div()
                .id(id)
                .h(px(28.))
                .flex_none()
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded_full()
                .bg(rest)
                .text_color(fg)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .when_some(tip, |el, tip| el.tooltip(crate::hover::tip_text(tip)))
                .child(svg().path(crate::icons::themed(icon)).size(px(13.)).flex_none().text_color(fg))
                .child(div().min_w_0().truncate().child(label))
                .into_any_element();
        }
        let hover = crate::hover::mix(rest, fg, 0.10);
        div()
            .id(id.clone())
            .h(px(28.))
            .flex_none()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded_full()
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .when_some(tip, |el, tip| el.tooltip(crate::hover::tip_text(tip)))
            .on_click(on_click)
            .fx(gpui::ElementId::Name(format!("{id}-fx").into()), move |el, h| {
                el.text_color(fg)
                    .bg(h.mix(rest, hover))
                    .child(svg().path(crate::icons::themed(icon)).size(px(13.)).flex_none().text_color(fg))
                    .child(div().min_w_0().truncate().child(label))
            })
            .into_any_element()
    }

    /// Una fila de «Actividad reciente»: ícono, el texto corto de lo que
    /// pasó y el «hace …» a la derecha, en secundario.
    fn activity_row(&self, index: usize, act: &Activity, c: Ink) -> impl IntoElement {
        let detail = act.detail.as_deref().filter(|detail| !detail.trim().is_empty());
        let (icon, text): (&'static str, String) = match &act.kind {
            ActivityKind::ClipText => (
                "icons/copy.svg",
                match detail {
                    Some(detail) => tf("pill.devices.panel.actClipText", &[("name", &act.name), ("detail", &detail)]),
                    None => tf("pill.devices.panel.actClipTextNoDetail", &[("name", &act.name)]),
                },
            ),
            ActivityKind::ClipImage => ("icons/image.svg", tf("pill.devices.panel.actClipImage", &[("name", &act.name)])),
            ActivityKind::FilesIn => (
                "icons/download.svg",
                match detail {
                    Some(detail) => tf("pill.devices.panel.actFilesIn", &[("name", &act.name), ("detail", &detail)]),
                    None => tf("pill.devices.panel.actFilesInGeneric", &[("name", &act.name)]),
                },
            ),
            ActivityKind::FilesOut => (
                "icons/arrow-up.svg",
                match detail {
                    Some(detail) => tf("pill.devices.panel.actFilesOut", &[("name", &act.name), ("detail", &detail)]),
                    None => tf("pill.devices.panel.actFilesOutGeneric", &[("name", &act.name)]),
                },
            ),
            ActivityKind::ControlledBy => ("icons/mouse-pointer-2.svg", tf("pill.devices.panel.actControlledBy", &[("name", &act.name)])),
            ActivityKind::WatchedBy => ("icons/monitor.svg", tf("pill.devices.panel.actWatchedBy", &[("name", &act.name)])),
        };
        div()
            .h(px(ACTIVITY_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(12.))
            .bg(c.text.opacity(0.05))
            .child(
                div()
                    .size(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(c.text.opacity(0.08))
                    .child(svg().path(crate::icons::themed(icon)).size(px(12.)).flex_none().text_color(c.text)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("kvm-notch-activity-{index}")))
                    .tooltip(crate::hover::tip_text(text.clone().into()))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(c.text)
                    .child(text),
            )
            .child(div().flex_none().text_size(px(10.5)).text_color(c.faint).child(computers::ago_text(act.at)))
    }

    /// La tarjeta de un envío de archivos: ícono según la dirección, título
    /// («Enviando 3 archivos a X»), la barra de progreso, la velocidad con lo
    /// que falta («12,3 MB/s · quedan 2 min») y «Cancelar» mientras va. Al
    /// reconectar, la barra queda quieta; terminado bien, «Listo»; cortado o
    /// fallido, el motivo en tono de alerta.
    fn transfer_card(&self, tr: &Transfer, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let m3 = crate::pill_look::content_scheme();
        let bad = matches!(tr.state, TransferState::Cancelled | TransferState::Failed);
        let (track_bg, fill_bg) = (
            m3.map_or(c.text.opacity(0.14), |s| s.secondary_container),
            if bad {
                m3.map_or(c.danger, |s| s.error)
            } else {
                m3.map_or(c.text, |s| s.primary)
            },
        );
        let title = match (tr.outgoing, tr.count <= 1) {
            (true, true) => tf("pill.devices.panel.xferSendingOne", &[("name", &tr.name)]),
            (true, false) => tf("pill.devices.panel.xferSending", &[("name", &tr.name), ("count", &tr.count)]),
            (false, true) => tf("pill.devices.panel.xferReceivingOne", &[("name", &tr.name)]),
            (false, false) => tf("pill.devices.panel.xferReceiving", &[("name", &tr.name), ("count", &tr.count)]),
        };
        let subtitle: String = match tr.state {
            TransferState::Running => {
                if tr.bps == 0 {
                    t("pill.devices.panel.xferCalculating").to_string()
                } else {
                    match computers::eta_text(tr) {
                        Some(eta) => format!("{} · {}", computers::speed_text(tr.bps), eta),
                        None => computers::speed_text(tr.bps),
                    }
                }
            }
            TransferState::Reconnecting => t("pill.devices.panel.xferReconnecting").to_string(),
            TransferState::Done => t("pill.devices.panel.xferDone").to_string(),
            TransferState::Cancelled => tr.reason.clone().unwrap_or_else(|| t("pill.devices.panel.xferCancelled").to_string()),
            TransferState::Failed => tr.reason.clone().unwrap_or_else(|| t("pill.devices.panel.xferFailed").to_string()),
        };
        // La barra anima al nuevo valor en ~250 ms, solo al llegar un progreso
        // (`progress_seq` cambia la llave); quieta, no pide cuadros.
        let frac = tr.fraction().clamp(0.0, 1.0);
        let from = tr.from_fraction.clamp(0.0, 1.0).min(frac);
        let fill = div().h_full().w(gpui::relative(frac)).rounded(px(3.)).bg(fill_bg);
        let fill: gpui::AnyElement = if crate::anim::reduced_motion() || from >= frac {
            fill.into_any_element()
        } else {
            fill.with_animation(
                SharedString::from(format!("kvm-notch-xfer-bar-{}-{}", tr.xfer, tr.progress_seq)),
                Animation::new(Duration::from_millis(250)).with_easing(gpui::ease_out_quint()),
                move |el, tt| el.w(gpui::relative(from + (frac - from) * tt)),
            )
            .into_any_element()
        };
        let xfer = tr.xfer;
        let cancel = chip(
            SharedString::from(format!("kvm-notch-xfer-cancel-{xfer}")),
            None,
            t("pill.kvm.cancel"),
            false,
            false,
            c,
            cx.listener(move |view, _: &ClickEvent, _, cx| {
                computers::cancel_transfer(xfer);
                view.refresh(cx);
            }),
        );
        div()
            .h(px(TRANSFER_H - 2.0 * CARD_MT))
            .flex_none()
            .mx(px(SIDE_PAD))
            .mt(px(CARD_MT))
            .px(px(10.))
            .py(px(8.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(5.))
            .rounded(px(16.))
            .bg(m3.map_or(c.text.opacity(0.08), |s| s.surface_container_high))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(24.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(c.text.opacity(0.08))
                            .child(
                                svg()
                                    .path(crate::icons::themed(if tr.outgoing { "icons/arrow-up.svg" } else { "icons/download.svg" }))
                                    .size(px(12.))
                                    .flex_none()
                                    .text_color(c.text),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("kvm-notch-xfer-title-{}", tr.xfer)))
                            .tooltip(crate::hover::tip_text(title.clone().into()))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .child(title),
                    )
                    .when(matches!(tr.state, TransferState::Running | TransferState::Reconnecting), |el| el.child(cancel)),
            )
            .child(div().h(px(6.)).flex_none().w_full().rounded(px(3.)).bg(track_bg).overflow_hidden().child(fill))
            .child(
                div()
                    .id(SharedString::from(format!("kvm-notch-xfer-sub-{}", tr.xfer)))
                    .tooltip(crate::hover::tip_text(subtitle.clone().into()))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(if bad { fill_bg } else { c.muted })
                    .child(subtitle),
            )
    }

    /// Una fila del historial del portapapeles: ícono por tipo, la muestra en
    /// una línea y, abajo, de dónde vino y cuándo; si llegó a otro equipo, un
    /// check a la derecha. Tocar una recopiable la vuelve a copiar.
    fn clip_row(&self, index: usize, entry: &ClipEntryRow, c: Ink, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, fallback) = match entry.kind {
            ClipViewKind::Text => ("icons/type.svg", "pill.devices.panel.clipPreviewText"),
            ClipViewKind::Image => ("icons/image.svg", "pill.devices.panel.clipPreviewImage"),
            ClipViewKind::Files => ("icons/file.svg", "pill.devices.panel.clipPreviewFiles"),
            ClipViewKind::Other => ("icons/clipboard.svg", "pill.devices.panel.clipPreviewOther"),
        };
        let preview = if entry.preview.is_empty() {
            t(fallback).to_string()
        } else {
            entry.preview.clone()
        };
        let origin = match &entry.from_name {
            Some(name) => tf("pill.devices.panel.clipFrom", &[("name", name)]),
            None => t("pill.devices.panel.clipHere").to_string(),
        };
        let subtitle = format!("{origin} · {}", computers::ago_text(entry.at));
        let seq = entry.seq;
        // Recopiando en segundo plano: la fila se ve apretada al tiro.
        let recopying = self.status.clip_recopying == Some(seq);
        let row = div()
            .id(SharedString::from(format!("kvm-notch-clip-{index}")))
            .h(px(CLIP_ROW_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(12.))
            .bg(c.text.opacity(0.05))
            .when(recopying, |el| el.opacity(0.55))
            .when(entry.can_recopy, |el| {
                el.cursor_pointer().on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    // La recopia corre en segundo plano; el refresco muestra
                    // la fila apretada al tiro y el aviso cuando termina.
                    computers::recopy_clip(seq);
                    view.refresh(cx);
                }))
            })
            .child(
                div()
                    .size(px(26.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(c.text.opacity(0.08))
                    .child(svg().path(crate::icons::themed(icon)).size(px(13.)).flex_none().text_color(c.text)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .id(SharedString::from(format!("kvm-notch-clip-preview-{index}")))
                            .tooltip(crate::hover::tip_text(preview.clone().into()))
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .child(preview),
                    )
                    .child(div().truncate().text_size(px(10.5)).text_color(c.muted).child(subtitle)),
            );
        if entry.delivered {
            row.child(
                div()
                    .id(SharedString::from(format!("kvm-notch-clip-delivered-{index}")))
                    .tooltip(crate::hover::tip_text(t("pill.devices.panel.clipDelivered").into()))
                    .flex_none()
                    .child(svg().path(crate::icons::themed("icons/circle-check.svg")).size(px(14.)).flex_none().text_color(c.ok)),
            )
        } else {
            row
        }
    }

    /// «Archivos recibidos»: el aviso de lo nuevo, el título y las últimas filas.
    fn received_section(&self, mut body: gpui::Div, status: &Status, c: Ink, cx: &mut Context<Self>) -> gpui::Div {
        if status.received_fresh {
            if let Some(file) = status.received.first() {
                body = body.child(Self::note(crate::received_files::fresh_banner(file), c.text, None));
            }
        }
        let clear = if status.received.is_empty() {
            None
        } else {
            Some(
                chip(
                    "kvm-notch-recv-clear",
                    None,
                    t("pill.kvm.receivedClear"),
                    false,
                    false,
                    c,
                    cx.listener(|view, _: &ClickEvent, _, cx| {
                        computers::clear_received();
                        view.refresh(cx);
                    }),
                )
                .into_any_element(),
            )
        };
        body = body.child(header(t("pill.kvm.receivedTitle"), clear, c));
        if status.received.is_empty() {
            return body.child(Self::note(t("pill.kvm.receivedEmpty"), c.muted, None));
        }
        for (index, file) in crate::received_files::shown(&status.received).iter().enumerate() {
            body = body.child(self.received_row(index, file, status.received_fresh && index == 0, c, cx));
        }
        // Lo demás sigue en Ajustes → Computadores.
        if crate::received_files::extra(&status.received) > 0 {
            let extra = crate::received_files::extra(&status.received);
            body = body.child(
                div()
                    .h(px(MORE_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .px(px(SIDE_PAD + 8.))
                    .child(chip(
                        "kvm-notch-recv-all",
                        Some("icons/chevron-right.svg"),
                        tf("pill.kvm.receivedAll", &[("n", &extra)]),
                        false,
                        false,
                        c,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Computers, cx));
                        }),
                    )),
            );
        }
        body
    }

    /// Una llegada en una sola línea compacta: ícono, nombre con elipsis y
    /// detalle, más tres botones de ícono (abrir, mostrar en carpeta, copiar
    /// el archivo para pegarlo en otra app). La fila entera se puede arrastrar
    /// afuera (al Finder, un correo, un chat); el clic en un botón no arrastra.
    /// Si ya no existe en disco, la fila se atenúa y solo dice que se fue.
    fn received_row(
        &self,
        index: usize,
        file: &crate::received_files::ReceivedFile,
        fresh: bool,
        c: Ink,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let existing: Vec<PathBuf> = file.paths.iter().filter(|p| p.exists()).cloned().collect();
        let title = crate::received_files::received_title(file);
        let subtitle = crate::received_files::subtitle(file);
        let m3 = crate::pill_look::content_scheme();
        let open_click = existing.clone();
        let actions = if existing.is_empty() {
            div().text_size(px(11.)).text_color(c.faint).child(t("pill.kvm.receivedGone")).into_any_element()
        } else {
            let open_paths = existing.clone();
            let reveal_path = crate::received_files::reveal_target(&existing).cloned().unwrap_or_default();
            let copy_paths = existing.clone();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .child(Self::icon_btn(
                    "kvm-notch-recv-open",
                    index,
                    "icons/external-link.svg",
                    t("pill.kvm.receivedOpen"),
                    c.text,
                    move |_: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(target) = crate::received_files::open_target(&open_paths) {
                            let _ = crate::paths::open(&target);
                        }
                    },
                ))
                .child(Self::icon_btn(
                    "kvm-notch-recv-reveal",
                    index,
                    "icons/folder-open.svg",
                    t("pill.kvm.receivedReveal"),
                    c.text,
                    move |_: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let _ = crate::paths::reveal(&reveal_path);
                    },
                ))
                .child(Self::icon_btn(
                    "kvm-notch-recv-copy",
                    index,
                    "icons/copy.svg",
                    t("pill.kvm.receivedCopyFile"),
                    c.text,
                    move |_: &ClickEvent, _, cx: &mut App| {
                        cx.stop_propagation();
                        let paths: Vec<String> = copy_paths.iter().map(|p| p.display().to_string()).collect();
                        // El archivo mismo al portapapeles (para pegarlo en el
                        // Finder o en un correo); si no cabe, su ruta como texto.
                        if crate::clip_image::write_files(&paths).is_err() {
                            cx.write_to_clipboard(ClipboardItem::new_string(crate::received_files::copy_text(&copy_paths)));
                        }
                    },
                ))
                .into_any_element()
        };
        div()
            .id(("kvm-notch-recv", index))
            .h(px(RECEIVED_H))
            .flex_none()
            .mx(px(SIDE_PAD))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(12.))
            // En M3, cada llegada en su tarjeta; la nueva, resaltada un rato.
            .when_some(m3, |el, s| el.rounded(px(16.)).bg(s.surface_container_high))
            .when(fresh && m3.is_none(), |el| el.bg(c.text.opacity(0.08)))
            .when(fresh, |el| el.border_1().border_color(c.text.opacity(0.2)))
            .child(
                div()
                    .id(("kvm-notch-recv-body", index))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .tooltip(crate::hover::tip_text(title.clone().into()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &MouseDownEvent, _, _| {
                            view.received_press = Some((index, event.position));
                            view.received_dragged = false;
                        }),
                    )
                    .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| view.maybe_start_drag(event, cx)))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, _| {
                        view.received_press = None;
                        // Clic en la fila (fuera de los botones): abre.
                        if !view.received_dragged {
                            if let Some(target) = crate::received_files::open_target(&open_click) {
                                let _ = crate::paths::open(&target);
                            }
                        }
                    }))
                    .child(
                        div()
                            .size(px(26.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(c.text.opacity(0.08))
                            .id(("kvm-notch-recv-icon", index))
                            .tooltip(crate::hover::tip_text(t("pill.kvm.receivedDragTip").into()))
                            .child(
                                svg()
                                    .path(crate::icons::themed(received_icon(file.paths.first())))
                                    .size(px(13.))
                                    .text_color(if existing.is_empty() { c.faint } else { c.text }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if existing.is_empty() { c.faint } else { c.text })
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(if existing.is_empty() { c.faint } else { c.muted })
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(actions)
    }

    /// El mouse se movió con el botón apretado sobre una fila de recibidos:
    /// pasado el umbral, el archivo se arrastra a otra app. Corre en una tarea
    /// aparte: el loop modal del arrastre (`DoDragDrop`, `NSDraggingSession`)
    /// sigue atendiendo eventos mientras dura.
    fn maybe_start_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((index, origin)) = self.received_press else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.received_press = None;
            return;
        }
        let delta = event.position - origin;
        if f32::from(delta.x).hypot(f32::from(delta.y)) < DRAG_THRESHOLD {
            return;
        }
        self.received_press = None;
        self.received_dragged = true;
        let paths: Vec<String> = self
            .status
            .received
            .get(index)
            .map(|file| file.paths.iter().filter(|p| p.exists()).map(|p| p.display().to_string()).collect())
            .unwrap_or_default();
        if paths.is_empty() {
            return;
        }
        cx.spawn(async move |_, _| {
            if let Err(error) = crate::drag::drag_files(&paths) {
                tracing::warn!(%error, "computadores: arrastre de recibido");
            }
        })
        .detach();
    }

    /// Un botón de ícono compacto (28 px) para las filas de recibidos, con su
    /// globito. El `id` lo hace único por fila y acción. En el notch denso se
    /// usan botones de 28 px como los redondos de las franjas (26 px): la fila
    /// de 42 px da el área de toque.
    pub(crate) fn icon_btn(
        name: &'static str,
        index: usize,
        icon: &'static str,
        tip: impl Into<SharedString>,
        fg: Hsla,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id((name, index))
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(14.))
            .cursor_pointer()
            .tooltip(crate::hover::tip_text(tip.into()))
            .on_click(on_click)
            .child(svg().path(crate::icons::themed(icon)).size(px(14.)).flex_none().text_color(fg))
            .hover_bg(SharedString::from(format!("{name}-{index}-fx")), fg.opacity(0.0), fg.opacity(0.08))
    }
}

/// «Ana, Luis está viendo tu pantalla»: los que miran, juntos (también en Ajustes).
pub(crate) fn watching_text(names: &[String]) -> String {
    let joined = names.join(", ");
    tf("pill.screen.watching", &[("name", &joined)])
}

/// «123 456»: el código para vincular, en dos grupos (también en el vistazo).
pub(crate) fn spaced_code(code: &str) -> String {
    code.chars().enumerate().flat_map(|(i, ch)| (i == 3).then_some(' ').into_iter().chain([ch])).collect()
}

/// El ícono según lo que llegó: imagen, audio, código, carpeta u otro archivo.
pub(crate) fn received_icon(first: Option<&PathBuf>) -> &'static str {
    let Some(path) = first else {
        return "icons/file.svg";
    };
    if path.is_dir() {
        return "icons/folder.svg";
    }
    match Path::new(path).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()) {
        Some(e) if ["png", "jpg", "jpeg", "gif", "webp", "svg", "heic", "bmp", "tiff"].contains(&e.as_str()) => "icons/image.svg",
        Some(e) if ["mp3", "wav", "m4a", "ogg", "oga", "flac", "aac", "opus", "qta", "weba", "m4b", "aiff", "caf", "amr", "wma"].contains(&e.as_str()) => "icons/audio-lines.svg",
        Some(e)
            if ["rs", "js", "ts", "tsx", "jsx", "py", "rb", "go", "java", "c", "h", "cpp", "cs", "swift", "kt", "json", "toml", "yaml", "yml", "xml", "html", "css"]
                .contains(&e.as_str()) =>
        {
            "icons/code.svg"
        }
        _ => "icons/file.svg",
    }
}

/// Este equipo al centro y el otro en uno de los cuatro lados; se toca el
/// lado. El mismo comportamiento que el de Ajustes (`computers::set_side`).
/// Lo usan este panel y el vistazo de la tira (`peeks.rs`, más chico con
/// `compact`); `key` hace únicos los ids y `after` vuelve a leer el estado.
pub(crate) fn side_picker(key: &str, peer: &PeerRow, compact: bool, c: Ink, after: Rc<dyn Fn(&mut App)>) -> gpui::Div {
    let paper: Hsla = rgb(0x1a1a18).into();
    // En M3: el lado elegido en el contenedor secundario y este equipo en
    // el más alto de la superficie.
    let m3 = crate::pill_look::content_scheme();
    let (chosen_bg, chosen_fg) = m3.map_or((c.text, paper), |s| (s.secondary_container, s.on_secondary_container));
    let here_bg = m3.map_or(c.text.opacity(0.12), |s| s.surface_container_highest);
    let (slot_w, slot_h, gap, text) = if compact { (SLOT_W_COMPACT, SLOT_H_COMPACT, SLOT_GAP_COMPACT, 9.0) } else { (SLOT_W, SLOT_H, SLOT_GAP, 9.5) };
    let slot = |side: Side| {
        let id = peer.id.clone();
        let after = after.clone();
        let el = div()
            .id(SharedString::from(format!("{key}-{side:?}")))
            .w(px(slot_w))
            .h(px(slot_h))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .px(px(4.))
            .rounded(px(7.))
            .text_size(px(text));
        // El lado elegido, claro con el nombre del otro (truncado, con el
        // nombre entero en el globito).
        if peer.side == Some(side) {
            return el
                .bg(chosen_bg)
                .text_color(chosen_fg)
                .font_weight(FontWeight::SEMIBOLD)
                .tooltip(crate::hover::tip_text(peer.name.clone().into()))
                .child(div().min_w_0().truncate().child(peer.name.clone()))
                .into_any_element();
        }
        el.border_1()
            .border_color(c.text.opacity(0.14))
            .text_color(c.faint)
            .cursor_pointer()
            .tooltip(crate::hover::tip(t("pill.kvm.sideTip")))
            .on_click(move |_: &ClickEvent, _, cx| {
                cx.stop_propagation();
                computers::set_side(&id, side);
                after(cx);
            })
            .child(side_label(side))
            .hover_bg(SharedString::from(format!("{key}-{side:?}-fx")), c.text.opacity(0.0), c.text.opacity(0.08))
            .into_any_element()
    };
    let here = div()
        .w(px(slot_w))
        .h(px(slot_h))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .rounded(px(7.))
        .bg(here_bg)
        .text_color(c.text)
        .text_size(px(text))
        .child(svg().path(crate::icons::themed("icons/monitor.svg")).size(px(10.)).flex_none().text_color(c.text))
        .child(t("pill.kvm.thisOne"));
    div()
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(gap))
        .child(slot(Side::Top))
        .child(div().flex().items_center().gap(px(gap)).child(slot(Side::Left)).child(here).child(slot(Side::Right)))
        .child(slot(Side::Bottom))
}

/// Lo que mide el dibujo de los lados (`side_picker`), ancho y alto.
pub(crate) fn side_picker_size(compact: bool) -> (f32, f32) {
    let (w, h, gap) = if compact { (SLOT_W_COMPACT, SLOT_H_COMPACT, SLOT_GAP_COMPACT) } else { (SLOT_W, SLOT_H, SLOT_GAP) };
    (w * 3.0 + gap * 2.0, h * 3.0 + gap * 2.0)
}

impl Render for ComputersNotch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ink();
        let status = self.status.clone();
        let mut body = div().flex().flex_col().pb(px(6.)).child(self.devices_header(c, cx));

        if !status.watched_by.is_empty() || status.controlled_by.is_some() {
            body = body.child(self.screen_watching(&status, c, cx));
        }
        for ask in &status.screen_asks {
            body = body.child(self.screen_ask(ask, c, cx));
        }
        if let Some(view) = &status.migration {
            body = body.child(crate::migrate_ui::notch_card(view, c, cx));
        }
        if let Some((name, code)) = &status.pair_code {
            body = body.child(self.pair_code(name, code, c));
        }
        if let Some(notice) = &status.notice {
            body = body.child(self.notice(notice, c, cx));
        }
        if status.paused && !status.enabled {
            // En pausa el servicio está apagado y no hay lista de equipos.
            body = body.child(Self::note(t("pill.devices.panel.pausedHint"), c.muted, None));
        } else if !status.running && !status.paused && status.enabled {
            let text = if status.starting { t("pill.kvm.starting") } else { "" };
            body = body.child(Self::note(text, c.muted, None));
        } else if status.peers.is_empty() {
            body = body.child(
                div()
                    .h(px(EMPTY_H))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(SIDE_PAD + 8.))
                    .child(div().flex_1().min_w_0().text_size(px(11.)).line_height(px(15.)).text_color(c.muted).child(t("pill.devices.panel.empty"))),
            );
        } else {
            // El cursor anda en otro equipo: cómo traerlo de vuelta, sin
            // tener que acordarse del atajo (y sin mover el mouse allá).
            if let Some(name) = &status.away {
                let keys = if cfg!(target_os = "macos") { "⌃⌥Esc" } else { "Ctrl+Alt+Esc" };
                body = body.child(Self::note(
                    tf("pill.kvm.awayHint", &[("name", &name), ("keys", &keys)]),
                    c.text,
                    Some(
                        chip(
                            "kvm-notch-come-back",
                            None,
                            t("pill.kvm.comeBack"),
                            true,
                            false,
                            c,
                            cx.listener(|view, _: &ClickEvent, _, cx| {
                                computers::come_back();
                                view.refresh(cx);
                            }),
                        )
                        .into_any_element(),
                    ),
                ));
            }
            for (index, peer) in status.peers.iter().enumerate() {
                let controlling = status.away.as_deref() == Some(peer.name.as_str());
                body = body.child(self.peer(index, peer, controlling, c, cx));
            }
        }
        // Vinculando desde Ajustes: el código del otro se escribe allá.
        if let Some((name, asking)) = status.pairing.as_ref().filter(|_| status.running) {
            let text = if *asking { tf("pill.kvm.typeCode", &[("name", name)]) } else { tf("pill.kvm.waiting", &[("name", name)]) };
            body = body.child(Self::note(text, c.muted, None));
        }
        // Un arrastre de archivos está en el borde: «suelta para mandar».
        if let Some(drag) = &status.drag_hint {
            let text = if drag.count <= 1 {
                tf("pill.devices.panel.xferDragOne", &[("name", &drag.name)])
            } else {
                tf("pill.devices.panel.xferDrag", &[("name", &drag.name), ("count", &drag.count)])
            };
            body = body.child(Self::note(text, c.text, None));
        }
        // Los envíos en curso o recién terminados, sobre la actividad.
        for transfer in &status.transfers {
            body = body.child(self.transfer_card(transfer, c, cx));
        }
        // Actividad reciente, en el espacio que antes quedaba vacío.
        if !status.activity.is_empty() {
            body = body.child(header(t("pill.devices.panel.activityTitle"), None, c));
            for (index, act) in status.activity.iter().take(5).enumerate() {
                body = body.child(self.activity_row(index, act, c));
            }
        }
        // El historial del portapapeles compartido, bajo la actividad.
        if !status.clip_history.is_empty() {
            body = body.child(header(t("pill.devices.panel.clipTitle"), None, c));
            for (index, entry) in status.clip_history.iter().take(5).enumerate() {
                body = body.child(self.clip_row(index, entry, c, cx));
            }
        }
        // El pie de la sección: vincular otro equipo y Ajustes.
        body = body.child(
            div()
                .h(px(PANEL_FOOTER_H))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(SIDE_PAD + 8.))
                .child(chip(
                    "kvm-notch-link",
                    Some("icons/plus.svg"),
                    t("pill.devices.panel.linkAnother"),
                    false,
                    false,
                    c,
                    cx.listener(|view, _: &ClickEvent, _, cx| {
                        computers::open_pairing();
                        cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Computers, cx));
                        view.refresh(cx);
                    }),
                ))
                .child(chip(
                    "kvm-notch-settings",
                    Some("icons/settings-2.svg"),
                    t("pill.kvm.inSettings"),
                    false,
                    false,
                    c,
                    cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Computers, cx));
                    }),
                )),
        );
        // Lo último que pasaron otros equipos.
        body = self.received_section(body, &status, c, cx);

        div().id("computers-notch").size_full().overflow_y_scroll().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computers::ScreenAccess;
    use std::time::{Instant, SystemTime};

    fn equipo() -> PeerRow {
        PeerRow {
            id: "pc".into(),
            name: "LENOVO".into(),
            mac: false,
            connected: true,
            side: Some(Side::Right),
            claim: None,
            sharing: true,
            screen: true,
            screen_access: ScreenAccess::Ask,
            screen_control: false,
            can_control: false,
            route: None,
            rtt_ms: Some(12),
            last_seen: None,
            connecting: false,
            migrate: false,
        }
    }

    fn envio(xfer: u64) -> Transfer {
        Transfer {
            xfer,
            id: "pc".into(),
            name: "LENOVO".into(),
            outgoing: xfer % 2 == 0,
            count: 1,
            total: 100,
            have: 50,
            bps: 10,
            state: TransferState::Running,
            reason: None,
            changed: Instant::now(),
            from_fraction: 0.0,
            progress_seq: 1,
        }
    }

    #[test]
    fn el_alto_vacio_es_la_suma_de_lo_que_se_dibuja() {
        let s = Status::default();
        // Encabezado + vacío + pie de la sección + recibidos (título y nota) + pb.
        assert_eq!(ComputersNotch::height_of(&s), 36.0 + 48.0 + 34.0 + 30.0 + 34.0 + 6.0);
    }

    #[test]
    fn las_tarjetas_con_aire_aportan_su_alto_menos_el_margen() {
        let mut s = Status::default();
        s.watched_by = vec!["Mac".into()];
        s.pair_code = Some(("Mac".into(), "123456".into()));
        s.screen_asks = vec![ScreenAsk { ask: 1, id: "a".into(), name: "Mac".into(), control: false, clipboard: false }];
        // Cada una va con `mt` de 3 y alto `H - 2*3`: aporta `H - 3`.
        let extra =
            (WATCHING_H - CARD_MT) + (CODE_H - CARD_MT) + (SCREEN_ASK_H - CARD_MT);
        assert_eq!(ComputersNotch::height_of(&s), ComputersNotch::height_of(&Status::default()) + extra);
    }

    #[test]
    fn con_todo_lleno_el_alto_es_el_de_lo_dibujado() {
        let mut s = Status { enabled: true, running: true, ..Status::default() };
        s.peers = vec![equipo()];
        s.transfers = (0..3).map(envio).collect();
        s.activity = (0..5)
            .map(|_| Activity { kind: ActivityKind::ClipText, id: "pc".into(), name: "LENOVO".into(), detail: None, at: SystemTime::now() })
            .collect();
        s.clip_history = (0..5)
            .map(|i| ClipEntryRow {
                seq: i,
                from_name: Some("LENOVO".into()),
                kind: ClipViewKind::Text,
                size: 10,
                preview: "hola".into(),
                at: SystemTime::now(),
                delivered: false,
                can_recopy: true,
            })
            .collect();
        // A mano, desde el dibujo: encabezado 36, tarjeta de equipo 132,
        // 3 envíos de 79 (82 - 3 del margen), actividad 30 + 5*32, historial
        // 30 + 5*40, pie 34, recibidos 30 + nota 34, y el `pb` final de 6.
        let esperado = 36.0 + 132.0 + 3.0 * 79.0 + (30.0 + 5.0 * 32.0) + (30.0 + 5.0 * 40.0) + 34.0 + 30.0 + 34.0 + 6.0;
        assert_eq!(ComputersNotch::height_of(&s), esperado);
    }
}
