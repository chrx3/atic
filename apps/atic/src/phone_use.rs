//! «Usar el celular»: su pantalla, su cámara, su micrófono y el paso del mouse, a un
//! toque. Cada celular conectado lleva cuatro botones; al apretar uno se prende aquí lo
//! que haga falta y se le pide al celular, donde solo hay que aceptar. No hay
//! interruptores que buscar antes en ninguno de los dos lados.
//!
//! La misma vista va en el panel Celular del notch (`agents.rs`) y en Ajustes → Celular
//! (`phone_settings.rs`). Lee el estado cada segundo mientras está a la vista. Con
//! `ATIC_PHONE_DEMO` (en debug) muestra un celular de mentira, para revisarla sin uno.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_core::MutexExt;
use atic_kvm::Side;
use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, ElementId, SharedString, Window};
use gpui_m3::theme::type_scale::{TypeScaleExt, LABEL_MEDIUM, LABEL_SMALL};
use gpui_m3::{corner, Scheme};

use crate::hover::HoverExt;
use crate::i18n::{t, tf};
use crate::phone::{self, Status};
use crate::phone_cursor::{self, Crossing};

/// El renglón que dice qué pasa (y qué hacer), sobre los botones.
const LINE_H: f32 = 28.0;
const TILE_H: f32 = 58.0;
const GAP: f32 = 6.0;
pub(crate) const BLOCK_H: f32 = LINE_H + TILE_H + GAP;
/// Los celulares que caben en el notch; los demás están en Ajustes.
const NOTCH_PHONES: usize = 2;
/// Lo que se espera a que dejen entrar el mouse: la primera vez hay que pasar por los
/// ajustes de Accesibilidad del celular.
const MOUSE_WAIT: Duration = Duration::from_secs(3 * 60);
/// Lo que demora el celular en contar qué ofrece después de prender algo aquí, y en
/// soltar la cámara antes de pedirla de nuevo.
const SETTLE: Duration = Duration::from_millis(1200);

/// A qué celulares se les pidió que dejen entrar el mouse, y cuándo.
static MOUSE_ASKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
/// Lo último que se le pidió a cada uno (cámara, micrófono): qué botón está esperando.
static MEDIA_ASKED: LazyLock<Mutex<HashMap<String, (bool, bool)>>> = LazyLock::new(Mutex::default);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Screen,
    Camera,
    Mic,
    Mouse,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Screen, Kind::Camera, Kind::Mic, Kind::Mouse];

    fn key(self) -> &'static str {
        match self {
            Kind::Screen => "screen",
            Kind::Camera => "camera",
            Kind::Mic => "mic",
            Kind::Mouse => "mouse",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Kind::Screen => "icons/smartphone.svg",
            Kind::Camera => "icons/video.svg",
            Kind::Mic => "icons/mic.svg",
            Kind::Mouse => "icons/mouse.svg",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Screen => t("pill.phoneUse.screen"),
            Kind::Camera => t("pill.phoneUse.camera"),
            Kind::Mic => t("pill.phoneUse.mic"),
            Kind::Mouse => t("pill.phoneUse.mouse"),
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Kind::Screen => t("pill.phoneUse.screenTip"),
            Kind::Camera => t("pill.phoneUse.cameraTip"),
            Kind::Mic => t("pill.phoneUse.micTip"),
            Kind::Mouse => t("pill.phoneUse.mouseTip"),
        }
    }
}

/// En qué está cada botón.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Idle,
    /// Se pidió: falta aceptar en el celular (o que termine de prenderse).
    Asking,
    On,
    /// El celular no lo ofrece: allá está apagado, o su app es de antes.
    Missing,
}

/// Un celular conectado y en qué está cada cosa que se le puede pedir.
#[derive(Clone, Debug, PartialEq)]
struct PhoneUse {
    id: String,
    name: String,
    screen: Step,
    camera: Step,
    mic: Step,
    mouse: Step,
    crossing: Crossing,
    /// Computadores en pausa: el mouse no cruza hasta reanudar.
    paused: bool,
}

/// Lo que dice el renglón. En orden: lo que hay que hacer va antes de lo que ya anda.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    AskCamera,
    AskMic,
    AskMouse,
    MousePaused,
    MouseBlocked,
    MouseStarting,
    MouseReady(Side),
    Live { camera: bool, mic: bool },
    Hint,
}

