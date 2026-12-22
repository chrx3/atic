//! La sección Equipos de la ventana de Ajustes: pausar todo de una vez, este
//! equipo con su código para vincular y, por equipo vinculado, un acordeón
//! con su lado, el mouse compartido y los permisos de pantalla y portapapeles.
//! El servicio vive en `computers.rs`; aquí se mira su estado cada segundo.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{canvas, div, prelude::*, px, svg, App, ClickEvent, ClipboardItem, Context, Entity, Focusable, Pixels, SharedString, Window};

use crate::anim::{cubic_bezier, segment};
use crate::computers::{self, Notice, PairWindow, PeerRow, Route, ScreenAccess, ScreenAsk, Status};
use crate::migrate_ui;
use atic_kvm::invite::InviteCode;
use crate::received_files::{self, ReceivedFile};
use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, card, field, heading, row, switch};
use crate::settings::{hsla, MUTED, TEXT};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};
use crate::text_input::TextInput;
use atic_kvm::Side;

/// Los interruptores de «Usar este mouse y teclado en él», uno por equipo
/// (los ids de `switch` son estáticos).
const SHARE_IDS: [&str; 8] = ["kvm-share-0", "kvm-share-1", "kvm-share-2", "kvm-share-3", "kvm-share-4", "kvm-share-5", "kvm-share-6", "kvm-share-7"];

/// Los selectores de «Ver tu pantalla», uno por equipo (los ids de
/// `SegmentedButtons` son estáticos).
const SCREEN_ACCESS_IDS: [&str; 8] = [
    "kvm-screen-access-0",
    "kvm-screen-access-1",
    "kvm-screen-access-2",
    "kvm-screen-access-3",
    "kvm-screen-access-4",
    "kvm-screen-access-5",
    "kvm-screen-access-6",
    "kvm-screen-access-7",
];

/// Los interruptores de «Puede controlar mi pantalla», uno por equipo.
const SCREEN_CONTROL_IDS: [&str; 8] = [
    "kvm-screen-control-0",
    "kvm-screen-control-1",
    "kvm-screen-control-2",
    "kvm-screen-control-3",
    "kvm-screen-control-4",
    "kvm-screen-control-5",
    "kvm-screen-control-6",
    "kvm-screen-control-7",
];

/// Los interruptores de «Portapapeles y archivos» en el detalle de cada
/// equipo: el ajuste es uno solo para todos (`set_clipboard`), el id es por fila.
const CLIPBOARD_IDS: [&str; 8] = [
    "kvm-clipboard-peer-0",
    "kvm-clipboard-peer-1",
    "kvm-clipboard-peer-2",
    "kvm-clipboard-peer-3",
    "kvm-clipboard-peer-4",
    "kvm-clipboard-peer-5",
    "kvm-clipboard-peer-6",
    "kvm-clipboard-peer-7",
];

/// El acordeón de un equipo (prototipo, sección 3): el contenedor crece en
/// ~620 ms y el contenido entra en el segundo tramo, 300 ms después. El
/// resorte va críticamente amortiguado (sin rebote) y se asienta un poco
/// después del fundido, así el contenido nunca queda a medio entrar.
const ACC_OPEN_SECS: f32 = 0.62;
const ACC_CONTENT_DELAY_SECS: f32 = 0.30;
const ACC_SPRING: gpui_m3::Spring = gpui_m3::Spring { stiffness: 120., damping_ratio: 1. };

/// El tamaño de cada lado en el dibujo de dónde está el otro.
const SLOT_W: f32 = 84.;
const SLOT_H: f32 = 48.;
const SLOT_GAP: f32 = 6.;

pub struct ComputersPane {
    status: Status,
    /// El código de 6 dígitos que muestra el otro equipo.
    code: Entity<TextInput>,
    /// El id del otro, pegado a mano (cuando la búsqueda no lo encuentra).
    peer_id: Entity<TextInput>,
    /// Ya se pedía el código en el cuadro anterior (para darle el foco una vez).
    asked: bool,
    copied: bool,
    error: Option<SharedString>,
    /// El equipo cuyo acordeón está abierto (uno solo a la vez).
    open_peer: Option<String>,
    /// Cuándo empezó a abrirse ese acordeón: de ahí sale el fundido del
    /// contenido (el progreso sale del estado, no de cuándo se dibujó).
    acc_since: Instant,
    /// Ya se tomó el primer equipo como abierto inicial.
    acc_init: bool,
    /// El equipo que espera la segunda toca de «Olvidar» (su confirmación).
    forget_armed: Option<String>,
    /// Si se muestra la tarjeta de «Vincular otro equipo».
    show_add: bool,
    /// Alturas naturales de cada acordeón, medidas al dibujarlo (de ahí sale
    /// el alto que anima `motion::expand`), una por índice de fila.
    acc_heights: [Rc<Cell<Pixels>>; 8],
    /// El estado del lienzo de pantallas (`layout_canvas.rs`): un solo
    /// acordeón abierto a la vez, así que un solo estado alcanza.
    canvas_state: Rc<RefCell<crate::layout_canvas::CanvasState>>,
    /// Antes de pasar los datos: qué hay, cuánto pesa y qué se lleva.
    migrate_dialog: Option<migrate_ui::Dialog>,
}

