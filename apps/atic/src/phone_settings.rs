//! La sección Celular de la ventana de Ajustes: vincular con un QR, aceptar
//! al celular que lo escaneó, los vinculados y el portapapeles compartido.
//! El canal vive en `phone.rs`; aquí se mira su estado cada segundo.

use std::sync::Arc;
use std::time::Duration;

use gpui::{div, img, prelude::*, px, App, ClickEvent, Context, Entity, RenderImage, SharedString, Subscription, Window};

use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::meetings::settings::{button, card, heading, row, switch};
use crate::phone::{self, Status};
use crate::settings::{hsla, AMBER, MUTED, TEXT};
use crate::text_input::{self, TextInput};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

pub struct PhonePane {
    status: Status,
    /// El QR del ticket mientras se está vinculando.
    qr: Option<Arc<RenderImage>>,
    busy: bool,
    error: Option<SharedString>,
    /// Se apretó el interruptor de la terminal y falta confirmarlo.
    confirm_terminal: bool,
    /// Filtra la grilla de apps por nombre o paquete.
    search: Entity<TextInput>,
    _search_changed: Subscription,
}

pub fn phone_pane(cx: &mut App) -> Entity<PhonePane> {
    cx.new(|cx| {
        // El estado cambia solo (un celular se conecta o pide vincularse).
        cx.spawn(async move |pane, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let status = cx.background_spawn(async { phone::status() }).await;
            let alive = pane.update(cx, |pane: &mut PhonePane, cx| {
                if pane.status != status {
                    // Ya se vinculó: el QR sobra.
                    if status.devices.len() > pane.status.devices.len() {
                        crate::release::maybe(pane.qr.take());
                    }
                    pane.status = status;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        let search = cx.new(|cx| TextInput::new(t("pill.phone.appsSearch"), hsla(TEXT), hsla(MUTED), hsla(TEXT), cx));
        let _search_changed = cx.subscribe(&search, |_, _, _: &text_input::Changed, cx| cx.notify());
        PhonePane { status: phone::status(), qr: None, busy: false, error: None, confirm_terminal: false, search, _search_changed }
    })
}

/// Ancho y alto de cada baldosa de la grilla de apps: el ícono y dos líneas de nombre.
const APP_TILE_W: f32 = 92.;
const APP_TILE_H: f32 = 96.;
const APP_ICON: f32 = 32.;

/// «2 consolas abiertas desde el celular».
pub(crate) fn open_terminals(count: usize) -> String {
    if count == 1 {
        t("pill.phone.terminalOpenOne").to_string()
    } else {
        tf("pill.phone.terminalsOpen", &[("count", &count)])
    }
}

/// ¿La app calza con lo buscado? Por nombre o paquete, sin mayúsculas.
fn app_matches(query: &str, package: &str, name: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || name.to_lowercase().contains(&query) || package.to_lowercase().contains(&query)
}

/// Una app del celular en la grilla: su ícono y su nombre. Encendida (sus avisos se ven
/// aquí) va sobre el contenedor secundario con una marca; apagada, en gris y tenue.
fn app_tile(
    index: usize,
    package: String,
    name: String,
    shown: bool,
    icon: Option<std::path::PathBuf>,
    cx: &mut Context<PhonePane>,
) -> gpui::AnyElement {
    let scheme = gpui_m3::Theme::of(cx).clone();
    let tip: SharedString = tf(if shown { "pill.phone.appTipShown" } else { "pill.phone.appTipHidden" }, &[("package", &package)]).into();
    let initial: SharedString = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into();
    let toggle = cx.listener(move |pane, _: &ClickEvent, _, cx| {
        if let Err(error) = phone::set_app_muted(&package, shown) {
            pane.error = Some(error.into());
        }
        pane.status = phone::status();
        cx.notify();
    });
    // Encendida: el contenedor secundario lleno. Apagada: solo su contorno, para que
    // la grilla se lea ordenada aunque estén todas apagadas.
    let (fill, ink, edge) = if shown {
        (scheme.secondary_container, scheme.on_secondary_container, scheme.secondary_container)
    } else {
        (scheme.surface_container_low.opacity(0.), scheme.on_surface_variant, scheme.outline_variant)
    };
    // El ícono que mandó el celular; si todavía no llega ninguno, la inicial en un cuadro.
    let glyph = match icon {
        Some(path) => img(path)
            .size(px(APP_ICON))
            .rounded(gpui_m3::corner::S)
            .grayscale(!shown)
            .opacity(if shown { 1. } else { 0.45 })
            .into_any_element(),
        None => div()
            .size(px(APP_ICON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(gpui_m3::corner::S)
            .bg(if shown { scheme.primary } else { scheme.surface_container_highest })
            .text_color(if shown { scheme.on_primary } else { scheme.on_surface_variant })
            .type_style(type_scale::TITLE_MEDIUM)
            .child(initial)
            .into_any_element(),
    };
    div()
        .id(("phone-app", index))
        .relative()
        .w(px(APP_TILE_W))
        .h(px(APP_TILE_H))
        .px(px(6.))
        .pt(px(14.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .border_1()
        .border_color(edge)
        .cursor_pointer()
        .tooltip(crate::hover::tip_text(tip))
        .on_click(toggle)
        .child(glyph)
        // El nombre en hasta dos líneas: cortado al centro se perdía el principio.
        .child(div().w_full().text_center().line_clamp(2).type_style(type_scale::LABEL_SMALL).text_color(ink).child(name))
        // La marca de encendida: el color solo no basta para saber el estado.
        .when(shown, |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(5.))
                    .right(px(5.))
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(scheme.primary)
                    .child(gpui::svg().path("icons/check.svg").size(px(11.)).text_color(scheme.on_primary)),
            )
        })
        // La capa de estado de M3 y el radio que se cuadra al apretar.
        .fx_cx(("phone-app-fx", index), move |el, h, window, cx| {
            let radius = crate::hover::m3_press_radius(h, 12., 6., window, cx);
            el.rounded(px(radius)).bg(crate::hover::m3_layer(fill, ink, h))
        })
        .into_any_element()
}

impl PhonePane {
    fn show_qr(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |pane, cx| {
            let result = cx.background_spawn(async { phone::pair_start() }).await;
            let _ = pane.update(cx, |pane, cx| {
                pane.busy = false;
                match result.map(|ticket| phone::qr_image(&ticket)) {
                    Ok(Some(qr)) => crate::release::maybe(pane.qr.replace(qr)),
                    Ok(None) => pane.error = Some("QR".into()),
                    Err(error) => pane.error = Some(error.into()),
                }
                pane.status = phone::status();
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_qr(&mut self, cx: &mut Context<Self>) {
        phone::pair_cancel();
        crate::release::maybe(self.qr.take());
        cx.notify();
    }

    fn answer(&mut self, device_id: String, accept: bool, cx: &mut Context<Self>) {
        if let Err(error) = phone::pair_answer(&device_id, accept) {
            self.error = Some(error.into());
        }
        self.status = phone::status();
        cx.notify();
    }
}

impl Render for PhonePane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        let mut body = div().flex().flex_col();

        if let Some((device_id, name)) = status.pending.clone() {
            let reject_id = device_id.clone();
            body = body.child(
                card().child(row(
                    // El nombre va en la pregunta; la ayuda, abajo.
                    tf("settings.phone.approve", &[("name", &name)]),
                    t("settings.phone.approveHint"),
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(button(
                            "phone-reject".into(),
                            t("settings.phone.reject"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| pane.answer(reject_id.clone(), false, cx)),
                        ))
                        .child(button(
                            "phone-accept".into(),
                            t("settings.phone.accept"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| pane.answer(device_id.clone(), true, cx)),
                        )),
                )),
            );
        }

        let pair = match &self.qr {
            Some(qr) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .p(px(16.))
                // El margen blanco del QR va aquí (`qr_image` no lo trae).
                .child(div().p(px(14.)).rounded(gpui_m3::corner::L).bg(gpui::white()).child(img(qr.clone()).size(px(220.))))
                .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("settings.phone.scan")))
                .child(button(
                    "phone-cancel".into(),
                    t("settings.phone.cancel"),
                    cx.listener(|pane, _: &ClickEvent, _, cx| pane.cancel_qr(cx)),
                ))
                .into_any_element(),
            None => row(
                t("settings.phone.pair"),
                t("settings.phone.pairHint"),
                if self.busy {
                    div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child("…").into_any_element()
                } else {
                    button(
                        "phone-pair".into(),
                        t("settings.phone.pairButton"),
                        cx.listener(|pane, _: &ClickEvent, _, cx| pane.show_qr(cx)),
                    )
                    .into_any_element()
                },
            )
            .into_any_element(),
        };
        body = body
            .child(div().px(px(4.)).pb(px(8.)).type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.phone.hint")))
            .child(card().child(pair));

        if !status.devices.is_empty() {
            let mut devices = card();
            for (index, (id, name, connected)) in status.devices.iter().cloned().enumerate() {
                let unpair_id = id.clone();
                let mut actions = div().flex().gap(px(6.));
                // Cámara y micrófono del celular: se piden aquí y se aceptan
                // allá, cada vez. Si ya está llegando algo, «Detener» lo corta
                // aunque no haya ventana (micrófono solo).
                if status.camera_live.contains(&id) {
                    let stop_id = id.clone();
                    actions = actions.child(button(
                        SharedString::from(format!("phone-camera-stop-{index}")),
                        t("pill.phone.stop"),
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            phone::stop_camera(&stop_id);
                            crate::phone_camera::close_camera_windows_for(&stop_id, cx);
                            pane.status = phone::status();
                            cx.notify();
                        }),
                    ));
                } else {
                    if status.can_camera.contains(&id) {
                        let cam_id = id.clone();
                        // Con el micrófono también permitido van juntos: en el celular se
                        // ve qué se pide, y se acepta de una vez.
                        let with_mic = status.can_mic.contains(&id);
                        actions = actions.child(button(
                            SharedString::from(format!("phone-camera-{index}")),
                            t("pill.phone.cameraButton"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                pane.error = (!phone::request_camera(&cam_id, true, with_mic)).then(|| t("pill.phone.cameraFailed").into());
                                pane.status = phone::status();
                                cx.notify();
                            }),
                        ));
                    }
                    if status.can_mic.contains(&id) {
                        let mic_id = id.clone();
                        actions = actions.child(button(
                            SharedString::from(format!("phone-mic-{index}")),
                            t("pill.phone.micButton"),
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                pane.error = (!phone::request_camera(&mic_id, false, true)).then(|| t("pill.phone.cameraFailed").into());
                                pane.status = phone::status();
                                cx.notify();
                            }),
                        ));
                    }
                }
                if status.camera_waiting.contains(&id) {
                    actions = actions.child(
                        div()
                            .flex_none()
                            .type_style(type_scale::BODY_MEDIUM)
                            .text_color(hsla(MUTED))
                            .child(t("pill.phone.cameraWaiting"))
                            .into_any_element(),
                    );
                }
                // Pedirle la pantalla al celular: allá hay que aceptar.
                if status.can_screen.contains(&id) {
                    actions = actions.child(button(
                        SharedString::from(format!("phone-screen-{index}")),
                        t("pill.phone.viewScreen"),
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            pane.error = (!phone::request_screen(&id, None)).then(|| t("pill.phone.viewScreenFailed").into());
                            // Si la ventana del celular ya estaba abierta, pasa al frente.
                            crate::phone_screen::raise(cx);
                            cx.notify();
                        }),
                    ));
                }
                devices = devices.child(row(
                    name,
                    if connected { t("settings.phone.connected") } else { t("settings.phone.offline") },
                    actions.child(button(
                        SharedString::from(format!("phone-unpair-{index}")),
                        t("settings.phone.unpair"),
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            if let Err(error) = phone::unpair(&unpair_id) {
                                pane.error = Some(error.into());
                            }
                            pane.status = phone::status();
                            cx.notify();
                        }),
                    )),
                ));
            }
            let clipboard = status.clipboard;
            let (prompt, control) = (status.prompt, status.control);
            let (files, bypass) = (status.files, status.bypass);
            let (camera, mic) = (status.camera, status.mic);
            let cursor_in = status.cursor_in;
            let actions = status.actions;
            let terminal = status.terminal;
            // Prenderla pide leer qué se está dando y confirmarlo; apagarla, no.
            let confirm = (self.confirm_terminal && !terminal).then(|| {
                div()
                    .px(px(16.))
                    .pb(px(12.))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.))
                    .child(div().type_style(type_scale::BODY_MEDIUM).text_color(hsla(TEXT)).child(t("pill.phone.terminalWarning")))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(button(
                                "phone-terminal-cancel".into(),
                                t("settings.phone.cancel"),
                                cx.listener(|pane, _: &ClickEvent, _, cx| {
                                    pane.confirm_terminal = false;
                                    cx.notify();
                                }),
                            ))
                            .child(button(
                                "phone-terminal-allow".into(),
                                t("pill.phone.terminalAllow"),
                                cx.listener(|pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_terminal_access(true) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.confirm_terminal = false;
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            )),
                    )
            });
            // Las que abrieron los celulares, para verlas y cortarlas desde aquí.
            let open = (status.terminals > 0).then(|| {
                row(
                    open_terminals(status.terminals),
                    t("pill.phone.terminalsHint"),
                    button(
                        "phone-terminals-close".into(),
                        t("pill.phone.terminalsCloseAll"),
                        cx.listener(|pane, _: &ClickEvent, _, cx| {
                            phone::close_terminals();
                            pane.status = phone::status();
                            cx.notify();
                        }),
                    ),
                )
            });
            body = body
                .child(heading(t("settings.phone.devices")))
                .child(devices)
                .child(heading(t("settings.phone.share")))
                .child(card().child(row(
                    t("settings.phone.clipboard"),
                    t("settings.phone.clipboardHint"),
                    switch(
                        "phone-clipboard",
                        clipboard,
                        cx.listener(move |pane, _: &ClickEvent, _, cx| {
                            if let Err(error) = phone::set_clipboard(!clipboard) {
                                pane.error = Some(error.into());
                            }
                            pane.status = phone::status();
                            cx.notify();
                        }),
                    ),
                )))
                // Los dos teclean en este PC: apagados hasta que se prendan aquí.
                .child(heading(t("pill.phone.allow")))
                .child(
                    card()
                        .child(row(
                            t("pill.phone.prompt"),
                            t("pill.phone.promptHint"),
                            switch(
                                "phone-prompt",
                                prompt,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_allowed(!prompt, control) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        .child(row(
                            t("pill.phone.control"),
                            t("pill.phone.controlHint"),
                            switch(
                                "phone-control",
                                control,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_allowed(prompt, !control) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        // Archivos de los proyectos y «Omitir permisos»: apagados de fábrica.
                        .child(row(
                            t("pill.phone.files"),
                            t("pill.phone.filesHint"),
                            switch(
                                "phone-files",
                                files,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_project_access(!files, bypass) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        .child(row(
                            t("pill.phone.bypass"),
                            t("pill.phone.bypassHint"),
                            switch(
                                "phone-bypass",
                                bypass,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_project_access(files, !bypass) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        // La terminal: apagada de fábrica y aparte de escribirle a los
                        // agentes.
                        .child(row(
                            t("pill.phone.terminal"),
                            t("pill.phone.terminalHint"),
                            switch(
                                "phone-terminal",
                                terminal,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if terminal {
                                        if let Err(error) = phone::set_terminal_access(false) {
                                            pane.error = Some(error.into());
                                        }
                                        pane.status = phone::status();
                                    } else {
                                        pane.confirm_terminal = !pane.confirm_terminal;
                                    }
                                    cx.notify();
                                }),
                            ),
                        ))
                        .children(confirm)
                        .children(open)
                        // La cámara y el micrófono del celular: apagados de
                        // fábrica. El celular pide permiso cada vez (no basta
                        // este interruptor). Apagarlos corta lo que llegue.
                        .child(row(
                            t("pill.phone.camera"),
                            t("pill.phone.cameraHint"),
                            switch(
                                "phone-camera",
                                camera,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_camera_access(!camera, mic) {
                                        pane.error = Some(error.into());
                                    }
                                    if camera {
                                        crate::phone_camera::close_camera_windows(cx);
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        .child(row(
                            t("pill.phone.mic"),
                            t("pill.phone.micHint"),
                            switch(
                                "phone-mic",
                                mic,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_camera_access(camera, !mic) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        // Pasar el mouse y el teclado del PC al celular: el
                        // celular es un rectángulo más en «Dónde está cada
                        // equipo» (Computadores). Apagado de fábrica.
                        .child(row(
                            t("pill.phone.cursorIn"),
                            t("pill.phone.cursorInHint"),
                            switch(
                                "phone-cursor-in",
                                cursor_in,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_cursor_access(!cursor_in) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        ))
                        // Listar y correr acciones del registro desde el celular:
                        // prendido por defecto (D3); las sensibles se confirman allá.
                        .child(row(
                            t("pill.phone.actions"),
                            t("pill.phone.actionsHint"),
                            switch(
                                "phone-actions",
                                actions,
                                cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    if let Err(error) = phone::set_actions_access(!actions) {
                                        pane.error = Some(error.into());
                                    }
                                    pane.status = phone::status();
                                    cx.notify();
                                }),
                            ),
                        )),
                );
            // Qué apps del celular muestran sus avisos aquí (las que ya mandaron alguno): una
            // grilla de íconos que se prenden y apagan con un clic.
            if !status.apps.is_empty() {
                let query = self.search.read(cx).text().to_string();
                let found: Vec<_> = status.apps.iter().enumerate().filter(|(_, (package, name, _, _))| app_matches(&query, package, name)).collect();
                let all_shown = found.iter().all(|(_, (_, _, shown, _))| *shown);
                let packages: Vec<String> = found.iter().map(|(_, (package, _, _, _))| package.clone()).collect();
                let shown_count = status.apps.iter().filter(|(_, _, shown, _)| *shown).count();
                let scheme = gpui_m3::Theme::of(cx).clone();
                // Arriba: buscar, cuántas se muestran y prender o apagar todas las que se ven.
                let toolbar = div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(40.))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded_full()
                            .bg(crate::theme::expressive().map_or(scheme.surface_container_highest, |t| crate::settings::on_tile_bg(&t)))
                            .text_color(scheme.on_surface)
                            .type_style(type_scale::BODY_MEDIUM)
                            .child(gpui::svg().path("icons/search.svg").size(px(16.)).flex_none().text_color(scheme.on_surface_variant))
                            .child(div().flex_1().min_w_0().child(self.search.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .type_style(type_scale::LABEL_MEDIUM)
                            .text_color(scheme.on_surface_variant)
                            .child(tf("pill.phone.appsCount", &[("shown", &shown_count), ("total", &status.apps.len())])),
                    )
                    .when(!packages.is_empty(), |el| {
                        el.child(button(
                            "phone-apps-all".into(),
                            if all_shown { t("pill.phone.appsHideAll") } else { t("pill.phone.appsShowAll") },
                            cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                for package in &packages {
                                    if let Err(error) = phone::set_app_muted(package, all_shown) {
                                        pane.error = Some(error.into());
                                    }
                                }
                                pane.status = phone::status();
                                cx.notify();
                            }),
                        ))
                    });
                let grid = if found.is_empty() {
                    div()
                        .py(px(24.))
                        .flex()
                        .justify_center()
                        .type_style(type_scale::BODY_MEDIUM)
                        .text_color(scheme.on_surface_variant)
                        .child(tf("pill.phone.appsNone", &[("query", &query.trim())]))
                } else {
                    let tiles: Vec<_> = found
                        .into_iter()
                        .map(|(index, (package, name, shown, icon))| app_tile(index, package.clone(), name.clone(), *shown, icon.clone(), cx))
                        .collect();
                    div().flex().flex_wrap().gap(px(8.)).children(tiles)
                };
                body = body
                    .child(heading(t("pill.phone.apps")))
                    .child(div().px(px(16.)).pb(px(8.)).type_style(type_scale::BODY_MEDIUM).text_color(hsla(MUTED)).child(t("pill.phone.appsHint")))
                    .child(crate::settings::card().child(div().flex().flex_col().gap(px(16.)).child(toolbar).child(grid)));
            }
        }

        body.children(
            self.error
                .clone()
                // Un error va en el color de error del esquema, no en el de aviso.
                .map(|error| {
                    let color = crate::theme::expressive().map_or_else(|| hsla(AMBER), |t| t.bad);
                    div().pt(px(8.)).px(px(4.)).type_style(type_scale::BODY_MEDIUM).text_color(color).child(error)
                }),
        )
    }
}

#[cfg(test)]
mod app_search_tests {
    use super::app_matches;

    #[test]
    fn busca_por_nombre_o_paquete_sin_mayusculas() {
        assert!(app_matches("", "com.whatsapp", "WhatsApp"));
        assert!(app_matches("  whats ", "com.whatsapp", "WhatsApp"));
        assert!(app_matches("SCOTIA", "cl.scotiabank.go", "App Scotia"));
        assert!(app_matches("veritran", "net.veritran.becl.prod", "BancoEstado"));
        assert!(!app_matches("discord", "com.whatsapp", "WhatsApp"));
    }
}