impl PhoneUse {
    fn step(&self, kind: Kind) -> Step {
        match kind {
            Kind::Screen => self.screen,
            Kind::Camera => self.camera,
            Kind::Mic => self.mic,
            Kind::Mouse => self.mouse,
        }
    }

    fn line(&self) -> Line {
        if self.camera == Step::Asking {
            return Line::AskCamera;
        }
        if self.mic == Step::Asking {
            return Line::AskMic;
        }
        match self.crossing {
            Crossing::Off if self.mouse == Step::Asking => return Line::AskMouse,
            Crossing::Off => {}
            _ if self.paused => return Line::MousePaused,
            Crossing::Blocked => return Line::MouseBlocked,
            Crossing::Starting => return Line::MouseStarting,
            Crossing::Ready(side) => return Line::MouseReady(side),
        }
        let (camera, mic) = (self.camera == Step::On, self.mic == Step::On);
        if camera || mic {
            return Line::Live { camera, mic };
        }
        Line::Hint
    }
}

/// Lo que ya está pasando con un celular, aparte de lo que ofrece.
#[derive(Clone, Copy, Debug, Default)]
struct Now {
    /// Llega su cámara, llega su micrófono.
    live: (bool, bool),
    /// Lo último que se le pidió: cámara, micrófono.
    asked: (bool, bool),
    mouse_asked: bool,
    crossing: Crossing,
    paused: bool,
}

/// El estado de cada botón de un celular conectado (puro: lo revisan las pruebas).
fn phone_use(status: &Status, id: &str, name: &str, now: Now) -> PhoneUse {
    let has = |list: &[String]| list.iter().any(|x| x == id);
    let waiting = has(&status.camera_waiting);
    let media = |live: bool, asked: bool, offered: bool| match (live, waiting && asked, offered) {
        (true, ..) => Step::On,
        (_, true, _) => Step::Asking,
        (_, _, true) => Step::Idle,
        _ => Step::Missing,
    };
    let mouse = match now.crossing {
        Crossing::Ready(_) if !now.paused => Step::On,
        Crossing::Off if now.mouse_asked => Step::Asking,
        Crossing::Off if has(&status.can_cursor) || has(&status.can_ask_cursor) => Step::Idle,
        Crossing::Off => Step::Missing,
        _ => Step::Asking,
    };
    PhoneUse {
        id: id.to_string(),
        name: name.to_string(),
        screen: if has(&status.can_screen) { Step::Idle } else { Step::Missing },
        camera: media(now.live.0, now.asked.0, has(&status.can_camera)),
        mic: media(now.live.1, now.asked.1, has(&status.can_mic)),
        mouse,
        crossing: now.crossing,
        paused: now.paused,
    }
}

/// Los celulares conectados ahora. Lee el disco: fuera del hilo de la ventana.
fn read() -> Vec<PhoneUse> {
    if let Some(demo) = demo() {
        return demo;
    }
    phone::note_same_phone();
    let status = phone::status();
    // Con dos apps de Atic en el mismo celular, sale una vez.
    let connected: Vec<_> = status.devices.iter().filter(|(id, _, on)| *on && !status.repeated.contains(id)).collect();
    if connected.is_empty() {
        return Vec::new();
    }
    let paused = crate::computers::is_paused();
    connected
        .into_iter()
        .map(|(id, name, _)| {
            let crossing = phone_cursor::crossing(id);
            let mouse_asked = {
                let mut asked = MOUSE_ASKED.lock_or_recover();
                // Ya entró, o nadie contestó: deja de esperarse.
                if crossing != Crossing::Off || asked.get(id).is_some_and(|at| at.elapsed() >= MOUSE_WAIT) {
                    asked.remove(id);
                }
                asked.contains_key(id)
            };
            let now = Now {
                live: crate::phone_camera::live_kinds(id),
                asked: MEDIA_ASKED.lock_or_recover().get(id).copied().unwrap_or_default(),
                mouse_asked,
                crossing,
                paused,
            };
            phone_use(&status, id, name, now)
        })
        .collect()
}