pub fn computers_pane(cx: &mut App) -> Entity<ComputersPane> {
    cx.new(|cx| {
        // El estado cambia solo (otro equipo se conecta o pide vincularse).
        cx.spawn(async move |pane, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let status = cx.background_spawn(async { computers::status() }).await;
            let alive = pane.update(cx, |pane: &mut ComputersPane, cx| {
                if pane.status != status {
                    pane.status = status;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        let code = cx.new(|cx| TextInput::new("000000", hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        let peer_id = cx.new(|cx| TextInput::new(t("pill.kvm.idPlaceholder"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        let mut pane = ComputersPane {
            status: computers::status(),
            code,
            peer_id,
            asked: false,
            copied: false,
            error: None,
            open_peer: None,
            acc_since: Instant::now(),
            acc_init: false,
            forget_armed: None,
            show_add: true,
            acc_heights: std::array::from_fn(|_| Rc::default()),
            canvas_state: Rc::new(RefCell::new(crate::layout_canvas::CanvasState::default())),
            migrate_dialog: None,
        };
        // Con `PILL_MIGRATE_DEMO=mandar`, el diálogo ya abierto para revisarlo.
        if crate::migrate::demo() == Some(crate::migrate::Demo::Send) {
            pane.open_migrate(crate::migrate::DEMO_PEER.into(), crate::migrate::DEMO_NAME.into(), cx);
        }
        pane
    })
}

impl ComputersPane {
    /// Vuelve a leer el estado al tiro (lo usa el lienzo de pantallas al
    /// guardar un orden nuevo, sin esperar al sondeo del segundo).
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.status = computers::status();
        cx.notify();
    }

    /// «Pasar mis datos»: abre el diálogo y los cuenta aparte.
    pub(crate) fn open_migrate(&mut self, peer: String, name: String, cx: &mut Context<Self>) {
        let selection = crate::migrate::Preview::default().defaults();
        self.migrate_dialog = Some(migrate_ui::Dialog { peer: peer.clone(), name, preview: None, selection });
        cx.spawn(async move |pane, cx| {
            let preview = cx.background_spawn(async { crate::migrate::preview() }).await;
            let preview = preview.map_err(|error| tracing::warn!(%error, "traspaso: no se pudieron contar los datos"));
            let _ = pane.update(cx, |pane: &mut ComputersPane, cx| {
                if let Some(dialog) = pane.migrate_dialog.as_mut().filter(|dialog| dialog.peer == peer) {
                    dialog.preview = Some(preview);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn close_migrate(&mut self, cx: &mut Context<Self>) {
        self.migrate_dialog = None;
        cx.notify();
    }

    pub(crate) fn set_migrate_selection(&mut self, selection: atic_core::migrate::Selection, cx: &mut Context<Self>) {
        if let Some(dialog) = self.migrate_dialog.as_mut() {
            dialog.selection = selection;
            cx.notify();
        }
    }

    pub(crate) fn send_migrate(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.migrate_dialog.take() else { return };
        crate::migrate::start(&dialog.peer, &dialog.name, dialog.selection);
        self.refresh(cx);
    }

    /// «Desvincular este equipo» desde el resumen del traspaso: deja puesta la
    /// misma confirmación de «Olvidar» al fondo de su acordeón.
    pub(crate) fn arm_forget(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.open_peer.as_deref() != Some(id) {
            self.toggle_peer(id, cx);
        }
        self.forget_armed = Some(id.to_string());
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.spawn(async move |pane, cx| {
            let searching = cx.background_spawn(async { computers::search() });
            // Que se vea «Buscando…» mientras escucha la red.
            cx.background_executor().timer(Duration::from_millis(50)).await;
            let _ = pane.update(cx, |pane, cx| pane.refresh(cx));
            searching.await;
            let _ = pane.update(cx, |pane, cx| pane.refresh(cx));
        })
        .detach();
    }

    fn pair(&mut self, id: String, name: Option<String>, cx: &mut Context<Self>) {
        self.error = computers::pair(&id, name).err().map(Into::into);
        self.code.update(cx, |input, cx| input.clear(cx));
        self.refresh(cx);
    }

    fn pair_by_id(&mut self, cx: &mut Context<Self>) {
        let id = self.peer_id.read(cx).text().trim().to_string();
        if id.is_empty() {
            return;
        }
        // Un código corto puede fallar al resolverse (y tarda): el texto queda
        // para corregirlo en vez de dictarlo de nuevo.
        let keep = InviteCode::parse(&id).is_some();
        self.pair(id, None, cx);
        if self.error.is_none() && !keep {
            self.peer_id.update(cx, |input, cx| input.clear(cx));
        }
    }

    fn submit_code(&mut self, cx: &mut Context<Self>) {
        let code = self.code.read(cx).text().to_string();
        if code.chars().filter(char::is_ascii_digit).count() != 6 {
            self.error = Some(t("pill.kvm.codeIncomplete").into());
            cx.notify();
            return;
        }
        self.error = None;
        computers::submit_code(&code);
        self.code.update(cx, |input, cx| input.clear(cx));
        self.refresh(cx);
    }

    /// El código que hay que escribir en el otro equipo, grande.
    fn pair_code(&self, name: &str, code: &str) -> impl IntoElement {
        let spaced: String = code.chars().enumerate().flat_map(|(i, c)| (i == 3).then_some(' ').into_iter().chain([c])).collect();
        card().child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .px(px(16.))
                .py(px(20.))
                .child(div().type_style(type_scale::TITLE_SMALL).child(tf("pill.kvm.codeTitle", &[("name", &name)])))
                .child(
                    div()
                        // El dato que hay que leer: el titular más grande de la sección, enfatizado.
                        .type_emphasized(type_scale::DISPLAY_SMALL)
                        .font_family(crate::fonts::MONO)
                        .text_color(hsla(TEXT))
                        .child(spaced),
                )
                .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.kvm.codeHint"))),
        )
    }

    /// Abre o cierra el acordeón de un equipo. Al abrir arranca el reloj del
    /// segundo tramo (el contenido entra 300 ms después de que el contenedor
    /// empezó a crecer); «Olvidar» a medias de otro equipo se desarma.
    fn toggle_peer(&mut self, id: &str, cx: &mut Context<Self>) {
        // El lienzo del acordeón que se cierra no sigue arrastrando ni asentándose.
        self.canvas_state.borrow_mut().reset();
        if self.open_peer.as_deref() == Some(id) {
            self.open_peer = None;
        } else {
            self.open_peer = Some(id.to_string());
            self.acc_since = Instant::now();
        }
        if self.forget_armed.as_deref() != Some(id) {
            self.forget_armed = None;
        }
        cx.notify();
    }

    /// La opacidad del contenido del acordeón abierto: 0 hasta los 300 ms y
    /// después entra con la curva emphasized decelerate hasta los 620 ms,
    /// calculado desde `acc_since`. Cerrando vale 1 (el contenido se va con
    /// el contenedor, recortado por él). Con movimiento reducido, directo.
    fn acc_fade(&self, open: bool, cx: &mut Context<Self>) -> f32 {
        if !open || crate::anim::reduced_motion() || gpui_m3::MotionSettings::get(cx).reduced {
            return 1.;
        }
        let elapsed = self.acc_since.elapsed().as_secs_f32();
        let tramo = segment(elapsed, ACC_CONTENT_DELAY_SECS, ACC_OPEN_SECS - ACC_CONTENT_DELAY_SECS);
        cubic_bezier(0.05, 0.7, 0.1, 1., tramo)
    }

    /// «Este equipo» primero: su nombre, si está visible en la red y el código
    /// corto para vincularlo desde cualquier red, siempre a mano (sin abrir
    /// nada más). Sin código publicado, el botón que abre el vínculo un rato.
    fn this_card(&self, status: &Status, cx: &mut Context<Self>) -> impl IntoElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let name = if status.this_name.trim().is_empty() {
            t("pill.kvm.thisComputer").to_string()
        } else {
            status.this_name.clone()
        };
        let state = if status.paused {
            t("pill.devices.settings.thisPaused")
        } else if status.running {
            t("pill.devices.settings.thisReady")
        } else {
            t("pill.kvm.starting")
        };
        let on_soft = scheme.on_primary_container;
        let code_label = div()
            .type_style(type_scale::LABEL_MEDIUM)
            .text_color(on_soft.opacity(0.8))
            .child(t("pill.devices.settings.linkCode"));
        let code_area: gpui::AnyElement = if let Some(code) = &status.invite_code {
            // Con espacios para leerlo en grupos, como el de 6 dígitos.
            let spaced = code.replace('-', " ");
            let minutes_hint = match &status.pair_window {
                PairWindow::Open { minutes } => Some(
                    div()
                        .type_style(type_scale::LABEL_SMALL)
                        .text_color(on_soft.opacity(0.8))
                        .child(tf("pill.kvm.inviteCodeHint", &[("minutes", minutes)])),
                ),
                _ => None,
            };
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .child(code_label)
                .child(div().type_emphasized(type_scale::TITLE_MEDIUM).font_family(crate::fonts::MONO).text_color(on_soft).child(spaced))
                .children(minutes_hint)
                .child(
                    gpui_m3::Button::new("kvm-this-code-close", t("pill.kvm.pairClose"))
                        .text()
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                            computers::close_pairing();
                            pane.refresh(cx);
                        })),
                )
                .into_any_element()
        } else if matches!(status.pair_window, PairWindow::Open { .. }) {
            // Puerta abierta pero código sin publicar todavía (se deriva y se
            // publica en segundos): que se sepa que viene en camino.
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .child(code_label)
                .child(div().type_style(type_scale::BODY_SMALL).text_color(on_soft.opacity(0.8)).child(t("pill.kvm.invitePreparing")))
                .child(div().type_style(type_scale::LABEL_SMALL).text_color(on_soft.opacity(0.8)).child(t("pill.kvm.invitePreparingHint")))
                .into_any_element()
        } else if let PairWindow::Locked { minutes } = status.pair_window {
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .child(code_label)
                .child(div().type_style(type_scale::BODY_SMALL).text_color(on_soft).child(tf("pill.kvm.pairLocked", &[("minutes", &minutes)])))
                .child(div().type_style(type_scale::LABEL_SMALL).text_color(on_soft.opacity(0.8)).child(t("pill.kvm.pairLockedHint")))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(6.))
                .child(code_label)
                .child(
                    gpui_m3::Button::new("kvm-this-show-code", t("pill.devices.settings.showLinkCode"))
                        .tonal()
                        .size(gpui_m3::ButtonSize::Small)
                        .disabled(status.paused || !status.running)
                        .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                            computers::open_pairing();
                            pane.refresh(cx);
                        })),
                )
                .into_any_element()
        };
        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .px(px(18.))
            .py(px(16.))
            .rounded(gpui_m3::corner::XL)
            .bg(scheme.primary_container)
            .text_color(on_soft)
            .child(
                div()
                    .size(px(46.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(gpui_m3::corner::L)
                    .bg(scheme.primary)
                    .text_color(scheme.on_primary)
                    .type_emphasized(type_scale::BODY_LARGE)
                    .child(initials(&name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().type_emphasized(type_scale::BODY_LARGE).truncate().child(name))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(on_soft.opacity(0.85)).child(state)),
            )
            .child(div().flex_none().child(code_area))
    }

    /// La zona del orden de pantallas de un equipo: el lienzo arrastrable
    /// (`layout_canvas.rs`) cuando el documento `layout3` ubica a este
    /// equipo y al propio; si no (equipo viejo sin documento), el selector
    /// de lado de siempre, que al elegir actualiza el documento. La fila
    /// de reclamo de abajo se queda en los dos casos.
    fn layout_editor(&self, index: usize, peer: &PeerRow, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let doc = computers::layout3();
        let this_id = if self.status.id.is_empty() {
            computers::this_id().unwrap_or_default()
        } else {
            self.status.id.clone()
        };
        let on_canvas = doc.as_ref().is_some_and(|d| {
            !this_id.is_empty()
                && d.devices.iter().any(|x| x.id == this_id)
                && d.devices.iter().any(|x| x.id == peer.id)
        });
        let hint: SharedString = if on_canvas {
            t("pill.devices.canvas.hint").into()
        } else {
            tf("pill.kvm.whereHint", &[("name", &peer.name)]).into()
        };
        let mut zone = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(16.))
                    .pt(px(14.))
                    .child(div().type_style(type_scale::BODY_LARGE).child(t("pill.kvm.where")))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(hint)),
            );
        if on_canvas {
            let mut names: BTreeMap<String, String> =
                self.status.peers.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
            // Los celulares (con la opción prendida) salen en el mismo
            // lienzo: su documento es una copia local, el compartido no
            // los trae.
            let (merged, _, phones) = computers::canvas_doc();
            for (id, name, _) in &phones {
                names.entry(id.clone()).or_insert_with(|| name.clone());
            }
            zone = zone.child(crate::layout_canvas::canvas(
                index,
                &peer.id,
                merged,
                &this_id,
                &names,
                &phones,
                self.canvas_state.clone(),
                window,
                cx,
            ));
        } else {
            zone = zone.child(side_picker(index, peer, window, cx));
        }
        // El otro dice otra cosa y no se pone de acuerdo solo (versión anterior).
        if let Some(side) = peer.claim {
            let claim_id = peer.id.clone();
            zone = zone.child(row(
                tf(claim_key(side), &[("name", &peer.name)]),
                t("pill.kvm.claimHint"),
                button(
                    SharedString::from(format!("kvm-claim-{index}")),
                    t("pill.kvm.useClaim"),
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        computers::use_claim(&claim_id);
                        pane.refresh(cx);
                    }),
                ),
            ));
        }
        zone.into_any_element()
    }

    /// El lienzo cuando no hay ningún computador vinculado pero sí un
    /// celular con «Pasar el mouse al celular» prendido: el mismo lienzo
    /// de siempre, con este equipo y el celular. `None` si no hay celular
    /// que mostrar.
    fn phones_editor(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let (doc, this_id, phones) = computers::canvas_doc();
        let first = phones.first()?;
        let mut names: BTreeMap<String, String> = phones.iter().map(|(id, name, _)| (id.clone(), name.clone())).collect();
        names.insert(this_id.clone(), String::new());
        let zone = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(16.))
                    .pt(px(14.))
                    .child(div().type_style(type_scale::BODY_LARGE).child(t("pill.devices.canvas.phonesTitle")))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.devices.canvas.phonesHint"))),
            )
            .child(crate::layout_canvas::canvas(
                8,
                &first.0,
                doc,
                &this_id,
                &names,
                &phones,
                self.canvas_state.clone(),
                window,
                cx,
            ));
        Some(card().child(zone).into_any_element())
    }

    /// «Olvidar este equipo» al fondo del detalle, en rojo y en dos pasos:
    /// la primera toca arma la confirmación; la segunda olvida de verdad.
    fn forget_area(&self, index: usize, peer: &PeerRow, scheme: gpui_m3::Scheme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let armed = self.forget_armed.as_deref() == Some(peer.id.as_str());
        let mut area = div().px(px(16.)).pt(px(10.)).flex().flex_col().items_start().gap(px(8.));
        if !armed {
            let forget_id = peer.id.clone();
            area = area.child(danger_text_button(
                SharedString::from(format!("kvm-forget-{index}")),
                t("pill.devices.settings.forgetThis"),
                scheme.error,
                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.forget_armed = Some(forget_id.clone());
                    cx.notify();
                }),
                window,
                cx,
            ));
            return area.into_any_element();
        }
        let confirm_id = peer.id.clone();
        area = area
            .child(
                div()
                    .type_style(type_scale::BODY_MEDIUM)
                    .text_color(hsla(MUTED))
                    .child(tf("pill.devices.settings.forgetConfirm", &[("name", &peer.name)])),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(button(
                        SharedString::from(format!("kvm-forget-cancel-{index}")),
                        t("pill.kvm.cancel"),
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            pane.forget_armed = None;
                            cx.notify();
                        }),
                    ))
                    .child(danger_text_button(
                        SharedString::from(format!("kvm-forget-yes-{index}")),
                        t("pill.kvm.forget"),
                        scheme.error,
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            computers::forget(&confirm_id);
                            pane.forget_armed = None;
                            if pane.open_peer.as_deref() == Some(confirm_id.as_str()) {
                                pane.open_peer = None;
                            }
                            pane.refresh(cx);
                        }),
                        window,
                        cx,
                    )),
            );
        area.into_any_element()
    }

    /// Un equipo vinculado, como acordeón: cabecera con su estado y, abierto,
    /// el orden de pantallas y sus permisos. Uno abierto a la vez.
    fn peer(&self, index: usize, peer: &PeerRow, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let open = self.open_peer.as_deref() == Some(peer.id.as_str());
        let toggle_id = peer.id.clone();
        // La cabecera manda el toggle: punto de estado, nombre y estado a la
        // izquierda, y el chevrón que gira con resorte al abrir o cerrar.
        let head_id: gpui::ElementId = SharedString::from(format!("kvm-acc-head-{index}")).into();
        let turn = gpui_m3::motion::animate_f32(
            gpui_m3::motion::key(&head_id, "chevron"),
            gpui_m3::Spring::SPATIAL_FAST,
            if open { std::f32::consts::PI } else { 0. },
            window,
            cx,
        );
        let dot = if peer.connected {
            scheme.success
        } else if peer.connecting {
            scheme.warning
        } else {
            scheme.outline
        };
        let header = div()
            .id(head_id.clone())
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .py(px(14.))
            .cursor_pointer()
            .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| pane.toggle_peer(&toggle_id, cx)))
            .child(div().size(px(9.)).flex_none().rounded(gpui_m3::corner::FULL).bg(dot))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().type_emphasized(type_scale::BODY_LARGE).truncate().child(peer.name.clone()))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(scheme.on_surface_variant).truncate().child(peer_status_text(peer))),
            )
            .child(gpui_m3::Icon::new("chevron-down").size(px(16.)).color(scheme.on_surface_variant).rotate(turn))
            .map(|el| gpui_m3::interaction::keyboard_focus(el, &head_id, gpui::Corners::all(gpui_m3::corner::L), false, window, cx))
            .fx(SharedString::from(format!("kvm-acc-head-{index}-fx")), move |el, h| {
                el.bg(scheme.on_surface.opacity(crate::settings::state_layer(&h)))
            });
        // El cuerpo solo se arma mientras el acordeón está abierto o
        // cerrándose: crece desde la cabecera (container transform, ~620 ms),
        // recortado por el marco, y el contenido entra en el segundo tramo.
        // `motion::expand` pide cuadros solo mientras se mueve.
        let expand = if let Some(height) = self.acc_heights.get(index) {
            gpui_m3::motion::expand(
                SharedString::from(format!("kvm-acc-expand-{index}")),
                open,
                height.get(),
                ACC_SPRING,
                window,
                cx,
            )
        } else if open {
            gpui_m3::motion::Expand::Natural
        } else {
            gpui_m3::motion::Expand::Hidden
        };
        let mut acc = div()
            .flex()
            .flex_col()
            .rounded(gpui_m3::corner::XL)
            .bg(scheme.surface_container)
            .overflow_hidden()
            .child(header);
        if expand != gpui_m3::motion::Expand::Hidden {
            let fade = self.acc_fade(open, cx);
            let mut body = div().flex().flex_col().pb(px(10.));
            if peer.connected {
                // Dos formas de usar el otro equipo: su pantalla en una ventana, o este mouse
                // cruzando hacia su pantalla.
                if peer.screen {
                    let open = |control: bool| {
                        let (id, name, pane) = (peer.id.clone(), peer.name.clone(), cx.entity().downgrade());
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            computers::view_screen(&id, &name, control, cx);
                            let _ = pane.update(cx, |pane, cx| pane.refresh(cx));
                        }
                    };
                    let view_btn = button(SharedString::from(format!("kvm-view-screen-{index}")), t("pill.screen.viewOnly"), open(false));
                    let control_btn = peer.can_control.then(|| {
                        gpui_m3::Button::new(SharedString::from(format!("kvm-control-screen-{index}")), t("pill.screen.control"))
                            .filled()
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(open(true))
                    });
                    body = body.child(row(
                        t("pill.devices.settings.windowTitle"),
                        tf("pill.devices.settings.controlPeer", &[("name", &peer.name)]),
                        div().flex().items_center().gap(px(8.)).child(view_btn).children(control_btn),
                    ));
                }
                let sharing = peer.sharing;
                // El texto dice por dónde se pasa según el documento: el
                // lado derivado (`peer.side`) solo si las pantallas se
                // tocan y solapan; si no, el borde iluminado del lienzo.
                let share_hint: SharedString = if sharing {
                    let touching = computers::layout3()
                        .as_ref()
                        .is_some_and(|d| crate::layout_canvas::touches(d, &self.status.id, &peer.id));
                    match (touching, peer.side) {
                        (true, Some(side)) => tf("pill.devices.settings.shareToPeer", &[("side", &side_edge(side))]).into(),
                        _ => t("pill.devices.canvas.shareEdge").into(),
                    }
                } else {
                    t("pill.kvm.shareHint").into()
                };
                let share_id = peer.id.clone();
                // El portapapeles es uno solo para todos los equipos: la fila
                // lo dice en su ayuda y manda el mismo ajuste desde cualquier
                // acordeón.
                let clipboard = self.status.clipboard;
                body = body
                    .child(row(
                        t("pill.devices.settings.shareTitle"),
                        share_hint,
                        switch(
                            SHARE_IDS.get(index).copied().unwrap_or("kvm-share-x"),
                            sharing,
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                computers::set_sharing(&share_id, !sharing);
                                pane.refresh(cx);
                            }),
                        ),
                    ))
                    .child(self.layout_editor(index, peer, window, cx))
                    // Quién puede ver la pantalla de este equipo.
                    .child(stacked(
                        t("pill.devices.settings.screenAccessTitle").to_string(),
                        t("pill.screen.accessHint"),
                        self.screen_access_picker(index, peer, cx),
                    ))
                    // Si además puede controlarla mientras la mira (apagado sin
                    // ver, o si el otro no tiene Atic al día para entenderlo).
                    .child(self.screen_control_row(index, peer, cx))
                    .child(row(
                        t("pill.devices.settings.clipboardFiles"),
                        t("pill.devices.settings.clipboardFilesHint"),
                        switch(
                            CLIPBOARD_IDS.get(index).copied().unwrap_or("kvm-clipboard-x"),
                            clipboard,
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                computers::set_clipboard(!clipboard);
                                pane.refresh(cx);
                            }),
                        ),
                    ));
            } else {
                let retry_id = peer.id.clone();
                let text = if peer.connecting {
                    t("pill.devices.settings.connectingBody")
                } else {
                    t("pill.devices.settings.offlineBody")
                };
                body = body.child(
                    div()
                        .px(px(16.))
                        .pt(px(4.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(text))
                        .child(div().child(button(
                            SharedString::from(format!("kvm-retry-{index}")),
                            t("pill.devices.settings.retry"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                computers::retry(&retry_id);
                                pane.refresh(cx);
                            }),
                        ))),
                );
            }
            // Pasar los datos a este equipo, o cómo va.
            body = body.children(migrate_ui::peer_section(peer, self.status.migration.as_ref(), self.migrate_dialog.as_ref(), cx));
            body = body.child(self.forget_area(index, peer, scheme, window, cx));
            // Medir el alto natural (el marco de `dictation_settings`): de ahí
            // sale el alto que anima el acordeón en el cuadro siguiente.
            let measure: Option<gpui::AnyElement> = self.acc_heights.get(index).map(|height| {
                let height = height.clone();
                canvas(move |bounds, _, _| height.set(bounds.size.height), |_, _, _, _| {}).absolute().size_full().into_any_element()
            });
            let inner: gpui::AnyElement = match measure {
                Some(measure) => div().relative().child(body).child(measure).into_any_element(),
                None => body.into_any_element(),
            };
            let wrapped = match expand {
                gpui_m3::motion::Expand::Clipped(h) => div().h(h).overflow_hidden().child(inner).opacity(fade).into_any_element(),
                _ => div().child(inner).opacity(fade).into_any_element(),
            };
            acc = acc.child(wrapped);
        }
        acc
    }

    /// «Puede controlar mi pantalla»: el permiso de usar este mouse y este
    /// teclado mientras ese equipo mira. Deshabilitado si no puede ver la
    /// pantalla o si no entiende controlar todavía.
    fn screen_control_row(&self, index: usize, peer: &PeerRow, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = peer.screen_access == ScreenAccess::Never || !peer.can_control;
        let hint: SharedString = if peer.can_control {
            t("pill.screen.controlAccessHint").into()
        } else {
            tf("pill.screen.controlUpdate", &[("name", &peer.name)]).into()
        };
        let control_id = peer.id.clone();
        let view = cx.entity().downgrade();
        row(
            t("pill.screen.controlAccess"),
            hint,
            gpui_m3::Switch::new(SCREEN_CONTROL_IDS.get(index).copied().unwrap_or("kvm-screen-control-x"), peer.screen_control)
                .disabled(disabled)
                .on_toggle(move |on, _, cx| {
                    computers::set_screen_control(&control_id, on);
                    let _ = view.update(cx, |pane, cx| pane.refresh(cx));
                }),
        )
    }

    /// «No / Preguntar cada vez / Siempre»: si ese equipo puede ver esta
    /// pantalla sin pedir permiso cada vez.
    fn screen_access_picker(&self, index: usize, peer: &PeerRow, cx: &mut Context<Self>) -> impl IntoElement {
        let options = [ScreenAccess::Never, ScreenAccess::Ask, ScreenAccess::Always];
        let selected = options.iter().position(|access| *access == peer.screen_access).unwrap_or(1);
        let id = peer.id.clone();
        let view = cx.entity().downgrade();
        gpui_m3::SegmentedButtons::new(
            SCREEN_ACCESS_IDS.get(index).copied().unwrap_or("kvm-screen-access-x"),
            [
                gpui_m3::Segment::label(t("pill.screen.accessNever")),
                gpui_m3::Segment::label(t("pill.screen.accessAsk")),
                gpui_m3::Segment::label(t("pill.screen.accessAlways")),
            ],
            selected,
        )
        .sliding(crate::theme::sliding_segments())
        .on_change(move |ix, _, cx| {
            let Some(access) = options.get(ix).copied() else {
                return;
            };
            computers::set_screen_access(&id, access);
            let _ = view.update(cx, |pane, cx| pane.refresh(cx));
        })
    }

    /// Un pedido de pantalla, con las mismas tres respuestas que en el notch
    /// pero con la ropa de Ajustes: «Aceptar» llena, las otras tonales.
    fn screen_ask(&self, ask: &ScreenAsk, cx: &mut Context<Self>) -> impl IntoElement {
        let ask_id = ask.ask;
        let (title, hint) = ask.texts();
        card().child(stacked(
            title,
            hint,
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(button(
                    SharedString::from(format!("kvm-screen-refuse-{ask_id}")),
                    t("pill.screen.refuse"),
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        computers::answer_screen(ask_id, computers::ScreenAnswer::Refuse);
                        pane.refresh(cx);
                    }),
                ))
                .children(ask.can_view_only().then(|| {
                    button(
                        SharedString::from(format!("kvm-screen-view-{ask_id}")),
                        t("pill.screen.viewOnly"),
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            computers::answer_screen(ask_id, computers::ScreenAnswer::ViewOnly);
                            pane.refresh(cx);
                        }),
                    )
                }))
                .child(button(
                    SharedString::from(format!("kvm-screen-always-{ask_id}")),
                    t("pill.screen.always"),
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        computers::answer_screen(ask_id, computers::ScreenAnswer::Always);
                        pane.refresh(cx);
                    }),
                ))
                .child(
                    gpui_m3::Button::new(SharedString::from(format!("kvm-screen-accept-{ask_id}")), t("pill.screen.accept"))
                        .filled()
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            computers::answer_screen(ask_id, computers::ScreenAnswer::Allow);
                            pane.refresh(cx);
                        })),
                ),
        ))
    }

    /// El aviso de que otro equipo está viendo esta pantalla, con el botón
    /// para dejar de compartir: el mismo aviso de error de la sección.
    fn screen_watching(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match &self.status.controlled_by {
            Some((name, true)) => tf("pill.screen.watchingControlPaused", &[("name", name)]),
            Some((name, false)) => tf("pill.screen.watchingControl", &[("name", name)]),
            None => crate::computers_notch::watching_text(&self.status.watched_by),
        };
        gpui_m3::Banner::new("kvm-screen-watching")
            .warning()
            .icon("alert")
            .text(text)
            .action(button("kvm-screen-stop".into(), t("pill.screen.stop"), cx.listener(|pane, _: &ClickEvent, _, cx| {
                computers::stop_screen_share();
                pane.refresh(cx);
            })))
    }

    /// «Archivos recibidos»: la lista completa (en el notch van las últimas).
    fn received_section(&self, mut body: gpui::Div, status: &Status, cx: &mut Context<Self>) -> gpui::Div {
        body = body.child(heading(t("pill.kvm.receivedTitle")));
        if status.received.is_empty() {
            return body.child(card().child(row(t("pill.kvm.receivedEmpty"), "", div())));
        }
        let mut list = div().flex().flex_col().gap(px(12.));
        for (index, file) in status.received.iter().enumerate() {
            list = list.child(self.received_row(index, file));
        }
        body.child(list).child(
            div().pt(px(8.)).child(button(
                "kvm-received-clear".into(),
                t("pill.kvm.receivedClear"),
                cx.listener(|pane, _: &ClickEvent, _, cx| {
                    computers::clear_received();
                    pane.refresh(cx);
                }),
            )),
        )
    }

    /// Una llegada en una fila compacta: ícono, nombre y detalle, más abrir,
    /// mostrar en carpeta y copiar el archivo para pegarlo en otra app. Si ya
    /// no existe en disco, solo dice que se fue, sin acciones.
    fn received_row(&self, index: usize, file: &ReceivedFile) -> impl IntoElement {
        let existing: Vec<PathBuf> = file.paths.iter().filter(|p| p.exists()).cloned().collect();
        if existing.is_empty() {
            return card().child(row(received_files::received_title(file), t("pill.kvm.receivedGone"), div())).into_any_element();
        }
        let open_paths = existing.clone();
        let reveal_path = received_files::reveal_target(&existing).cloned().unwrap_or_default();
        let copy_paths = existing.clone();
        let title = received_files::received_title(file);
        card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .size(px(30.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(10.))
                            .bg(hsla(TEXT).opacity(0.08))
                            .child(
                                svg()
                                    .path(crate::icons::themed(crate::computers_notch::received_icon(file.paths.first())))
                                    .size(px(14.))
                                    .text_color(hsla(TEXT)),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .id(("kvm-settings-recv-title", index))
                            .tooltip(crate::hover::tip_text(title.clone().into()))
                            .child(div().truncate().type_style(type_scale::BODY_LARGE).child(title))
                            .child(
                                div()
                                    .truncate()
                                    .type_style(type_scale::BODY_MEDIUM)
                                    .text_color(hsla(MUTED))
                                    .child(received_files::subtitle(file)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(crate::computers_notch::ComputersNotch::icon_btn(
                                "kvm-set-recv-open",
                                index,
                                "icons/external-link.svg",
                                t("pill.kvm.receivedOpen"),
                                hsla(TEXT),
                                move |_: &ClickEvent, _, _| {
                                    if let Some(target) = received_files::open_target(&open_paths) {
                                        let _ = crate::paths::open(&target);
                                    }
                                },
                            ))
                            .child(crate::computers_notch::ComputersNotch::icon_btn(
                                "kvm-set-recv-reveal",
                                index,
                                "icons/folder-open.svg",
                                t("pill.kvm.receivedReveal"),
                                hsla(TEXT),
                                move |_: &ClickEvent, _, _| {
                                    let _ = crate::paths::reveal(&reveal_path);
                                },
                            ))
                            .child(crate::computers_notch::ComputersNotch::icon_btn(
                                "kvm-set-recv-copy",
                                index,
                                "icons/copy.svg",
                                t("pill.kvm.receivedCopyFile"),
                                hsla(TEXT),
                                move |_: &ClickEvent, _, cx: &mut App| {
                                    let paths: Vec<String> = copy_paths.iter().map(|p| p.display().to_string()).collect();
                                    if crate::clip_image::write_files(&paths).is_err() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(received_files::copy_text(&copy_paths)));
                                    }
                                },
                            )),
                    ),
            )
            .into_any_element()
    }

    /// Buscar en la red, vincular por id y el id propio.
    fn add(&self, status: &Status, cx: &mut Context<Self>) -> impl IntoElement {
        let search_control = if status.searching {
            div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.kvm.searching")).into_any_element()
        } else {
            button("kvm-search".into(), t("pill.kvm.searchButton"), cx.listener(|pane, _: &ClickEvent, _, cx| pane.search(cx)))
        };
        // La ventana de vínculo y su código viven en «Este equipo» (arriba);
        // acá queda el flujo de siempre para sumar otro equipo.
        let mut add = card().child(row(t("pill.kvm.search"), t("pill.kvm.searchHint"), search_control));

        // Lo que encontró la búsqueda.
        match &status.nearby {
            Some(found) if found.is_empty() && !status.searching => {
                add = add.child(row(t("pill.kvm.noneFound"), t("pill.kvm.noneFoundHint"), div()));
            }
            Some(found) => {
                for (index, (id, name)) in found.iter().cloned().enumerate() {
                    let short: String = id.chars().take(10).collect();
                    let busy = status.pairing.is_some();
                    add = add.child(row(
                        name.clone(),
                        short,
                        if busy {
                            div().into_any_element()
                        } else {
                            button(
                                SharedString::from(format!("kvm-pair-{index}")),
                                t("pill.kvm.pair"),
                                cx.listener(move |pane, _: &ClickEvent, _, cx| pane.pair(id.clone(), Some(name.clone()), cx)),
                            )
                        },
                    ));
                }
            }
            None => {}
        }

        // Vinculando: primero se espera al otro; cuando muestra su código, se escribe aquí.
        if let Some((name, asking)) = &status.pairing {
            let cancel = button("kvm-pair-cancel".into(), t("pill.kvm.cancel"), cx.listener(|pane, _: &ClickEvent, _, cx| {
                computers::cancel_pair();
                pane.refresh(cx);
            }));
            add = add.child(if *asking {
                stacked(
                    tf("pill.kvm.typeCode", &[("name", name)]),
                    t("pill.kvm.typeCodeHintMinute"),
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(field(&self.code))
                        .child(button("kvm-code-ok".into(), t("pill.kvm.pair"), cx.listener(|pane, _: &ClickEvent, _, cx| pane.submit_code(cx))))
                        .child(cancel),
                )
                .into_any_element()
            } else {
                row(tf("pill.kvm.waiting", &[("name", name)]), t("pill.kvm.waitingHint"), cancel).into_any_element()
            });
        }

        // Resolviendo un código corto en el directorio: todavía no se sabe el id.
        if let Some(code) = &status.resolving {
            let cancel = button("kvm-resolving-cancel".into(), t("pill.kvm.cancel"), cx.listener(|pane, _: &ClickEvent, _, cx| {
                computers::cancel_pair();
                pane.refresh(cx);
            }));
            add = add.child(stacked(
                tf("pill.kvm.resolving", &[("code", code)]),
                t("pill.kvm.resolvingHint"),
                div().flex().flex_wrap().items_center().gap(px(8.)).child(cancel),
            ));
        }

        // Por el id: cuando el firewall bloquea la búsqueda.
        add = add.child(stacked(
            t("pill.kvm.byId").into(),
            t("pill.kvm.byIdHint"),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(field(&self.peer_id))
                .when(status.pairing.is_none() && status.resolving.is_none(), |el| {
                    el.child(button("kvm-pair-id".into(), t("pill.kvm.pair"), cx.listener(|pane, _: &ClickEvent, _, cx| pane.pair_by_id(cx))))
                }),
        ));

        if !status.id.is_empty() {
            let own: String = status.id.clone();
            let shown = if own.len() > 20 { format!("{}…{}", &own[..10], &own[own.len() - 6..]) } else { own.clone() };
            add = add.child(row(
                t("pill.kvm.ownId"),
                shown,
                button(
                    "kvm-copy-id".into(),
                    if self.copied { t("pill.kvm.copied") } else { t("pill.kvm.copy") },
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(own.clone()));
                        pane.copied = true;
                        cx.notify();
                    }),
                ),
            ));
        }
        add
    }

    fn notice(&self, notice: &Notice, cx: &mut Context<Self>) -> gpui::AnyElement {
        match notice {
            Notice::Permission => {
                // macOS: llevar a la sección de permisos de la pill.
                let control = if cfg!(target_os = "macos") {
                    button("kvm-permissions".into(), t("pill.kvm.openPermissions"), cx.listener(|_, _: &ClickEvent, _, cx| {
                        computers::dismiss_notice();
                        cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Permissions, cx));
                    }))
                } else {
                    div().into_any_element()
                };
                card()
                    .child(row(t("pill.kvm.permissionTitle"), t("pill.kvm.permissionHint"), control))
                    .into_any_element()
            }
            Notice::Info(text) => note(text.clone()).into_any_element(),
            Notice::Error(text) => warning("kvm-notice-error", text.clone()).into_any_element(),
        }
    }
}

impl Render for ComputersPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        // Cuando el otro muestra su código, el campo toma el foco (una vez).
        let asking = status.pairing.as_ref().is_some_and(|(_, asking)| *asking);
        if asking && !self.asked {
            self.code.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.asked = asking;

        // La primera vez, el primer equipo va abierto (sin animar: ya lleva
        // abierto más de lo que dura el fundido y `expand` parte en reposo).
        if !self.acc_init && !status.peers.is_empty() {
            self.acc_init = true;
            self.open_peer = Some(status.peers[0].id.clone());
            self.acc_since = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or_else(Instant::now);
        }

        // En la demo de «mandar», el diálogo va arriba, a la vista sin desplazarse.
        let demo_dialog = (crate::migrate::demo() == Some(crate::migrate::Demo::Send))
            .then(|| {
                let dialog = self.migrate_dialog.as_ref()?;
                Some(div().pb(px(12.)).child(card().child(migrate_ui::dialog_block(dialog, cx))))
            })
            .flatten();

        // Sin interruptor global: «Pausar»/«Reanudar» corta todo de una vez.
        let paused = status.paused;
        let pause_label = if paused {
            t("pill.devices.settings.resume")
        } else {
            t("pill.devices.settings.pause")
        };
        let mut body = div().flex().flex_col().children(demo_dialog).child(card().child(row(
            pause_label,
            if paused {
                t("pill.devices.settings.resumeHint")
            } else {
                t("pill.devices.settings.pauseHint")
            },
            gpui_m3::Button::new("kvm-pause-toggle", pause_label)
                .tonal()
                .size(gpui_m3::ButtonSize::Small)
                .disabled(status.starting)
                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    computers::set_paused(!paused);
                    pane.error = None;
                    pane.refresh(cx);
                })),
        )));

        if let Some((name, code)) = &status.pair_code {
            body = body.child(div().pt(px(16.)).child(self.pair_code(name, code)));
        }
        if let Some(notice) = &status.notice {
            body = body.child(div().pt(px(12.)).child(self.notice(notice, cx)));
        }
        if let Some(error) = self.error.clone() {
            body = body.child(div().pt(px(12.)).child(warning("kvm-error", error)));
        }

        if !status.watched_by.is_empty() || status.controlled_by.is_some() {
            body = body.child(div().pt(px(12.)).child(self.screen_watching(cx)));
        }
        for ask in &status.screen_asks {
            body = body.child(div().pt(px(12.)).child(self.screen_ask(ask, cx)));
        }
        // El traspaso de datos va arriba (lo que llega, sobre todo), salvo que
        // ya se vea en el acordeón abierto del equipo al que se mandan.
        if let Some(view) = status.migration.as_ref().filter(|view| {
            let inside = view.role == crate::migrate::Role::Sending
                && self.open_peer.as_deref() == Some(view.peer.as_str())
                && status.peers.iter().any(|peer| peer.id == view.peer);
            !inside
        }) {
            body = body.child(div().pt(px(12.)).child(card().child(migrate_ui::pane_block(view, cx))));
        }

        // El resto, atenuado en pausa pero legible: a 0,8 el texto secundario
        // sigue sobre 4,5:1 en claro (y en oscuro también), sin bajarlo a gris.
        let mut rest = div().flex().flex_col().opacity(if paused { 0.8 } else { 1. });
        rest = rest.child(div().pt(px(16.)).child(self.this_card(&status, cx)));

        // Sin ningún computador vinculado, el lienzo del celular se ve acá
        // (con equipos, el celular sale en el lienzo del detalle de cada uno).
        if status.peers.is_empty() {
            if let Some(phones) = self.phones_editor(window, cx) {
                rest = rest.child(div().pt(px(16.)).child(phones));
            }
        }

        if !status.peers.is_empty() {
            rest = rest.child(heading(t("pill.kvm.pairedList")));
            let mut list = div().flex().flex_col().gap(px(12.));
            for (index, peer) in status.peers.iter().enumerate() {
                list = list.child(self.peer(index, peer, window, cx));
            }
            rest = rest.child(list);
        }

        rest = self.received_section(rest, &status, cx);

        // «Vincular otro equipo», con el flujo de siempre (buscar, código, id).
        let show_add = self.show_add;
        rest = rest.child(div().pt(px(16.)).child(
            gpui_m3::Button::new("kvm-add-toggle", t("pill.devices.settings.addAnother"))
                .tonal()
                .full_width(true)
                .trailing(svg().path(if show_add { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" }).size(px(14.)).text_color(hsla(MUTED)))
                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.show_add = !pane.show_add;
                    cx.notify();
                })),
        ));
        if show_add {
            rest = rest.child(div().pt(px(12.)).child(self.add(&status, cx)));
        }

        let cross_fx = status.cross_fx;
        let rest = rest
            .child(heading(t("pill.kvm.more")))
            .child(card().child(row(
                t("pill.kvm.crossFx"),
                t("pill.kvm.crossFxHint"),
                switch(
                    "kvm-cross-fx",
                    cross_fx,
                    cx.listener(move |pane, _: &ClickEvent, _, cx| {
                        computers::set_cross_fx(!cross_fx);
                        pane.refresh(cx);
                    }),
                ),
            )))
            .child(note(t(if cfg!(target_os = "macos") { "pill.kvm.escapeMac" } else { "pill.kvm.escape" }).to_string()));
        body.child(rest)
    }
}