/// `ATIC_PHONE_DEMO=libre,pide,usa,mouse,permiso,bloqueado` (uno o varios): celulares de mentira.
#[cfg(debug_assertions)]
fn demo() -> Option<Vec<PhoneUse>> {
    let all = std::env::var("ATIC_PHONE_DEMO").ok()?;
    let one = |what: &str| {
        let id = format!("demo-{what}");
        let ids = vec![id.clone()];
        let mut status = Status { can_screen: ids.clone(), can_ask_cursor: ids.clone(), ..Status::default() };
        if what != "bloqueado" {
            status.can_camera = ids.clone();
            status.can_mic = ids.clone();
        }
        let mut now = Now::default();
        match what {
            "pide" => {
                status.camera_waiting = ids;
                now.asked = (true, false);
            }
            "usa" => now.live = (true, true),
            "mouse" => now.crossing = Crossing::Ready(Side::Right),
            "permiso" => now.crossing = Crossing::Blocked,
            _ => {}
        }
        phone_use(&status, &id, &format!("Galaxy S24 ({what})"), now)
    };
    Some(all.split(',').map(one).collect())
}

#[cfg(not(debug_assertions))]
fn demo() -> Option<Vec<PhoneUse>> {
    None
}

/// Se está revisando con el celular de mentira: el panel cuenta uno vinculado.
pub(crate) fn demo_on() -> bool {
    cfg!(debug_assertions) && std::env::var_os("ATIC_PHONE_DEMO").is_some()
}

/// Dónde va la vista: cambia de qué esquema salen los colores y cuánto aire lleva.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Notch,
    Settings,
}

pub struct PhoneUseView {
    phones: Vec<PhoneUse>,
    place: Place,
    /// A la vista: solo entonces se lee el estado.
    visible: bool,
    /// Lo que no se pudo pedir, y a quién. Se borra con el próximo toque.
    error: Option<(String, SharedString)>,
}