/// El estado de un equipo para su cabecera: «Conectado · a la derecha ·
/// Directo · 4 ms», «Conectando…» o «Sin conexión · visto hace 2 días».
fn peer_status_text(peer: &PeerRow) -> String {
    if peer.connected {
        let mut parts = vec![t("pill.devices.settings.connected").to_string()];
        match peer.side {
            Some(side) => parts.push(tf("pill.devices.settings.connectedSide", &[("side", &side_phrase(side))])),
            None => parts.push(if peer.mac { "Mac".to_string() } else { "PC".to_string() }),
        }
        match peer.route {
            Some(Route::Direct) => parts.push(t("pill.devices.settings.routeDirect").to_string()),
            Some(Route::Relay) => parts.push(t("pill.devices.settings.routeRelay").to_string()),
            None => {}
        }
        if let Some(ms) = peer.rtt_ms {
            parts.push(format!("{ms} ms"));
        }
        parts.join(" · ")
    } else if peer.connecting {
        t("pill.devices.settings.connecting").to_string()
    } else {
        match peer.last_seen {
            Some(at) => tf("pill.devices.settings.offlineSeen", &[("ago", &computers::ago_text(at))]),
            None => t("pill.kvm.offlineShort").to_string(),
        }
    }
}

/// «a la derecha», «arriba»: el lado como frase para «Conectado · …».
fn side_phrase(side: Side) -> &'static str {
    match side {
        Side::Left => t("pill.devices.settings.sideLeft"),
        Side::Right => t("pill.devices.settings.sideRight"),
        Side::Top => t("pill.devices.settings.sideTop"),
        Side::Bottom => t("pill.devices.settings.sideBottom"),
    }
}

/// Las iniciales del avatar de «Este equipo» (las dos primeras palabras).
fn initials(name: &str) -> String {
    let text: String = name.split_whitespace().filter_map(|word| word.chars().next()).take(2).collect::<String>().to_uppercase();
    if text.is_empty() { "?".to_string() } else { text }
}

/// Un botón de texto en el color de error del esquema, con su capa de estado
/// al pasar el cursor: para acciones destructivas como «Olvidar».
fn danger_text_button(
    id: SharedString,
    label: &'static str,
    error: gpui::Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<ComputersPane>,
) -> gpui::AnyElement {
    let slot_id: gpui::ElementId = id.clone().into();
    div()
        .id(slot_id.clone())
        .flex_none()
        .flex()
        .items_center()
        .px(px(12.))
        .py(px(8.))
        .rounded(gpui_m3::corner::FULL)
        .type_style(type_scale::LABEL_LARGE)
        .text_color(error)
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
        .map(|el| gpui_m3::interaction::keyboard_focus(el, &slot_id, gpui::Corners::all(gpui_m3::corner::FULL), false, window, cx))
        .fx(SharedString::from(format!("{id}-fx")), move |el, h| el.bg(error.opacity(crate::settings::state_layer(&h))))
        .into_any_element()
}

/// Un texto suelto bajo las tarjetas.
fn note(text: String) -> impl IntoElement {
    div().pt(px(8.)).px(px(16.)).text_color(hsla(MUTED)).type_style(type_scale::BODY_MEDIUM).child(text)
}