impl PhoneUseView {
    pub fn new(place: Place, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let Ok(visible) = this.update(cx, |view: &mut PhoneUseView, _| view.visible) else {
                break;
            };
            if !visible {
                continue;
            }
            let phones = cx.background_spawn(async { read() }).await;
            let alive = this.update(cx, |view: &mut PhoneUseView, cx| view.set(phones, cx));
            if alive.is_err() {
                break;
            }
        })
        .detach();
        let visible = place == Place::Settings;
        Self { phones: if visible { read() } else { Vec::new() }, place, visible, error: None }
    }

    fn set(&mut self, phones: Vec<PhoneUse>, cx: &mut Context<Self>) {
        if self.phones != phones {
            self.phones = phones;
            cx.notify();
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.phones = read();
        cx.notify();
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            if visible {
                self.error = None;
                self.refresh(cx);
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Si hay algún celular conectado: sin ninguno no se dibuja nada.
    pub fn is_empty(&self) -> bool {
        self.phones.is_empty()
    }

    /// Lo que mide en el notch.
    pub fn height(&self) -> f32 {
        self.phones.len().min(NOTCH_PHONES) as f32 * BLOCK_H
    }

    fn fail(&mut self, id: &str, text: impl Into<SharedString>) {
        self.error = Some((id.to_string(), text.into()));
    }

    fn tap(&mut self, id: String, kind: Kind, cx: &mut Context<Self>) {
        let Some(phone) = self.phones.iter().find(|p| p.id == id).cloned() else { return };
        self.error = None;
        match (kind, phone.step(kind)) {
            (Kind::Screen, _) => {
                if !phone::request_screen(&id, None) {
                    self.fail(&id, t("pill.phone.viewScreenFailed"));
                }
                // Si la ventana del celular ya estaba abierta, pasa al frente.
                crate::phone_screen::raise(cx);
            }
            // Parar, o retirar lo que se pidió: allá se cierra el cuadro.
            (Kind::Camera | Kind::Mic, Step::On | Step::Asking) => {
                phone::stop_camera(&id);
                crate::phone_camera::close_camera_windows_for(&id, cx);
            }
            // Con el micrófono también ofrecido van juntos: se acepta de una vez.
            (Kind::Camera, _) => self.ask_media(&phone, true, phone.mic != Step::Missing, cx),
            (Kind::Mic, _) => self.ask_media(&phone, false, true, cx),
            (Kind::Mouse, Step::On | Step::Asking) => {
                MOUSE_ASKED.lock_or_recover().remove(&id);
                if let Err(error) = phone::set_cursor_access(false) {
                    self.fail(&id, error);
                }
            }
            (Kind::Mouse, _) => self.ask_mouse(&id, cx),
        }
        self.refresh(cx);
    }

    fn ask_media(&mut self, phone: &PhoneUse, camera: bool, mic: bool, cx: &mut Context<Self>) {
        let id = phone.id.clone();
        let fresh = match phone::allow_camera(camera, mic) {
            Ok(fresh) => fresh,
            Err(error) => return self.fail(&id, error),
        };
        // El celular no suma una a la otra: con el micrófono andando se para y se piden juntos.
        let restart = phone.camera == Step::On || phone.mic == Step::On;
        if restart {
            phone::stop_camera(&id);
        }
        MEDIA_ASKED.lock_or_recover().insert(id.clone(), (camera, mic));
        if !restart && phone::request_camera(&id, camera, mic) {
            return;
        }
        if !restart && !fresh {
            return self.fail(&id, tf("pill.phoneUse.missing", &[("name", &phone.name)]));
        }
        // Recién prendido aquí, el celular cuenta de nuevo qué ofrece: se prueba otra vez.
        let missing = tf("pill.phoneUse.missing", &[("name", &phone.name)]);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |view, cx| {
                if !phone::request_camera(&id, camera, mic) {
                    view.fail(&id, missing);
                }
                view.refresh(cx);
            });
        })
        .detach();
    }

    /// Prende el paso del mouse aquí y, si el celular todavía no lo deja entrar, se lo pide.
    fn ask_mouse(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Err(error) = phone::set_cursor_access(true) {
            return self.fail(id, error);
        }
        if phone::phone_features(id).iter().any(|f| f == atic_sync::feature::CURSOR_IN) {
            return;
        }
        if phone::request_control(id) {
            MOUSE_ASKED.lock_or_recover().insert(id.to_string(), Instant::now());
        } else {
            let name = phone::device_name(id).unwrap_or_default();
            self.fail(id, tf("pill.phoneUse.missing", &[("name", &name)]));
        }
        cx.notify();
    }

    fn set_side(&mut self, id: &str, side: Side, cx: &mut Context<Self>) {
        self.error = None;
        if !phone_cursor::place(id, side) {
            self.fail(id, t("pill.phoneUse.sideTaken"));
        }
        self.refresh(cx);
    }

    /// El renglón: qué hacer ahora o qué está pasando, y a la derecha lo que lo resuelve.
    fn line(&self, index: usize, phone: &PhoneUse, s: Scheme, cx: &mut Context<Self>) -> impl IntoElement {
        let name: &dyn std::fmt::Display = &phone.name;
        let error = self.error.as_ref().filter(|(id, _)| *id == phone.id).map(|(_, text)| text.clone());
        let line = phone.line();
        let (text, ink): (SharedString, _) = match (error, line) {
            (Some(error), _) => (error, s.error),
            (_, Line::AskCamera) => (tf("pill.phoneUse.askCamera", &[("name", name)]).into(), s.primary),
            (_, Line::AskMic) => (tf("pill.phoneUse.askMic", &[("name", name)]).into(), s.primary),
            (_, Line::AskMouse) => (tf("pill.phoneUse.askMouse", &[("name", name)]).into(), s.primary),
            (_, Line::MousePaused) => (t("pill.phoneUse.mousePaused").into(), s.on_surface),
            (_, Line::MouseBlocked) => (t("pill.phoneUse.mouseBlocked").into(), s.error),
            (_, Line::MouseStarting) => (t("pill.phoneUse.mouseStarting").into(), s.on_surface),
            (_, Line::MouseReady(side)) => {
                let edge: &dyn std::fmt::Display = &crate::computers_settings::side_edge(side);
                (tf("pill.phoneUse.mouseReady", &[("name", name), ("edge", edge)]).into(), s.on_surface)
            }
            (_, Line::Live { camera: true, mic: true }) => (tf("pill.phoneUse.liveBoth", &[("name", name)]).into(), s.on_surface),
            (_, Line::Live { camera: true, .. }) => (tf("pill.phoneUse.liveCamera", &[("name", name)]).into(), s.on_surface),
            (_, Line::Live { .. }) => (tf("pill.phoneUse.liveMic", &[("name", name)]).into(), s.on_surface),
            (_, Line::Hint) => (tf("pill.phoneUse.hint", &[("name", name)]).into(), s.on_surface_variant),
        };
        let action: Option<AnyElement> = match line {
            Line::MouseReady(side) => {
                let mut sides = div().flex().flex_none().gap(px(4.));
                for (to, icon, tip) in [
                    (Side::Left, "icons/chevron-left.svg", t("pill.phoneUse.sideLeft")),
                    (Side::Right, "icons/chevron-right.svg", t("pill.phoneUse.sideRight")),
                ] {
                    let id = phone.id.clone();
                    let name = format!("phone-use-side-{index}-{to:?}");
                    let on = side == to;
                    sides = sides.child(
                        div()
                            .id(ElementId::Name(name.clone().into()))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .tooltip(crate::hover::tip(tip))
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.set_side(&id, to, cx)))
                            .fx_cx(ElementId::Name(format!("{name}-fx").into()), move |el, h, window, cx| {
                                let radius = crate::hover::m3_press_radius(h, if on { 8. } else { 11. }, 6., window, cx);
                                let (base, fg) = if on {
                                    (s.secondary_container, s.on_secondary_container)
                                } else {
                                    (s.on_surface_variant.opacity(0.), s.on_surface_variant)
                                };
                                el.rounded(px(radius))
                                    .bg(crate::hover::m3_layer(base, fg, h))
                                    .child(svg().path(icon).size(px(13.)).text_color(fg))
                            }),
                    );
                }
                Some(sides.into_any_element())
            }
            Line::MouseBlocked if cfg!(target_os = "macos") => Some(
                self.action(index, "permiso", t("pill.kvm.openPermissions"), s, |cx| {
                    crate::computers::dismiss_notice();
                    cx.defer(|cx| crate::settings::open_at(crate::settings::Section::Permissions, cx));
                }, cx),
            ),
            Line::MousePaused => Some(self.action(index, "reanudar", t("pill.devices.panel.resume"), s, |_| crate::computers::set_paused(false), cx)),
            _ => None,
        };
        div()
            .h(px(LINE_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().truncate().type_style(LABEL_MEDIUM).text_color(ink).child(text))
            .children(action)
    }

    /// Un botón chico de texto en el renglón.
    fn action(
        &self,
        index: usize,
        key: &'static str,
        label: &'static str,
        s: Scheme,
        run: impl Fn(&mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("phone-use-{key}-{index}");
        div()
            .id(ElementId::Name(id.clone().into()))
            .h(px(22.))
            .px(px(10.))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(11.))
            .type_style(LABEL_SMALL)
            .cursor_pointer()
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                run(cx);
                view.refresh(cx);
            }))
            .child(label)
            .fx(ElementId::Name(format!("{id}-fx").into()), move |el, h| {
                el.text_color(s.on_secondary_container).bg(crate::hover::m3_layer(s.secondary_container, s.on_secondary_container, h))
            })
            .into_any_element()
    }

    /// Un botón: en reposo, tonal; pedido, en el secundario con «Cancelar»; en uso, lleno
    /// en el acento y redondo, con «Detener».
    fn tile(&self, index: usize, phone: &PhoneUse, kind: Kind, s: Scheme, cx: &mut Context<Self>) -> impl IntoElement {
        let step = phone.step(kind);
        let id = format!("phone-use-{}-{index}", kind.key());
        let device = phone.id.clone();
        let below = match (step, kind) {
            (Step::On, Kind::Mouse) => Some(t("pill.phoneUse.off")),
            (Step::On, _) => Some(t("pill.phone.stop")),
            (Step::Asking, _) => Some(t("settings.phone.cancel")),
            _ => None,
        };
        div()
            .id(ElementId::Name(id.clone().into()))
            .flex_1()
            .min_w_0()
            .h(px(TILE_H))
            .px(px(4.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .tooltip(crate::hover::tip(kind.tip()))
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.tap(device.clone(), kind, cx)))
            .fx_cx(ElementId::Name(format!("{id}-fx").into()), move |el, h, window, cx| {
                let rest = if step == Step::On { TILE_H / 2. } else { f32::from(corner::L) };
                let radius = crate::hover::m3_press_radius(h, rest, 10., window, cx);
                let (base, fg) = match step {
                    Step::On => (s.primary, s.on_primary),
                    Step::Asking => (s.secondary_container, s.on_secondary_container),
                    Step::Idle => (s.surface_container_highest, s.on_surface),
                    Step::Missing => (s.surface_container_high.opacity(0.5), s.on_surface_variant),
                };
                let base = gpui_m3::motion::animate_color("phone-use-bg", gpui_m3::Spring::EFFECTS, base, window, cx);
                el.rounded(px(radius))
                    .bg(crate::hover::m3_layer(base, fg, h))
                    .text_color(fg)
                    .child(svg().path(kind.icon()).size(px(17.)).mb(px(3.)).text_color(fg))
                    .child(div().max_w_full().truncate().type_style(LABEL_MEDIUM).child(kind.label()))
                    .children(below.map(|below| div().max_w_full().truncate().text_size(px(10.)).line_height(px(12.)).opacity(0.85).child(below)))
            })
    }
}