/// Algo que salió mal (vincular, el servicio): el aviso de M3 en el color de advertencia.
fn warning(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    gpui_m3::Banner::new(id).warning().icon("alert").text(text.into())
}

/// Como `row`, pero el control va debajo del texto (un campo con botones no
/// cabe al lado en una ventana angosta).
fn stacked(title: String, hint: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .px(px(16.))
        .py(px(10.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().type_style(type_scale::BODY_LARGE).child(title))
                .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(hint)),
        )
        .child(control)
}

/// «Mac dice que está a la izquierda de este», según de qué lado de este dice estar.
fn claim_key(side: Side) -> &'static str {
    match side {
        Side::Left => "pill.kvm.claimLeft",
        Side::Right => "pill.kvm.claimRight",
        Side::Top => "pill.kvm.claimTop",
        Side::Bottom => "pill.kvm.claimBottom",
    }
}

/// «el borde derecho», etc.: por dónde se pasa al otro.
pub(crate) fn side_edge(side: Side) -> &'static str {
    match side {
        Side::Left => t("pill.kvm.edgeLeft"),
        Side::Right => t("pill.kvm.edgeRight"),
        Side::Top => t("pill.kvm.edgeTop"),
        Side::Bottom => t("pill.kvm.edgeBottom"),
    }
}

pub(crate) fn side_label(side: Side) -> &'static str {
    match side {
        Side::Left => t("pill.kvm.left"),
        Side::Right => t("pill.kvm.right"),
        Side::Top => t("pill.kvm.top"),
        Side::Bottom => t("pill.kvm.bottom"),
    }
}

/// Este equipo al centro y el otro en uno de los cuatro lados; se toca el lado.
fn side_picker(index: usize, peer: &PeerRow, window: &mut Window, cx: &mut Context<ComputersPane>) -> impl IntoElement {
    // Los colores de las ventanas (no los de Atic Code): siempre M3 Expressive.
    let tokens = crate::theme::styled()
        .unwrap_or_else(|| crate::code::style::tokens(crate::code::style::Style::Expressive, crate::theme::is_light()));
    // El lado elegido lleva el color de acento; este equipo, el suave.
    // Los lados libres llevan la capa de estado de M3 sobre el color de su texto (`state_layer`).
    let (pick_bg, pick_fg, here_bg, here_fg, line, content) =
        (tokens.accent, tokens.on_accent, tokens.accent_soft, tokens.on_accent_soft, tokens.border, hsla(MUTED));
    let radius = tokens.r_ctl.min(14.);
    let slot = |side: Side, window: &mut Window, cx: &mut Context<ComputersPane>| {
        let id = peer.id.clone();
        let chosen = peer.side == Some(side);
        let slot_id: gpui::ElementId = SharedString::from(format!("kvm-side-{index}-{side:?}")).into();
        let el = div()
            .id(slot_id.clone())
            .w(px(SLOT_W))
            .h(px(SLOT_H))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .px(px(6.))
            .rounded(px(radius))
            .type_style(type_scale::LABEL_MEDIUM);
        if chosen {
            return el
                .bg(pick_bg)
                .text_color(pick_fg)
                .type_emphasized(type_scale::LABEL_MEDIUM)
                .child(div().min_w_0().truncate().child(peer.name.clone()))
                .into_any_element();
        }
        el.border_1()
            .border_color(line)
            .text_color(hsla(MUTED))
            .cursor_pointer()
            .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                computers::set_side(&id, side);
                pane.refresh(cx);
            }))
            .child(side_label(side))
            .map(|el| gpui_m3::interaction::keyboard_focus(el, &slot_id, gpui::Corners::all(px(radius)), false, window, cx))
            .fx(SharedString::from(format!("kvm-side-{index}-{side:?}-fx")), move |el, h| {
                el.bg(content.opacity(crate::settings::state_layer(&h)))
            })
            .into_any_element()
    };
    let here = div()
        .w(px(SLOT_W))
        .h(px(SLOT_H))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(radius))
        .bg(here_bg)
        .text_color(here_fg)
        .type_style(type_scale::LABEL_MEDIUM)
        .child(svg().path("icons/monitor.svg").size(px(14.)).flex_none().text_color(here_fg))
        .child(t("pill.kvm.thisOne"));
    let (top, left, right, bottom) =
        (slot(Side::Top, window, cx), slot(Side::Left, window, cx), slot(Side::Right, window, cx), slot(Side::Bottom, window, cx));
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(SLOT_GAP))
        .child(top)
        .child(div().flex().items_center().gap(px(SLOT_GAP)).child(left).child(here).child(right))
        .child(bottom)
}