impl Render for PhoneUseView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (s, side, shown) = match self.place {
            Place::Notch => (crate::pill_look::content_scheme().unwrap_or(*gpui_m3::Theme::of(cx)), 16., NOTCH_PHONES),
            Place::Settings => (*gpui_m3::Theme::of(cx), 16., usize::MAX),
        };
        let phones = self.phones.clone();
        div().flex().flex_col().children(phones.iter().take(shown).enumerate().map(|(index, phone)| {
            div()
                .h(px(BLOCK_H))
                .flex_none()
                .flex()
                .flex_col()
                .px(px(side))
                .child(self.line(index, phone, s, cx))
                .child(div().flex().gap(px(GAP)).children(Kind::ALL.map(|kind| self.tile(index, phone, kind, s, cx))))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(offers: bool) -> Status {
        let all = vec!["s24".to_string()];
        let mut status = Status { can_screen: all.clone(), can_ask_cursor: all.clone(), ..Status::default() };
        if offers {
            status.can_camera = all.clone();
            status.can_mic = all;
        }
        status
    }

    fn of(status: &Status, now: Now) -> PhoneUse {
        phone_use(status, "s24", "S24", now)
    }

    #[test]
    fn todo_se_puede_pedir_sin_prender_nada_antes() {
        let phone = of(&status(true), Now::default());
        assert!(Kind::ALL.iter().all(|kind| phone.step(*kind) == Step::Idle));
        assert_eq!(phone.line(), Line::Hint);
    }

    #[test]
    fn lo_que_el_celular_no_ofrece_se_ve_apagado() {
        let phone = of(&status(false), Now::default());
        assert_eq!((phone.camera, phone.mic), (Step::Missing, Step::Missing));
        // El mouse igual se puede pedir: allá lo aceptan en el cuadro.
        assert_eq!(phone.mouse, Step::Idle);
    }

    #[test]
    fn espera_solo_el_boton_que_se_pidio() {
        let mut status = status(true);
        status.camera_waiting = vec!["s24".into()];
        let mic = of(&status, Now { asked: (false, true), ..Now::default() });
        assert_eq!((mic.camera, mic.mic), (Step::Idle, Step::Asking));
        assert_eq!(mic.line(), Line::AskMic);
        let both = of(&status, Now { asked: (true, true), ..Now::default() });
        assert_eq!(both.line(), Line::AskCamera);
    }

    #[test]
    fn en_uso_gana_a_lo_pedido() {
        let mut status = status(true);
        status.camera_waiting = vec!["s24".into()];
        let phone = of(&status, Now { live: (true, false), asked: (true, false), ..Now::default() });
        assert_eq!(phone.camera, Step::On);
        assert_eq!(phone.line(), Line::Live { camera: true, mic: false });
    }

    #[test]
    fn el_mouse_dice_por_donde_se_cruza_o_que_falta() {
        let status = status(true);
        let ready = of(&status, Now { crossing: Crossing::Ready(Side::Left), ..Now::default() });
        assert_eq!((ready.mouse, ready.line()), (Step::On, Line::MouseReady(Side::Left)));
        let blocked = of(&status, Now { crossing: Crossing::Blocked, ..Now::default() });
        assert_eq!((blocked.mouse, blocked.line()), (Step::Asking, Line::MouseBlocked));
        let paused = of(&status, Now { crossing: Crossing::Ready(Side::Left), paused: true, ..Now::default() });
        assert_eq!((paused.mouse, paused.line()), (Step::Asking, Line::MousePaused));
        let asked = of(&status, Now { mouse_asked: true, ..Now::default() });
        assert_eq!((asked.mouse, asked.line()), (Step::Asking, Line::AskMouse));
        // En pausa pero sin haberlo pedido, no se dice nada del mouse.
        let quiet = of(&status, Now { paused: true, ..Now::default() });
        assert_eq!((quiet.mouse, quiet.line()), (Step::Idle, Line::Hint));
    }
}
