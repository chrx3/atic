//! La pantalla del celular en el PC: cuando la app de Android comparte su pantalla
//! (`atic_sync::video`), se abre una ventana que la muestra. La misma ventana
//! (`PhoneScreen`, según su `Origin`) muestra la pantalla de otro computador
//! vinculado (`open_computer`): solo mirar por defecto, y con el botón
//! «Controlar» también manda su puntero y su teclado hacia allá.
//!
//! El canal (`phone.rs`) deja cada video que llega en `INCOMING`; la pill lo abre en
//! su próximo cuadro (`take_incoming`, con la ventana a mano). Cada ventana decodifica
//! en su propio hilo (OpenH264, `atic_capture::h264`) y pinta solo el último cuadro:
//! si la decodificación se atrasa, salta. Cerrar la ventana le pide al celular que pare.
//!
//! `ATIC_SCREEN_TEST=<archivo.h264>` abre la ventana con un video de archivo, como si
//! llegara del celular (la pill de desarrollo no abre el canal: así se prueba la vista).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use atic_sync::{InputEvent, MouseButton as PhoneButton, PcKey, MAX_INPUT_TEXT};

use atic_capture::h264::Decoder;
use atic_kvm::{Button as KvmButton, ControlState, ScreenInput};
use atic_sync::video::{flags, ScreenInfo, VideoControl, VideoFrame, VideoHello, VideoLink};
use futures::StreamExt;
use gpui::{div, img, prelude::*, px, size, App, Bounds, Context, ObjectFit, RenderImage, SharedString, Window, WindowHandle};

use crate::i18n::{t, tf};
use crate::kit::chrome;

/// Alto de la barra de la ventana.
const TOP_H: f32 = 38.;

/// Los videos que llegaron y todavía no tienen ventana.
static INCOMING: Mutex<Vec<VideoLink>> = Mutex::new(Vec::new());

/// Quien recibe el video en el canal (`Desktop::on_video`): lo deja para la pill.
pub fn accept(link: VideoLink) -> Result<(), String> {
    INCOMING.lock().unwrap_or_else(|e| e.into_inner()).push(link);
    Ok(())
}

/// Lo que llegó desde el último cuadro (la pill abre una ventana por cada uno).
pub fn take_incoming() -> Vec<VideoLink> {
    std::mem::take(&mut *INCOMING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Con `ATIC_SCREEN_TEST`, un video de archivo como si llegara del celular.
pub fn test_link() -> Option<VideoLink> {
    let path = std::env::var_os("ATIC_SCREEN_TEST")?;
    let bytes = std::fs::read(path).ok()?;
    let (tx, frames) = tokio::sync::mpsc::channel(4);
    let (control, _) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        // Las unidades NAL de a una, a 30 cuadros por segundo, en bucle.
        loop {
            let mut pts = 0u64;
            for nal in split_annex_b(&bytes) {
                let kind = nal.get(4).map(|b| b & 0x1f).unwrap_or(0);
                let flag = match kind {
                    7 | 8 => flags::CONFIG,
                    5 => flags::KEY,
                    _ => 0,
                };
                if tx.blocking_send(VideoFrame { flags: flag, pts_us: pts, data: nal.to_vec() }).is_err() {
                    return;
                }
                if kind == 1 || kind == 5 {
                    pts += 33_333;
                    std::thread::sleep(Duration::from_millis(33));
                }
            }
        }
    });
    let hello = atic_sync::video::VideoHello {
        source: atic_sync::video::VideoSource::Screen,
        direction: atic_sync::video::VideoDirection::Send,
        codec: "h264".into(),
        width: 720,
        height: 1600,
        rotation: 0,
        monitor: None,
    };
    Some(VideoLink { device_id: "prueba".into(), hello, frames, control })
}

/// Las unidades NAL de un Annex-B, cada una con su prefijo `00 00 00 01`.
pub(crate) fn split_annex_b(bytes: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
            starts.push(i);
            i += 4;
        } else {
            i += 1;
        }
    }
    starts.iter().enumerate().map(|(n, &s)| &bytes[s..starts.get(n + 1).copied().unwrap_or(bytes.len())]).collect()
}

/// Abre la ventana de un video que llegó.
pub fn open_window(link: VideoLink, cx: &mut App) -> anyhow::Result<WindowHandle<PhoneScreen>> {
    let shape = window_size(link.hello.width, link.hello.height);
    let options = gpui::WindowOptions {
        titlebar: Some(chrome::titlebar(t("pill.phoneScreen.title"), TOP_H)),
        window_min_size: Some(size(px(200.), px(300.))),
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(None, shape, cx))),
        focus: true,
        show: true,
        kind: gpui::WindowKind::Normal,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let handle = cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(|cx| {
            let view = PhoneScreen::new(link, Origin::Phone, cx);
            window.focus(&view.focus, cx);
            cx.observe_window_activation(window, |view, window, cx| {
                if !window.is_window_active() {
                    view.flush_text();
                    if std::mem::take(&mut view.pressed) {
                        view.send(InputEvent::Button { button: PhoneButton::Left, down: false });
                    }
                    view.pending_move = false;
                    cx.notify();
                }
            }).detach();
            view
        })
    })?;
    // `focus: true` solo no alcanza si otra app tiene el foco: pasa al frente como Ajustes.
    let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
    Ok(handle)
}

/// Trae al frente la ventana de la pantalla del celular si ya está abierta (también si está
/// minimizada). `false` si no hay ninguna.
pub fn raise(cx: &mut App) -> bool {
    let handles: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneScreen>()).collect();
    for handle in &handles {
        let _ = handle.update(cx, |_, window, _| {
            // En macOS, `activate_window` con la app inactiva traba a GPUI: ahí alcanza con `bring_to_front`.
            if crate::win::FOCUS_ON_OPEN {
                window.activate_window();
            }
            crate::win::bring_to_front(window);
        });
    }
    !handles.is_empty()
}

/// De quién es la pantalla que muestra la ventana: el celular (con toques) o
/// otro computador (mirar, y controlar si él lo permite). En el segundo caso, `monitors` se llena
/// cuando el otro acepta (sus pantallas y cuál comparte) y `end` cuando
/// termina: aún corriendo es `None`; ya terminado, `Some(motivo)` trae el
/// motivo si lo hubo y `Some(None)` es un término limpio.
enum Origin {
    Phone,
    Computer {
        id: String,
        name: String,
        monitors: Arc<Mutex<Option<(Vec<ScreenInfo>, u32)>>>,
        end: Arc<Mutex<Option<Option<String>>>>,
    },
}

/// Trae al frente la ventana que ya mira la pantalla de `id`, si está abierta.
fn raise_computer(id: &str, control: bool, cx: &mut App) -> bool {
    let handles: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneScreen>()).collect();
    let mut found = false;
    for handle in &handles {
        let _ = handle.update(cx, |view, window, _| {
            if matches!(&view.origin, Origin::Computer { id: other, .. } if other.as_str() == id) {
                found = true;
                if control && !view.control_on {
                    view.ask_computer_control();
                }
                if crate::win::FOCUS_ON_OPEN {
                    window.activate_window();
                }
                crate::win::bring_to_front(window);
            }
        });
    }
    found
}

/// Abre la ventana que mira la pantalla del computador `id`. Con `control` pide controlarla
/// al tiro; si no, solo mira y se puede pedir desde la barra. Si ya hay una ventana para ese equipo, la
/// trae al frente. La parte de red vive en `computers::watch_screen`: aquí
/// solo se arma el canal de cuadros y de control que consume la ventana.
pub fn open_computer(id: String, name: String, control: bool, cx: &mut App) -> anyhow::Result<()> {
    if raise_computer(&id, control, cx) {
        return Ok(());
    }
    let max_width = computer_width(&atic_capture::monitors::enumerate());
    let monitors: Arc<Mutex<Option<(Vec<ScreenInfo>, u32)>>> = Arc::default();
    let end: Arc<Mutex<Option<Option<String>>>> = Arc::default();
    let (frames_tx, frames) = tokio::sync::mpsc::channel(4);
    let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel::<VideoControl>();
    // Un cuadro que no cupo rompe la cadena: se descarta hasta el próximo
    // keyframe, que se pide por el canal de control (una vez por hueco; si
    // el descartado era el keyframe, se pide otro).
    let need_key = Arc::new(AtomicBool::new(false));
    let on_frame: Box<dyn Fn(VideoFrame) + Send + Sync> = {
        let tx = frames_tx.clone();
        let control = control_tx.clone();
        let need_key = need_key.clone();
        Box::new(move |frame: VideoFrame| {
            if need_key.load(Ordering::Relaxed) && !frame.is_key() {
                return;
            }
            match tx.try_send(frame) {
                Ok(()) => need_key.store(false, Ordering::Relaxed),
                Err(tokio::sync::mpsc::error::TrySendError::Full(frame)) => {
                    let was_key = frame.is_key();
                    if !need_key.swap(true, Ordering::Relaxed) || was_key {
                        let _ = control.send(VideoControl::RequestKeyframe);
                    }
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
            }
        })
    };
    let on_ready: Box<dyn FnOnce(Vec<ScreenInfo>, u32) + Send> = {
        let monitors = monitors.clone();
        Box::new(move |list, current| {
            *monitors.lock().unwrap_or_else(|e| e.into_inner()) = Some((list, current));
        })
    };
    // Al terminar se guarda el motivo y se suelta el canal de cuadros: el
    // hilo que decodifica sale solo.
    let on_end: Box<dyn FnOnce(Option<String>) + Send> = {
        let end = end.clone();
        Box::new(move |reason: Option<String>| {
            *end.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
            drop(frames_tx);
        })
    };
    if crate::computers::watch_screen(&id, max_width, None, on_ready, on_frame, on_end, control_rx).is_none() {
        anyhow::bail!("no se pudo pedir la pantalla de «{name}»");
    }
    let hello = VideoHello {
        source: atic_sync::video::VideoSource::Screen,
        direction: atic_sync::video::VideoDirection::Receive,
        codec: "h264".into(),
        width: max_width,
        height: 0,
        rotation: 0,
        monitor: None,
    };
    let link = VideoLink { device_id: id.clone(), hello, frames, control: control_tx };
    let origin = Origin::Computer { id, name: name.clone(), monitors, end };
    // Parte horizontal y grande; con el primer cuadro la ventana toma la
    // forma real (`show` marca el primer reshape para un computador).
    let shape = match cx.primary_display() {
        Some(display) => computer_window_size(max_width, max_width * 10 / 16, display.bounds().size, 1.),
        None => size(px(1600.), px(1000.)),
    };
    let options = gpui::WindowOptions {
        titlebar: Some(chrome::titlebar(&tf("pill.screen.viewTitle", &[("name", &name)]), TOP_H)),
        window_min_size: Some(size(px(200.), px(300.))),
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(None, shape, cx))),
        focus: true,
        show: true,
        kind: gpui::WindowKind::Normal,
        inactive_frame_interval: None,
        ..Default::default()
    };
    let handle = cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(|cx| {
            let mut view = PhoneScreen::new(link, origin, cx);
            if control {
                view.ask_computer_control();
            }
            window.focus(&view.focus, cx);
            // Al perder el foco se suelta todo lo apretado hacia el otro
            // computador, como con el celular.
            cx.observe_window_activation(window, |view, window, cx| {
                view.active = window.is_window_active();
                view.sync_window_control();
                if !view.active {
                    view.release_all_computer();
                    view.pending_pointer = None;
                }
                cx.notify();
            })
            .detach();
            view
        })
    })?;
    let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
    Ok(())
}

/// El ancho que se le pide a otro computador: los píxeles de la pantalla más ancha de aquí
/// (más no se alcanza a ver), entre Full HD y 4K.
fn computer_width(monitors: &[atic_capture::MonitorInfo]) -> u32 {
    // En macOS las medidas van en puntos (Retina: el doble de píxeles); en Windows, en píxeles.
    let scale = |m: &atic_capture::MonitorInfo| if cfg!(target_os = "macos") { m.scale.max(1.) } else { 1. };
    monitors.iter().map(|m| (f64::from(m.bounds.width) * f64::from(scale(m))) as u32).max().unwrap_or(1920).clamp(1920, 3840)
}

/// El tamaño de la ventana para la pantalla de un computador de `w × h` píxeles: la mayor
/// parte de la pantalla de aquí (`room`), con su proporción, para que el texto se lea. Sin
/// agrandarla más allá de sus píxeles (`scale`: los de aquí por punto).
fn computer_window_size(w: u32, h: u32, room: gpui::Size<gpui::Pixels>, scale: f32) -> gpui::Size<gpui::Pixels> {
    let (w, h) = (w.max(1) as f32 / scale.max(1.), h.max(1) as f32 / scale.max(1.));
    let fit = (f32::from(room.width) * 0.88 / w).min((f32::from(room.height) * 0.86 - TOP_H) / h).min(1.).max(0.1);
    size(px(w * fit), px(h * fit + TOP_H))
}

/// El tamaño de la ventana para un cuadro de `w × h`: vertical, del alto de un celular
/// en pantalla; horizontal, de un ancho cómodo. Con su proporción y la barra arriba.
pub(crate) fn window_size(w: u32, h: u32) -> gpui::Size<gpui::Pixels> {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    if h >= w {
        let height = 820f32;
        size(px(((height - TOP_H) * w / h).max(240.)), px(height))
    } else {
        let width = 900f32;
        size(px(width), px(width * h / w + TOP_H))
    }
}

/// Un cuadro decodificado: en macOS, por hardware y listo para `gpui::surface` (NV12 en
/// la GPU, sin convertir ni subir nada); si no, BGRA de OpenH264 para una imagen.
pub(crate) enum Decoded {
    Image(atic_capture::h264::Frame),
    #[cfg(target_os = "macos")]
    Surface(atic_capture::stream::HardwareFrame),
}

/// El último cuadro decodificado, que deja el hilo y toma la ventana.
pub(crate) type Latest = Arc<Mutex<Option<Decoded>>>;

/// Lo que muestra la ventana.
pub(crate) enum Shown {
    Image(Arc<RenderImage>),
    #[cfg(target_os = "macos")]
    Surface(atic_capture::stream::HardwareFrame),
}

pub struct PhoneScreen {
    /// De quién es la pantalla: el celular, o un computador que se mira (y
    /// se puede controlar si él lo permite).
    origin: Origin,
    /// Las pantallas que ofreció el otro computador (solo `Origin::Computer`):
    /// copia de lo que llega por `on_ready`, para el selector de la barra.
    monitors: Vec<ScreenInfo>,
    /// Cuál de ellas se está mirando.
    monitor_now: u32,
    device_id: String,
    focus: gpui::FocusHandle,
    video_rect: Option<Bounds<gpui::Pixels>>,
    pressed: bool,
    pointer: Option<(f32, f32)>,
    pending_move: bool,
    text: String,
    text_at: Instant,
    scroll: (f32, f32),
    scroll_at: Instant,
    allowed: bool,
    /// Con un computador: el botón «Controlar» está prendido y desde acá se
    /// manda entrada (si el estado lo permite).
    control_on: bool,
    /// Se pidió controlar el computador: apenas él lo permita, se prende solo.
    want_control: bool,
    /// La ventana está al frente (con un computador).
    active: bool,
    /// El portapapeles con el computador: si lo comparte este equipo y si lo comparte él.
    clipboard: (bool, bool),
    /// Se le pidió compartirlo y desde cuándo.
    clipboard_asked: Option<Instant>,
    /// No se le puede pedir un permiso (su Atic es de antes): se dice en la barra.
    cannot_ask: bool,
    /// Todo el teclado se está yendo al computador, también los atajos del sistema
    /// (`computers::window_control`). Si no se puede, van las teclas que reciba la ventana.
    keys_sent: bool,
    /// Lo último que se le pidió a `computers::window_control`.
    window_control: (bool, bool),
    /// Lo que el crate avisó para este computador (`screen_control_state`,
    /// por el sondeo): encendido, en pausa o apagado.
    control_state: ControlState,
    /// Los botones del mouse apretados hacia el computador (a soltar al apagar).
    held_buttons: Vec<KvmButton>,
    /// Las teclas HID apretadas hacia el computador, modificadores incluidos.
    held_keys: Vec<u16>,
    /// Los modificadores GPUI vigentes, tal como se mandaron (para notar
    /// cuáles se apretaron o soltaron).
    mods_now: gpui::Modifiers,
    /// La última posición del puntero que espera turno (se mandan ~60/s).
    pending_pointer: Option<(f32, f32)>,
    /// Cuándo se mandó el último `PointerAt` (el tope de ritmo).
    pointer_sent_at: Option<Instant>,
    /// Se pidió el control al celular y desde cuándo: la barra dice que se espera su respuesta.
    control_asked: Option<Instant>,
    /// El pedido no salió (el celular se desconectó o su app es vieja): se dice en la barra.
    control_failed: bool,
    image: Option<Shown>,
    /// Los cuadros reemplazados: se sueltan de la GPU en el próximo cuadro.
    retired: Vec<Arc<RenderImage>>,
    control: tokio::sync::mpsc::UnboundedSender<VideoControl>,
    status: Option<SharedString>,
    /// Las medidas del último cuadro: si cambian (el celular giró), la ventana toma la
    /// forma nueva en el próximo cuadro.
    shape: Option<(u32, u32)>,
    reshape: bool,
    /// El celular dejó de compartir: la ventana se cierra sola (ver `new`).
    ended: bool,
}

impl PhoneScreen {
    fn new(link: VideoLink, origin: Origin, cx: &mut Context<Self>) -> Self {
        let VideoLink { device_id, frames, control, .. } = link;
        let latest: Latest = Arc::default();
        let (wake, mut woken) = futures::channel::mpsc::unbounded::<Result<(), String>>();
        let thread_latest = latest.clone();
        let thread_control = control.clone();
        std::thread::Builder::new()
            .name("atic-pantalla-celular".into())
            .spawn(move || decode_loop(frames, thread_latest, thread_control, wake, None))
            .ok();
        cx.spawn(async move |this, cx| {
            while let Some(event) = woken.next().await {
                let frame = latest.lock().unwrap_or_else(|e| e.into_inner()).take();
                let alive = this.update(cx, |view, cx| {
                    match event {
                        Ok(()) => {
                            if let Some(frame) = frame {
                                view.show(frame);
                            }
                        }
                        Err(reason) => view.status = Some(reason.into()),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
            // Se dejó de recibir: sin video no hay nada que mirar, la ventana se cierra.
            // Si cortó por un error, queda el motivo a la vista. El computador
            // también dice su nombre al terminar limpio; con motivo, la ventana
            // queda abierta mostrándolo.
            let closing = this
                .update(cx, |view, cx| {
                    let computer_end = match &view.origin {
                        Origin::Computer { name, end, .. } => {
                            end.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|reason| (name.clone(), reason.clone()))
                        }
                        Origin::Phone => None,
                    };
                    match computer_end {
                        Some((_, Some(reason))) => {
                            if view.status.is_none() {
                                view.status = Some(reason.into());
                            }
                            view.ended = false;
                        }
                        Some((name, None)) => {
                            view.status = Some(tf("pill.screen.ended", &[("name", &name)]).into());
                            view.ended = true;
                        }
                        None if matches!(view.origin, Origin::Computer { .. }) => {
                            // Terminó sin pasar por `on_end` (no debería): se cierra igual.
                            view.ended = true;
                        }
                        None => {
                            view.ended = view.status.is_none();
                            if view.status.is_none() {
                                view.status = Some(t("pill.phoneScreen.ended").into());
                            }
                        }
                    }
                    cx.notify();
                    view.ended
                })
                .unwrap_or(false);
            if closing {
                let _ = cx.update(|cx| {
                    for handle in cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneScreen>()) {
                        let _ = handle.update(cx, |view, window, _| {
                            if view.ended {
                                window.remove_window();
                            }
                        });
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                if this.update(cx, |view, cx| {
                    // El control del celular lo da `phone`; el de un computador, su propio botón.
                    let allowed = matches!(view.origin, Origin::Phone)
                        && crate::phone::phone_screen_control(&view.device_id)
                        && view.status.is_none();
                    // Lo que el otro computador avisó (sus pantallas, el término
                    // con motivo) se toma aquí, en el hilo de la ventana.
                    if let Origin::Computer { monitors, end, .. } = &view.origin {
                        if let Some((list, current)) = monitors.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            if view.monitors != *list {
                                view.monitors = list.clone();
                                view.monitor_now = *current;
                                cx.notify();
                            }
                        }
                        if let Some(Some(reason)) = end.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            if view.status.as_deref() != Some(reason.as_str()) {
                                view.status = Some(reason.clone().into());
                                cx.notify();
                            }
                        }
                    }
                    // Con un computador: lo que el crate avisa de si se puede
                    // controlar (encendido, en pausa o apagado). Al cambiar se
                    // repinta; al dejar de estar encendido se suelta todo lo
                    // apretado, y al volver se repone lo que sigue apretado.
                    let computer_id = match &view.origin {
                        Origin::Computer { id, .. } => Some(id.clone()),
                        Origin::Phone => None,
                    };
                    if let Some(id) = computer_id {
                        let state = crate::computers::screen_control_state(&id);
                        if state != view.control_state {
                            view.control_state = state;
                            if matches!(state, ControlState::Off | ControlState::Other) {
                                view.control_on = false;
                            } else if std::mem::take(&mut view.want_control) {
                                view.control_on = true;
                            }
                            view.control_asked = None;
                            if state != ControlState::On {
                                view.release_all_computer();
                            } else if view.control_on {
                                for hid in crate::screen_keys::modifier_hids(&view.mods_now) {
                                    if !view.held_keys.contains(&hid) {
                                        view.held_keys.push(hid);
                                        view.send_computer(ScreenInput::Key { hid, down: true });
                                    }
                                }
                            }
                            cx.notify();
                        }
                        let clipboard = crate::computers::clipboard_with(&id);
                        if clipboard != view.clipboard {
                            view.clipboard = clipboard;
                            if clipboard.1 {
                                view.clipboard_asked = None;
                            }
                            cx.notify();
                        }
                        // Ctrl+Alt+Esc devuelve el teclado: deja de controlar.
                        if view.keys_sent && !crate::computers::keys_going_to(&id) {
                            view.keys_sent = false;
                            view.window_control.1 = false;
                            view.control_on = false;
                            view.release_all_computer();
                            cx.notify();
                        }
                        view.sync_window_control();
                        if view.computer_sending() {
                            view.flush_pointer(false);
                        }
                    }
                    if allowed != view.allowed {
                        view.allowed = allowed;
                        view.control_asked = None;
                        view.pressed = false;
                        view.text.clear();
                        view.scroll = (0., 0.);
                        view.pending_move = false;
                        cx.notify();
                    }
                    if view.pending_move && view.pressed {
                        view.pending_move = false;
                        if let Some((x, y)) = view.pointer { view.send(InputEvent::PointerTo { x, y }); }
                    }
                    if !view.text.is_empty() && view.text_at.elapsed() >= Duration::from_millis(30) { view.flush_text(); }
                    if view.scroll != (0., 0.) && view.scroll_at.elapsed() >= Duration::from_millis(50) {
                        let (dx, dy) = std::mem::take(&mut view.scroll);
                        view.send(InputEvent::Scroll { dx, dy });
                    }
                }).is_err() { break; }
            }
        }).detach();
        Self { origin, monitors: Vec::new(), monitor_now: 0, device_id, focus: cx.focus_handle(), video_rect: None, pressed: false, pointer: None,
            pending_move: false, text: String::new(), text_at: Instant::now(), scroll: (0., 0.),
            scroll_at: Instant::now(), allowed: false, control_on: false, want_control: false, active: true, clipboard: (false, false), clipboard_asked: None, cannot_ask: false, keys_sent: false, window_control: (false, false), control_state: ControlState::Off,
            held_buttons: Vec::new(), held_keys: Vec::new(), mods_now: gpui::Modifiers::default(),
            pending_pointer: None, pointer_sent_at: None,
            control_asked: None, control_failed: false, image: None, retired: Vec::new(), control, status: None, shape: None, reshape: false, ended: false }
    }

    fn send(&self, event: InputEvent) {
        // Al computador no se le manda nada: `allowed` nunca se prende allá.
        if self.allowed && matches!(self.origin, Origin::Phone) { crate::phone::phone_input(&self.device_id, event); }
    }

    /// Si desde acá puede salir entrada ahora: el celular cuando lo permite,
    /// o el computador cuando «Controlar» está prendido y el crate dice que
    /// está encendido (en pausa no sale nada).
    fn input_active(&self) -> bool {
        match &self.origin {
            Origin::Phone => self.allowed,
            Origin::Computer { .. } => self.computer_sending(),
        }
    }

    fn computer_sending(&self) -> bool {
        matches!(self.origin, Origin::Computer { .. }) && self.control_on && self.control_state == ControlState::On
    }

    /// Pide controlar el computador (o, si ya lo permite, empieza a controlarlo). Si su Atic no
    /// entiende el pedido, se prende solo cuando él lo permita en sus Ajustes.
    fn ask_computer_control(&mut self) {
        let Origin::Computer { id, .. } = &self.origin else { return };
        if matches!(self.control_state, ControlState::On | ControlState::Paused) {
            self.control_on = true;
            return;
        }
        self.want_control = true;
        self.control_asked = crate::computers::ask_control(id).then(Instant::now);
        self.cannot_ask = self.control_asked.is_none();
    }

    /// Prende o apaga el portapapeles compartido con el computador; si él no lo comparte, se
    /// lo pide.
    fn toggle_computer_clipboard(&mut self) {
        let Origin::Computer { id, .. } = &self.origin else { return };
        if self.clipboard == (true, true) {
            crate::computers::share_clipboard_with(id, false);
        } else if crate::computers::ask_clipboard(id) {
            self.clipboard_asked = (!self.clipboard.1).then(Instant::now);
        } else {
            self.cannot_ask = true;
        }
        self.clipboard = crate::computers::clipboard_with(id);
    }

    /// Pasado el plazo sin respuesta a un pedido, su botón vuelve.
    fn refresh_after_ask(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROL_ASK_FOR).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Con «Controlar» prendido el cursor no cruza por el borde, y con la ventana al frente el
    /// teclado entero va al otro. Solo avisa cuando cambia.
    fn sync_window_control(&mut self) {
        let Origin::Computer { id, .. } = &self.origin else { return };
        let wanted = (self.control_on, self.computer_sending() && self.active);
        if wanted != self.window_control {
            self.window_control = wanted;
            self.keys_sent = crate::computers::window_control(id, wanted.0, wanted.1);
        }
    }

    /// Manda una entrada a la pantalla del computador que se está mirando.
    fn send_computer(&self, input: ScreenInput) {
        if let Origin::Computer { id, .. } = &self.origin {
            crate::computers::screen_input(id, input);
        }
    }

    /// Deja la posición del puntero esperando turno y la manda al tiro si ya
    /// pasó el ritmo (~60 `PointerAt` por segundo, como mucho).
    fn queue_pointer(&mut self, x: f32, y: f32) {
        self.pending_pointer = Some((x, y));
        self.flush_pointer(false);
    }

    fn flush_pointer(&mut self, force: bool) {
        let Some((x, y)) = self.pending_pointer else { return };
        if !force && self.pointer_sent_at.is_some_and(|at| at.elapsed() < Duration::from_millis(16)) { return; }
        self.pending_pointer = None;
        self.pointer_sent_at = Some(Instant::now());
        self.send_computer(ScreenInput::PointerAt { x: f64::from(x), y: f64::from(y) });
    }

    /// Baja un botón del mouse hacia el computador, con el puntero ya puesto.
    fn computer_button_down(&mut self, button: KvmButton, x: f32, y: f32) {
        self.pointer = Some((x, y));
        self.pending_pointer = Some((x, y));
        self.flush_pointer(true);
        if !self.held_buttons.contains(&button) {
            self.held_buttons.push(button);
        }
        self.send_computer(ScreenInput::Button { button, down: true });
    }

    /// Suelta un botón del mouse hacia el computador, si estaba apretado.
    fn computer_button_up(&mut self, button: KvmButton) {
        if let Some(pos) = self.held_buttons.iter().position(|held| *held == button) {
            self.held_buttons.remove(pos);
            self.send_computer(ScreenInput::Button { button, down: false });
        }
    }

    /// Suelta todo lo apretado hacia el computador (botones, teclas y
    /// modificadores): al apagar «Controlar», al perder el foco, al entrar
    /// en pausa o al cerrar la ventana.
    fn release_all_computer(&mut self) {
        for button in std::mem::take(&mut self.held_buttons) {
            self.send_computer(ScreenInput::Button { button, down: false });
        }
        for hid in std::mem::take(&mut self.held_keys) {
            self.send_computer(ScreenInput::Key { hid, down: false });
        }
        self.mods_now = gpui::Modifiers::default();
        self.pending_pointer = None;
    }

    /// La bajada de una tecla hacia el computador, por su HID (la repetida
    /// mientras se mantiene no se repite).
    fn computer_key_down(&mut self, hid: u16) {
        if !self.held_keys.contains(&hid) {
            self.held_keys.push(hid);
            self.send_computer(ScreenInput::Key { hid, down: true });
        }
    }

    fn computer_key_up(&mut self, hid: u16) {
        if let Some(pos) = self.held_keys.iter().position(|held| *held == hid) {
            self.held_keys.remove(pos);
            self.send_computer(ScreenInput::Key { hid, down: false });
        }
    }

    fn position(&self, point: gpui::Point<gpui::Pixels>) -> Option<(f32, f32)> {
        let rect = self.video_rect?;
        if !self.input_active() || !rect.contains(&point) { return None; }
        Some((f32::from(point.x - rect.origin.x) / f32::from(rect.size.width),
            f32::from(point.y - rect.origin.y) / f32::from(rect.size.height)))
    }

    fn release(&mut self, event: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        // El botón izquierdo hacia un computador: puntero en el último punto
        // válido y subida.
        if matches!(self.origin, Origin::Computer { .. }) {
            if self.held_buttons.contains(&KvmButton::Left) {
                if let Some((x, y)) = self.position(event.position).or(self.pointer) {
                    self.pointer = Some((x, y));
                    self.pending_pointer = Some((x, y));
                    self.flush_pointer(true);
                }
                self.computer_button_up(KvmButton::Left);
                cx.notify();
            }
            return;
        }
        if !std::mem::take(&mut self.pressed) { return; }
        // Fuera del cuadro se suelta en el último punto válido.
        if let Some((x, y)) = self.position(event.position).or(self.pointer) {
            self.send(InputEvent::PointerTo { x, y });
        }
        self.pending_move = false;
        self.send(InputEvent::Button { button: PhoneButton::Left, down: false });
        cx.notify();
    }

    /// Suelta el botón derecho o el del medio hacia el computador.
    fn release_button(&mut self, event: &gpui::MouseUpEvent, button: KvmButton, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.origin, Origin::Computer { .. }) || !self.held_buttons.contains(&button) { return; }
        if let Some((x, y)) = self.position(event.position).or(self.pointer) {
            self.pointer = Some((x, y));
            self.pending_pointer = Some((x, y));
            self.flush_pointer(true);
        }
        self.computer_button_up(button);
        cx.notify();
    }

    /// La subida de una tecla: hacia el computador va como HID soltado.
    fn key_up(&mut self, event: &gpui::KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.origin, Origin::Computer { .. }) || !self.control_on { return; }
        cx.stop_propagation();
        if !self.computer_sending() { return; }
        if let Some(hid) = crate::screen_keys::hid_for_key(&event.keystroke.key) {
            self.computer_key_up(hid);
        }
    }

    /// Los modificadores: se manda la bajada o subida de los que cambiaron
    /// (los izquierdos). El estado vigente se guarda siempre, también en
    /// pausa, para reponerlos al volver el control.
    fn on_modifiers_changed(&mut self, event: &gpui::ModifiersChangedEvent, _: &mut Window, _: &mut Context<Self>) {
        if matches!(self.origin, Origin::Computer { .. }) && self.control_on && self.computer_sending() {
            let now_hids = crate::screen_keys::modifier_hids(&event.modifiers);
            let old_hids = crate::screen_keys::modifier_hids(&self.mods_now);
            for hid in old_hids.iter().filter(|hid| !now_hids.contains(hid)) {
                self.computer_key_up(*hid);
            }
            for hid in now_hids.iter().filter(|hid| !old_hids.contains(hid)) {
                self.computer_key_down(*hid);
            }
        }
        self.mods_now = event.modifiers;
    }

    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text);
        if !text.is_empty() { self.send(InputEvent::Text { text }); }
    }

    fn queue_text(&mut self, text: &str) {
        for ch in text.chars() {
            if self.text.len() + ch.len_utf8() > MAX_INPUT_TEXT { self.flush_text(); }
            if self.text.is_empty() { self.text_at = Instant::now(); }
            self.text.push(ch);
        }
    }

    fn key_down(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Hacia un computador: la tecla va como HID (bajada ahora, subida en
        // `key_up`); los modificadores van por `on_modifiers_changed`. En
        // pausa no sale nada, pero la ventana se queda con la tecla.
        if matches!(self.origin, Origin::Computer { .. }) {
            if !self.control_on { return; }
            cx.stop_propagation();
            if !self.computer_sending() { return; }
            if let Some(hid) = crate::screen_keys::hid_for_key(&event.keystroke.key) {
                self.computer_key_down(hid);
            }
            return;
        }
        if !self.allowed { return; }
        let stroke = &event.keystroke;
        if (stroke.modifiers.platform || stroke.modifiers.control) && stroke.key != "v" { return; }
        if (stroke.modifiers.platform || stroke.modifiers.control) && stroke.key == "v" {
            self.flush_text();
            if let Some(mut text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let mut end = text.len().min(MAX_INPUT_TEXT);
                while !text.is_char_boundary(end) { end -= 1; }
                text.truncate(end);
                if !text.is_empty() { self.send(InputEvent::Text { text }); }
            }
        } else if !stroke.modifiers.platform && !stroke.modifiers.control {
            let key = match stroke.key.as_str() {
                "enter" => Some(PcKey::Enter), "backspace" => Some(PcKey::Backspace),
                "delete" => Some(PcKey::Delete), "tab" => Some(PcKey::Tab),
                "up" => Some(PcKey::Up), "down" => Some(PcKey::Down),
                "left" => Some(PcKey::Left), "right" => Some(PcKey::Right),
                "escape" => Some(PcKey::Escape), _ => None,
            };
            if let Some(key) = key { self.flush_text(); self.send(InputEvent::Key { key }); }
            else if let Some(text) = stroke.key_char.as_deref().filter(|s| !s.chars().any(char::is_control)) { self.queue_text(text); }
            else if stroke.key == "space" { self.queue_text(" "); }
        }
        cx.stop_propagation();
    }

    fn show(&mut self, frame: Decoded) {
        let shape = match &frame {
            Decoded::Image(frame) => (frame.width, frame.height),
            #[cfg(target_os = "macos")]
            Decoded::Surface(frame) => (frame.width(), frame.height()),
        };
        // Al cambiar las medidas la ventana toma la forma nueva; para un
        // computador también al llegar el primer cuadro (parte de un tamaño
        // genérico horizontal).
        if self.shape.is_some_and(|old| old != shape) || (self.shape.is_none() && matches!(self.origin, Origin::Computer { .. })) {
            self.reshape = true;
        }
        self.shape = Some(shape);
        let shown = match frame {
            Decoded::Image(frame) => {
                let Some(buffer) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra) else { return };
                Shown::Image(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
            }
            #[cfg(target_os = "macos")]
            Decoded::Surface(frame) => Shown::Surface(frame),
        };
        if let Some(Shown::Image(old)) = self.image.replace(shown) {
            self.retired.push(old);
        }
    }
}

impl Drop for PhoneScreen {
    fn drop(&mut self) {
        if self.pressed { self.send(InputEvent::Button { button: PhoneButton::Left, down: false }); }
        // Lo apretado hacia el computador también se suelta al cerrar, y el teclado vuelve.
        self.control_on = false;
        self.sync_window_control();
        self.release_all_computer();
        if let Origin::Computer { id, .. } = &self.origin {
            crate::computers::reset_clipboard_with(id);
        }
        // Cerrar la ventana: el de allá deja de mandar (el celular, o el
        // computador en el puente de `computers::watch_screen`).
        let _ = self.control.send(VideoControl::Stop);
    }
}

/// Errores seguidos de VideoToolbox antes de pasar a OpenH264.
#[cfg(target_os = "macos")]
const HARDWARE_FAILURES: u32 = 3;

/// El hilo de la ventana: decodifica lo que llega y deja el último cuadro. Un cuadro
/// dañado pide un keyframe (y se espera ese para seguir).
///
/// En macOS decodifica VideoToolbox; si falla varias veces seguidas, sigue OpenH264 por
/// el resto de la sesión, con los SPS/PPS que ya llegaron (el celular los manda una
/// sola vez, al empezar).
///
/// La cámara del celular va con su `camera`: decodifica OpenH264, para girar y espejar
/// cada cuadro aquí, fuera del hilo de la ventana (a `gpui::surface` no se le puede pedir).
pub(crate) fn decode_loop(
    mut frames: tokio::sync::mpsc::Receiver<VideoFrame>,
    latest: Latest,
    control: tokio::sync::mpsc::UnboundedSender<VideoControl>,
    wake: futures::channel::mpsc::UnboundedSender<Result<(), String>>,
    camera: Option<Arc<crate::phone_camera::Pose>>,
) {
    #[cfg(target_os = "macos")]
    let hardware = camera.is_none();
    let publish = |decoded: Decoded| {
        *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(decoded);
        wake.unbounded_send(Ok(())).is_ok()
    };
    let software = || match Decoder::new() {
        Ok(decoder) => Some(decoder),
        Err(error) => {
            let _ = wake.unbounded_send(Err(error));
            None
        }
    };
    #[cfg(target_os = "macos")]
    let mut decoder = if hardware { None } else { software() };
    #[cfg(target_os = "macos")]
    let (mut hardware, mut failures) = (hardware.then(atic_capture::stream::HardwareDecoder::new), 0);
    // Sin ningún decodificador no hay nada que mostrar (el error ya salió por `wake`).
    #[cfg(target_os = "macos")]
    if hardware.is_none() && decoder.is_none() {
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let Some(mut decoder) = software() else { return };
    // El último cuadro con SPS/PPS, por si hay que cambiar de decodificador a mitad.
    let mut config: Vec<u8> = Vec::new();
    while let Some(frame) = frames.blocking_recv() {
        if frame.flags & flags::FORMAT != 0 {
            if let Some(pose) = &camera {
                pose.note_format(&frame.data);
            }
            continue;
        }
        if frame.flags & flags::CONFIG != 0 {
            config.clone_from(&frame.data);
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(hw) = &mut hardware {
                match hw.decode(&frame.data) {
                    Ok(Some(decoded)) => {
                        failures = 0;
                        if !publish(Decoded::Surface(decoded)) {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(error) if failures + 1 < HARDWARE_FAILURES => {
                        failures += 1;
                        tracing::debug!(%error, "pantalla del celular: cuadro dañado");
                        let _ = control.send(VideoControl::RequestKeyframe);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "pantalla del celular: VideoToolbox no pudo; sigue OpenH264");
                        hardware = None;
                        let Some(mut fallback) = software() else { return };
                        if !config.is_empty() {
                            let _ = fallback.decode(&config);
                        }
                        decoder = Some(fallback);
                        let _ = control.send(VideoControl::RequestKeyframe);
                    }
                }
                continue;
            }
        }
        #[cfg(target_os = "macos")]
        let Some(decoder) = decoder.as_mut() else { continue };
        match decoder.decode(&frame.data) {
            Ok(Some(decoded)) => {
                let decoded = match &camera {
                    Some(pose) => pose.apply(decoded),
                    None => decoded,
                };
                if !publish(Decoded::Image(decoded)) {
                    break;
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "pantalla del celular: cuadro dañado");
                let _ = control.send(VideoControl::RequestKeyframe);
            }
        }
    }
}

/// Lo que se espera la respuesta del celular a «Pedir control» antes de ofrecerlo de nuevo.
const CONTROL_ASK_FOR: Duration = Duration::from_secs(30);

/// Un botón de la barra: con fondo que aparece con el cursor y se hunde al apretar (antes era
/// texto suelto, sin respuesta al pasar ni al hacer clic). `strong`, claro: la acción principal.
fn bar_button(
    id: (&'static str, usize),
    label: impl Into<SharedString>,
    strong: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::hover::HoverExt;
    let label: SharedString = label.into();
    let white: gpui::Hsla = gpui::white();
    let ink: gpui::Hsla = gpui::rgb(0x1a1a18).into();
    div()
        .id(id)
        .h(px(22.))
        .mx(px(2.))
        .px(px(9.))
        .flex()
        .items_center()
        .rounded(px(11.))
        .cursor_pointer()
        .on_click(on_click)
        .fx(id, move |el, h| {
            let el = if strong {
                el.text_color(ink).bg(white.opacity(0.88 + 0.12 * h.t - 0.1 * h.press))
            } else {
                el.text_color(white).bg(white.opacity(0.08 * h.t + 0.08 * h.press))
            };
            el.child(label)
        })
}

/// Un permiso en la barra: con ícono, lleno si está dado y con un fondo leve si no, para que
/// se note que se puede tocar (y pedir).
fn grant_button(
    id: &'static str,
    icon: &'static str,
    label: impl Into<SharedString>,
    on: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    use crate::hover::HoverExt;
    let label: SharedString = label.into();
    let white: gpui::Hsla = gpui::white();
    let ink: gpui::Hsla = gpui::rgb(0x1a1a18).into();
    div()
        .id(id)
        .flex_none()
        .h(px(26.))
        .mx(px(3.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .cursor_pointer()
        .on_click(on_click)
        .fx(id, move |el, h| {
            let (fg, bg) = if on { (ink, white.opacity(0.88 + 0.12 * h.t - 0.1 * h.press)) } else { (white, white.opacity(0.14 + 0.08 * h.t + 0.08 * h.press)) };
            el.text_color(fg).bg(bg).child(gpui::svg().path(icon).size(px(13.)).flex_none().text_color(fg)).child(label)
        })
}

impl Render for PhoneScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for old in self.retired.drain(..) {
            let _ = window.drop_image(old);
        }
        let shown: Option<gpui::AnyElement> = match &self.image {
            Some(Shown::Image(image)) => Some(img(image.clone()).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element()),
            #[cfg(target_os = "macos")]
            Some(Shown::Surface(frame)) => Some(gpui::surface(crate::platform::video_surface(&frame.0)).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element()),
            None => None,
        };
        // El celular giró: la ventana toma la forma del cuadro (vertical, del alto de un
        // celular; horizontal, más ancha que alta).
        if let (true, Some((w, h))) = (std::mem::take(&mut self.reshape), self.shape) {
            let shape = match (&self.origin, window.display(cx)) {
                (Origin::Computer { .. }, Some(display)) => computer_window_size(w, h, display.bounds().size, window.scale_factor()),
                _ => window_size(w, h),
            };
            window.resize(shape);
        }
        let viewport = window.viewport_size();
        self.video_rect = self.shape.and_then(|(w, h)| video_rect(viewport, w, h));
        let mut bar = div().flex_none().h(px(TOP_H)).flex().items_center().text_size(px(11.))
            .text_color(gpui::white()).child(div().flex_1().child(chrome::drag(TOP_H)));
        // Un computador: mirar, con un botón por pantalla si ofreció varias
        // (la marcada es la que se está viendo) y el de «Controlar».
        if matches!(self.origin, Origin::Computer { .. }) {
            if self.monitors.len() > 1 {
                for (pos, info) in self.monitors.iter().enumerate() {
                    let index = info.index;
                    let label = tf("pill.screen.monitor", &[("n", &(pos + 1))]);
                    bar = bar.child(bar_button(("screen-monitor", pos), label, index == self.monitor_now, cx.listener(move |view, _, _, _| {
                        view.monitor_now = index;
                        let _ = view.control.send(VideoControl::SetMonitor { index });
                    })));
                }
            }
            // «Controlar»: si el otro todavía no lo permite, se lo pide; en pausa, su dueño
            // está usando su equipo.
            if self.control_state == ControlState::Paused {
                if let Origin::Computer { name, .. } = &self.origin {
                    bar = bar.child(div().px(px(8.)).text_color(gpui::rgb(0xaaaaaa)).child(tf("pill.screen.controlPaused", &[("name", name)])));
                }
            }
            let off = matches!(self.control_state, ControlState::Off | ControlState::Other);
            let asked = off && self.control_asked.is_some_and(|at| at.elapsed() < CONTROL_ASK_FOR);
            // Con el teclado yéndose entero, cómo volver: el ⌘Tab de aquí no responde.
            if self.keys_sent && f32::from(viewport.width) > 640. {
                let key = if cfg!(target_os = "macos") { "pill.screen.controlEscapeMac" } else { "pill.screen.controlEscape" };
                bar = bar.child(div().px(px(8.)).text_color(gpui::rgb(0xaaaaaa)).child(t(key)));
            }
            if self.cannot_ask {
                if let Origin::Computer { name, .. } = &self.origin {
                    bar = bar.child(div().px(px(8.)).text_color(gpui::rgb(0xaaaaaa)).child(tf("pill.screen.controlUpdate", &[("name", name)])));
                }
            }
            // Un botón por permiso: prendido si está dado; si no, al tocarlo se pide.
            let label = if asked { "pill.screen.asked" } else { "pill.screen.control" };
            bar = bar.child(grant_button("computer-control", "icons/mouse-pointer-2.svg", t(label), self.control_on, cx.listener(move |view, _, _, cx| {
                if view.control_on {
                    view.control_on = false;
                    view.release_all_computer();
                } else if !asked {
                    view.ask_computer_control();
                    Self::refresh_after_ask(cx);
                }
                view.sync_window_control();
                cx.notify();
            })));
            let asked = self.clipboard_asked.is_some_and(|at| at.elapsed() < CONTROL_ASK_FOR);
            let label = if asked { "pill.screen.asked" } else { "pill.screen.clipboard" };
            bar = bar.child(grant_button("computer-clipboard", "icons/clipboard.svg", t(label), self.clipboard == (true, true), cx.listener(move |view, _, _, cx| {
                if !asked {
                    view.toggle_computer_clipboard();
                    Self::refresh_after_ask(cx);
                }
                cx.notify();
            })));
            bar = bar.child(grant_button("computer-send", "icons/arrow-up.svg", t("pill.screen.sendFile"), false, cx.listener(|view, _, _, cx| {
                let Origin::Computer { id, name, .. } = &view.origin else { return };
                let (id, prompt) = (id.clone(), tf("pill.devices.panel.sendPrompt", &[("name", name)]));
                let picked = cx.prompt_for_paths(gpui::PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(prompt.into()) });
                cx.spawn(async move |_, _| {
                    if let Ok(Ok(Some(paths))) = picked.await {
                        if !paths.is_empty() {
                            crate::computers::send_files(&id, paths);
                        }
                    }
                })
                .detach();
            })));
            bar = bar.child(div().w(px(6.)).flex_none());
        } else if self.allowed {
            for (id, label, key) in [("back", "pill.phoneScreen.back", PcKey::Escape), ("home", "pill.phoneScreen.home", PcKey::Home), ("recents", "pill.phoneScreen.recents", PcKey::Recents)] {
                bar = bar.child(bar_button((id, 0), t(label), false, cx.listener(move |view, _, _, _| { view.flush_text(); view.send(InputEvent::Key { key }); })));
            }
        } else {
            // Solo mirar: si el celular lo entiende, se le puede pedir el control desde aquí.
            let asked = self.control_asked.is_some_and(|at| at.elapsed() < CONTROL_ASK_FOR);
            let note = match (asked, self.control_failed) {
                (true, _) => "pill.phoneScreen.controlAsked",
                (false, true) => "pill.phoneScreen.controlAskFailed",
                _ => "pill.phoneScreen.viewOnly",
            };
            bar = bar.child(div().px(px(8.)).text_color(gpui::rgb(0xaaaaaa)).child(t(note)));
            if !asked && crate::phone::can_request_control(&self.device_id) {
                bar = bar.child(bar_button(("ask-control", 0), t("pill.phoneScreen.askControl"), true, cx.listener(|view, _, _, cx| {
                    let sent = crate::phone::request_control(&view.device_id);
                    view.control_failed = !sent;
                    if sent {
                        view.control_asked = Some(Instant::now());
                        // Pasado el plazo sin respuesta, el botón vuelve.
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(CONTROL_ASK_FOR).await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                    }
                    cx.notify();
                })));
            }
        }
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up(gpui::MouseButton::Right, cx.listener(|view, event, window, cx| view.release_button(event, KvmButton::Right, window, cx)))
            .on_mouse_up_out(gpui::MouseButton::Right, cx.listener(|view, event, window, cx| view.release_button(event, KvmButton::Right, window, cx)))
            .on_mouse_up(gpui::MouseButton::Middle, cx.listener(|view, event, window, cx| view.release_button(event, KvmButton::Middle, window, cx)))
            .on_mouse_up_out(gpui::MouseButton::Middle, cx.listener(|view, event, window, cx| view.release_button(event, KvmButton::Middle, window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(gpui::black())
            // La barra: `drag` llena una fila, así que va en una de alto fijo.
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .relative()
                    // Con el control encendido, la mira de control; en pausa
                    // (o sin controlar), el cursor normal del sistema.
                    .cursor(if self.computer_sending() { gpui::CursorStyle::Crosshair } else { gpui::CursorStyle::Arrow })
                    .children(shown)
                    // Soltar archivos sobre su pantalla se los manda.
                    .on_drop(cx.listener(|view, paths: &gpui::ExternalPaths, _, _| {
                        if let Origin::Computer { id, .. } = &view.origin {
                            crate::computers::send_files(id, paths.paths().to_vec());
                        }
                    }))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                        window.focus(&view.focus, cx);
                        if matches!(view.origin, Origin::Computer { .. }) {
                            if let Some((x, y)) = view.position(event.position) {
                                view.computer_button_down(KvmButton::Left, x, y);
                                cx.notify();
                            }
                            return;
                        }
                        if let Some((x, y)) = view.position(event.position) {
                            view.pointer = Some((x, y)); view.pressed = true;
                            view.send(InputEvent::PointerTo { x, y });
                            view.send(InputEvent::Button { button: PhoneButton::Left, down: true });
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(|view, event: &gpui::MouseDownEvent, _, _| {
                        if matches!(view.origin, Origin::Computer { .. }) {
                            if let Some((x, y)) = view.position(event.position) { view.computer_button_down(KvmButton::Right, x, y); }
                        } else if view.position(event.position).is_some() { view.send(InputEvent::Key { key: PcKey::Escape }); }
                    }))
                    .on_mouse_down(gpui::MouseButton::Middle, cx.listener(|view, event: &gpui::MouseDownEvent, _, _| {
                        if matches!(view.origin, Origin::Computer { .. }) {
                            if let Some((x, y)) = view.position(event.position) { view.computer_button_down(KvmButton::Middle, x, y); }
                        } else if view.position(event.position).is_some() { view.send(InputEvent::Key { key: PcKey::Home }); }
                    }))
                    .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                        // Hacia un computador el puntero se mueve solo, sin
                        // botón apretado (con ritmo, ver `queue_pointer`).
                        if matches!(view.origin, Origin::Computer { .. }) {
                            if let Some((x, y)) = view.position(event.position) {
                                view.pointer = Some((x, y));
                                view.queue_pointer(x, y);
                            }
                        } else if view.pressed {
                            if let Some(point) = view.position(event.position) {
                                view.pointer = Some(point); view.pending_move = true; cx.notify();
                            }
                        }
                    }))
                    .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, _, _| {
                        // Hacia un computador: puntero puesto y rueda al tiro,
                        // con el mismo signo que la del celular.
                        if matches!(view.origin, Origin::Computer { .. }) {
                            if let Some((x, y)) = view.position(event.position) {
                                view.pointer = Some((x, y));
                                view.queue_pointer(x, y);
                                let delta = event.delta.pixel_delta(px(20.));
                                view.send_computer(ScreenInput::Wheel { dx: -f32::from(delta.x), dy: -f32::from(delta.y) });
                            }
                            return;
                        }
                        if let Some((x, y)) = view.position(event.position) {
                            view.send(InputEvent::PointerTo { x, y });
                            if view.scroll == (0., 0.) { view.scroll_at = Instant::now(); }
                            let delta = event.delta.pixel_delta(px(20.));
                            view.scroll.0 -= f32::from(delta.x); view.scroll.1 -= f32::from(delta.y);
                        }
                    }))
                    .when(self.pressed || !self.held_buttons.is_empty(), |el| {
                        if let (Some((x, y)), Some(rect)) = (self.pointer, self.video_rect) {
                            el.child(div().absolute().left(rect.origin.x + rect.size.width * x - px(5.))
                                .top(rect.origin.y - px(TOP_H) + rect.size.height * y - px(5.))
                                .size(px(10.)).rounded_full().bg(gpui::white().opacity(0.7)))
                        } else { el }
                    })
                    .when(self.image.is_none() || self.status.is_some(), |el| {
                        let text: SharedString = self.status.clone().unwrap_or_else(|| match &self.origin {
                            Origin::Phone => t("pill.phoneScreen.waiting").into(),
                            Origin::Computer { name, .. } => tf("pill.screen.waiting", &[("name", name)]).into(),
                        });
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .px(px(24.))
                                .text_center()
                                .text_size(px(13.))
                                .text_color(crate::theme::hsla(crate::theme::MUTED))
                                .child(text),
                        )
                    }),
            )
    }
}

/// Rectángulo del video, descontando la barra y las franjas de Contain.
fn video_rect(viewport: gpui::Size<gpui::Pixels>, w: u32, h: u32) -> Option<Bounds<gpui::Pixels>> {
    let width = f32::from(viewport.width);
    let height = f32::from(viewport.height) - TOP_H;
    if width <= 0. || height <= 0. || w == 0 || h == 0 { return None; }
    let scale = (width / w as f32).min(height / h as f32);
    let (vw, vh) = (w as f32 * scale, h as f32 * scale);
    Some(Bounds { origin: gpui::point(px((width - vw) / 2.), px(TOP_H + (height - vh) / 2.)), size: size(px(vw), px(vh)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_puntero_se_normaliza_sobre_el_monitor() {
        // Centro y bordes de la pantalla principal.
        assert_eq!(normalizar_puntero((960.0, 540.0), (0, 0, 1920, 1080)), (0.5, 0.5, true));
        assert_eq!(normalizar_puntero((0.0, 0.0), (0, 0, 1920, 1080)), (0.0, 0.0, true));
        assert_eq!(normalizar_puntero((1920.0, 1080.0), (0, 0, 1920, 1080)), (1.0, 1.0, false));
        // Monitor a la izquierda, con origen negativo: su centro es visible y el
        // de la principal queda fuera (invisible, recortado al borde).
        assert_eq!(normalizar_puntero((-960.0, 540.0), (-1920, 0, 1920, 1080)), (0.5, 0.5, true));
        assert_eq!(normalizar_puntero((960.0, 540.0), (-1920, 0, 1920, 1080)), (1.0, 0.5, false));
        assert_eq!(normalizar_puntero((-1920.0, 0.0), (-1920, 0, 1920, 1080)), (0.0, 0.0, true));
        // Retina: puntero y rectángulo en puntos, el centro sigue siendo 0,5.
        assert_eq!(normalizar_puntero((756.0, 491.0), (0, 0, 1512, 982)), (0.5, 0.5, true));
        // Sin número: invisible en la esquina, sin romper nada.
        assert_eq!(normalizar_puntero((f64::NAN, 10.0), (0, 0, 1920, 1080)), (0.0, 0.0, false));
        assert_eq!(normalizar_puntero((10.0, f64::INFINITY), (0, 0, 1920, 1080)), (0.0, 0.0, false));
    }

    #[test]
    fn separa_las_unidades_nal() {
        let bytes = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        let nals = split_annex_b(&bytes);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0, 0, 0, 1, 0x67, 1, 2]);
        assert_eq!(nals[2], &[0, 0, 0, 1, 0x65, 4, 5]);
    }
}

// --- La pantalla del PC en el celular --------------------------------------------------

/// Cuadros por segundo de la pantalla del PC por software, como mucho. Si
/// capturar y codificar tardan más, o la red no da, sale a lo que alcance.
const SHARE_FPS: f32 = 30.;
/// El bitrate de partida y el tope por software: la conexión lo baja según la red
/// (`atic_sync::video`).
const SHARE_BITRATE: u32 = 4_000_000;
/// Por el camino del sistema (captura y codificador de hardware) se pide el doble:
/// 60 cuadros/s y un tope de bitrate mayor en proporción. La conexión lo baja solo
/// si la red no da, y el teléfono (y el otro computador, que comparte el camino)
/// muestran a 60 sin esfuerzo extra.
const LIVE_FPS: u32 = 60;
const LIVE_BITRATE: u32 = 8_000_000;
/// Hacia otro computador se pide más: se mira en una pantalla grande y casi siempre por la
/// misma red. Por software, y por el camino del sistema.
const COMPUTER_BITRATE: u32 = 8_000_000;
const COMPUTER_LIVE_BITRATE: u32 = 20_000_000;
/// OpenH264 (Windows) no alcanza a codificar más ancho que esto a un ritmo usable.
const SOFTWARE_WIDTH: u32 = 1920;
/// Las pasadas que se le dan al último cuadro al quedar quieta la pantalla, para que termine
/// nítido (el de un cambio grande sale borroso).
const REFINE_TIMES: u8 = 10;

/// Las pantallas del PC, tal como se las ofrece al celular (`ScreenInfo::index` es su lugar
/// en la lista).
fn screen_list(monitors: &[atic_capture::MonitorInfo]) -> Vec<atic_sync::video::ScreenInfo> {
    monitors
        .iter()
        .enumerate()
        .map(|(i, m)| atic_sync::video::ScreenInfo { index: i as u32, width: m.bounds.width, height: m.bounds.height, primary: m.is_primary })
        .collect()
}

/// La pantalla `index` (la principal si no se pide o ya no existe).
fn pick_screen(monitors: &[atic_capture::MonitorInfo], index: Option<u32>) -> Option<(usize, atic_capture::MonitorInfo)> {
    let asked = index.map(|i| i as usize).and_then(|i| monitors.get(i).map(|m| (i, m)));
    asked
        .or_else(|| monitors.iter().enumerate().find(|(_, m)| m.is_primary))
        .or_else(|| monitors.first().map(|m| (0, m)))
        .map(|(i, m)| (i, m.clone()))
}

/// Hacia dónde apuntan las entradas de quien mira mientras se comparte:
/// los toques del celular caen sobre la pantalla compartida, y al computador
/// se le dice qué pedazo de pantalla se le comparte (para que su entrada caiga ahí).
#[derive(Clone)]
enum Aim {
    Phone,
    Computer(String),
}

/// Mientras dura la vista, mantiene la puntería puesta: con el celular, sus
/// toques caen sobre la pantalla compartida (`control::set_pointer_screen`);
/// con otro computador, su área compartida (`computers::set_screen_area`).
/// Al soltarse se limpia, como estaba.
struct PointerAim(Aim);

impl PointerAim {
    fn on(aim: &Aim, monitor: &atic_capture::MonitorInfo) -> Self {
        Self::aim(aim, monitor);
        Self(aim.clone())
    }

    fn aim(aim: &Aim, monitor: &atic_capture::MonitorInfo) {
        let b = &monitor.bounds;
        match aim {
            Aim::Phone => crate::platform::control::set_pointer_screen(Some((b.x, b.y, b.width, b.height))),
            Aim::Computer(id) => crate::computers::set_screen_area(id, Some((b.x, b.y, b.width, b.height))),
        }
    }
}

impl Drop for PointerAim {
    fn drop(&mut self) {
        match &self.0 {
            Aim::Phone => {
                // Al dejar de compartir no queda nada apretado del toque del celular.
                crate::platform::control::soltar_todo();
                crate::platform::control::set_pointer_screen(None);
            }
            Aim::Computer(id) => crate::computers::set_screen_area(id, None),
        }
    }
}

/// Lo que el hilo del puntero aparte comparte con quien comparte: el rectángulo
/// (x, y, ancho, alto en el espacio del cursor) del monitor que se está mirando y
/// la señal de parar. Soltar la guardia para el hilo, sin falta.
struct EstadoVigia {
    rect: Mutex<(i32, i32, u32, u32)>,
    parar: AtomicBool,
}

struct GuardiaPuntero(Arc<EstadoVigia>);

impl GuardiaPuntero {
    /// El puntero ahora va sobre otro monitor (`SetMonitor`): se sigue ahí.
    fn aim(&self, monitor: &atic_capture::MonitorInfo) {
        let b = &monitor.bounds;
        *self.0.rect.lock().unwrap_or_else(|e| e.into_inner()) = (b.x, b.y, b.width, b.height);
    }
}

impl Drop for GuardiaPuntero {
    fn drop(&mut self) {
        self.0.parar.store(true, Ordering::Relaxed);
    }
}

/// El puntero del sistema, en el espacio del cursor, normalizado 0..1 sobre el
/// rectángulo del monitor: `(x, y, visible)`. `visible` false si está en otro monitor
/// (las coordenadas igual van recortadas 0..1). Puntero y rectángulo van en el
/// mismo espacio (puntos en macOS, píxeles físicos en Windows), así que la escala
/// Retina no entra: en puntos, el centro es 0,5 con escala 1 o 2.
fn normalizar_puntero(puntero: (f64, f64), rect: (i32, i32, u32, u32)) -> (f32, f32, bool) {
    let (ox, oy, ow, oh) = rect;
    let (px, py) = puntero;
    if !px.is_finite() || !py.is_finite() || ow == 0 || oh == 0 {
        return (0.0, 0.0, false);
    }
    let visible = px >= ox as f64 && px < (ox + ow as i32) as f64 && py >= oy as f64 && py < (oy + oh as i32) as f64;
    let x = ((px - ox as f64) / ow as f64).clamp(0.0, 1.0) as f32;
    let y = ((py - oy as f64) / oh as f64).clamp(0.0, 1.0) as f32;
    (x, y, visible)
}

/// El hilo liviano que manda el puntero aparte (~60/s solo si cambió, más un
/// reenvío cada ~1 s por si se perdió uno), para el celular que lo dibuja. Vive
/// mientras dure la guardia en el hilo que comparte; al soltarla se acaba.
fn guardia_puntero(device_id: String, monitor: &atic_capture::MonitorInfo) -> GuardiaPuntero {
    let b = &monitor.bounds;
    let estado = Arc::new(EstadoVigia {
        rect: Mutex::new((b.x, b.y, b.width, b.height)),
        parar: AtomicBool::new(false),
    });
    let hilo = estado.clone();
    std::thread::Builder::new()
        .name("atic-puntero-pc".into())
        .spawn(move || {
            let mut ultimo: Option<(f32, f32, bool)> = None;
            let mut enviado_en = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or_else(Instant::now);
            while !hilo.parar.load(Ordering::Relaxed) {
                if let Some(puntero) = crate::platform::control::cursor_position() {
                    let rect = *hilo.rect.lock().unwrap_or_else(|e| e.into_inner());
                    let ahora = normalizar_puntero(puntero, rect);
                    let repite = enviado_en.elapsed() >= Duration::from_secs(1);
                    if ultimo != Some(ahora) || repite {
                        if crate::phone::phone_cursor(&device_id, ahora.0, ahora.1, ahora.2) {
                            ultimo = Some(ahora);
                            enviado_en = Instant::now();
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            }
        })
        .ok();
    GuardiaPuntero(estado)
}

/// Quien comparte la pantalla del PC con el celular
/// (`Desktop::on_screen_request`): sus toques caen sobre la pantalla compartida.
pub fn share(request: atic_sync::video::ScreenRequest) -> Result<atic_sync::video::ScreenSource, String> {
    share_screen(request, Aim::Phone)
}

/// Quien comparte la pantalla del PC con otro computador: `device_id` es el
/// equipo que mira, y su entrada (si tiene permiso) cae sobre el monitor compartido.
pub fn share_with_computer(request: atic_sync::video::ScreenRequest) -> Result<atic_sync::video::ScreenSource, String> {
    let device_id = request.device_id.clone();
    share_screen(request, Aim::Computer(device_id))
}

/// La pantalla que pide quien mira (la principal si no pide ninguna), y puede
/// cambiar a otra mientras mira. Primero por el camino del sistema (captura y
/// codificador de hardware, `atic_capture::stream`); si no se puede,
/// capturada y codificada por software en su propio hilo. Con `aim`, la
/// entrada de quien mira cae sobre la pantalla compartida.
fn share_screen(request: atic_sync::video::ScreenRequest, aim: Aim) -> Result<atic_sync::video::ScreenSource, String> {
    let monitors = atic_capture::monitors::enumerate();
    let (index, monitor) = pick_screen(&monitors, request.monitor).ok_or("No se encontró la pantalla del PC.")?;
    let offered = (screen_list(&monitors), index as u32);
    // El puntero va aparte solo para el celular que lo dibuja; entre computadores
    // va quemado en los cuadros, como siempre.
    let puntero_aparte = matches!(aim, Aim::Phone) && !request.draw_cursor;
    match share_live(&monitor, &request, offered.clone(), aim.clone(), puntero_aparte) {
        Ok(source) => return Ok(source),
        Err(error) => tracing::info!(%error, "pantalla del PC por software"),
    }
    // Una primera captura dice si hay permiso (en macOS, Grabación de pantalla).
    if atic_capture::engine::capture_monitor_for_stream(&monitor, request.draw_cursor).is_none() {
        return Err(t("pill.phoneScreen.noCapture").to_string());
    }
    let (frames_tx, frames) = tokio::sync::mpsc::channel(4);
    let (control, mut asked) = tokio::sync::mpsc::unbounded_channel();
    tracing::info!(equipo = %request.device_id, ancho = request.max_width, pantalla = index, "compartiendo la pantalla del PC");
    let draw_cursor = request.draw_cursor;
    let bitrate = if matches!(aim, Aim::Computer(_)) { COMPUTER_BITRATE } else { SHARE_BITRATE };
    let guardia = puntero_aparte.then(|| guardia_puntero(request.device_id.clone(), &monitor));
    let mut monitor = monitor;
    std::thread::Builder::new()
        .name("atic-compartir-pantalla".into())
        .spawn(move || {
            let _guardia = guardia;
            let _aim = PointerAim::on(&aim, &monitor);
            let mut encoder = atic_capture::h264::ScreenEncoder::new(request.max_width.min(SOFTWARE_WIDTH), bitrate, SHARE_FPS);
            let started = std::time::Instant::now();
            let period = Duration::from_secs_f32(1. / SHARE_FPS);
            let mut source = FrameSource::new(&monitor, draw_cursor);
            loop {
                let tick = std::time::Instant::now();
                loop {
                    match asked.try_recv() {
                        Ok(VideoControl::RequestKeyframe) => encoder.request_keyframe(),
                        Ok(VideoControl::SetBitrate { bps }) => encoder.set_bitrate(bps),
                        Ok(VideoControl::SetMonitor { index }) => {
                            if let Some((_, next)) = pick_screen(&atic_capture::monitors::enumerate(), Some(index)) {
                                tracing::info!(pantalla = index, "se cambió de pantalla del PC");
                                PointerAim::aim(&aim, &next);
                                if let Some(guardia) = &_guardia {
                                    guardia.aim(&next);
                                }
                                monitor = next;
                                source = FrameSource::new(&monitor, draw_cursor);
                                // Si cambian las medidas, el codificador manda el FORMAT solo.
                                encoder.request_keyframe();
                            }
                        }
                        // Son de la cámara del celular: una pantalla no los recibe.
                        Ok(VideoControl::SetLens { .. } | VideoControl::SetTorch { .. } | VideoControl::SetZoom { .. } | VideoControl::SetSize { .. }) => {}
                        Ok(VideoControl::Stop) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                            tracing::info!("dejaron de mirar la pantalla del PC");
                            return;
                        }
                        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    }
                }
                // El plazo del toque emulado vence aquí también (sin dedos en
                // gesto, no hace nada).
                crate::platform::control::tick_toque();
                // La conexión va atrasada (su cola está llena): este cuadro no se captura.
                // Así no se acumula y el video baja de cuadros por segundo sin atrasarse.
                if frames_tx.capacity() == 0 {
                    std::thread::sleep(period);
                    continue;
                }
                let Some(frame) = source.next(&monitor, period, encoder.wants_keyframe()) else {
                    if let Some(rest) = period.checked_sub(tick.elapsed()) {
                        std::thread::sleep(rest);
                    }
                    continue;
                };
                let pts_us = started.elapsed().as_micros() as u64;
                match encoder.encode(&frame.bgra, frame.width(), frame.height()) {
                    Ok(out) => {
                        for (flags, data) in out {
                            // Hay lugar (se miró arriba); si no, espera un poco: el FORMAT y su
                            // keyframe van juntos.
                            if frames_tx.blocking_send(VideoFrame { flags, pts_us, data }).is_err() {
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "no se pudo codificar la pantalla del PC");
                        return;
                    }
                }
                if let Some(rest) = period.checked_sub(tick.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(atic_sync::video::ScreenSource { frames, control, max_bitrate: bitrate, monitors: offered.0, monitor: offered.1 })
}

/// De dónde salen los cuadros por software. En Windows, DXGI Desktop Duplication
/// (avisa cuando algo cambió y no pasa por GDI); si no se puede o se pierde, `BitBlt`.
/// En macOS, la captura a resolución nominal (un tercio de lo que cuesta la completa).
struct FrameSource {
    #[cfg(windows)]
    duplicator: Option<atic_capture::engine::dxgi::Duplicator>,
    /// El último cuadro: con la pantalla quieta, un keyframe pedido sale de él.
    last: Option<atic_capture::Frame>,
    /// Las pasadas que le faltan a `last`.
    refine: u8,
    /// Si el puntero va quemado en los cuadros: por BitBlt se respeta; DXGI no
    /// trae el cursor en el cuadro (como hasta ahora) y la imagen nominal de
    /// macOS tampoco.
    draw_cursor: bool,
}

impl FrameSource {
    fn new(monitor: &atic_capture::MonitorInfo, draw_cursor: bool) -> Self {
        #[cfg(windows)]
        let duplicator = match atic_capture::engine::dxgi::Duplicator::new(monitor) {
            Ok(duplicator) => Some(duplicator),
            Err(error) => {
                tracing::info!(%error, "pantalla del PC con BitBlt (sin DXGI)");
                None
            }
        };
        #[cfg(not(windows))]
        let _ = monitor;
        Self {
            #[cfg(windows)]
            duplicator,
            last: None,
            refine: 0,
            draw_cursor,
        }
    }

    /// El cuadro a codificar: uno nuevo, o el último si no cambió nada pero hace falta
    /// un keyframe o todavía se está repasando. `None`: nada que mandar.
    fn next(&mut self, monitor: &atic_capture::MonitorInfo, wait: Duration, need_key: bool) -> Option<&atic_capture::Frame> {
        match self.capture(monitor, wait) {
            Some(frame) => {
                self.last = Some(frame);
                self.refine = REFINE_TIMES;
            }
            None if need_key => {}
            None if self.refine > 0 => self.refine -= 1,
            None => return None,
        }
        self.last.as_ref()
    }

    #[cfg(windows)]
    fn capture(&mut self, monitor: &atic_capture::MonitorInfo, wait: Duration) -> Option<atic_capture::Frame> {
        if let Some(duplicator) = &mut self.duplicator {
            match duplicator.next_frame(wait.as_millis() as u32) {
                Ok(frame) => return frame,
                Err(error) => {
                    // Se perdió (cambio de modo, UAC, bloqueo): se intenta rehacer una vez;
                    // si no, sigue con BitBlt.
                    tracing::info!(%error, "DXGI se perdió; se rehace");
                    self.duplicator = atic_capture::engine::dxgi::Duplicator::new(monitor).ok();
                    return None;
                }
            }
        }
        atic_capture::engine::capture_monitor_for_stream(monitor, self.draw_cursor)
    }

    #[cfg(not(windows))]
    fn capture(&mut self, monitor: &atic_capture::MonitorInfo, _wait: Duration) -> Option<atic_capture::Frame> {
        atic_capture::engine::capture_monitor_for_stream(monitor, self.draw_cursor)
    }
}

/// La pantalla del PC por el camino del sistema. Lo que pide quien mira lo atiende un
/// hilo que guarda el stream: soltarlo (al parar) detiene la captura. Con `aim`, la
/// entrada de quien mira cae sobre la pantalla compartida.
fn share_live(
    monitor: &atic_capture::MonitorInfo,
    request: &atic_sync::video::ScreenRequest,
    offered: (Vec<atic_sync::video::ScreenInfo>, u32),
    aim: Aim,
    puntero_aparte: bool,
) -> Result<atic_sync::video::ScreenSource, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

    // 8 cuadros: a 60 fps es el mismo colchón en tiempo que 4 a 30.
    let (frames_tx, frames) = tokio::sync::mpsc::channel(8);
    let (control, mut asked) = tokio::sync::mpsc::unbounded_channel();
    // Un cuadro que no cupo rompe la cadena: se descarta hasta un keyframe, que pide el
    // hilo de los pedidos.
    let need_key = Arc::new(AtomicBool::new(false));
    let started = std::time::Instant::now();
    // Se arma de nuevo con cada pantalla: cada `ScreenStream` toma su salida y su aviso.
    // El `draw_cursor` del pedido vale en cada armado, también tras un `SetMonitor`.
    let draw_cursor = request.draw_cursor;
    let bitrate = if matches!(aim, Aim::Computer(_)) { COMPUTER_LIVE_BITRATE } else { LIVE_BITRATE };
    let start = {
        let frames_tx = frames_tx.clone();
        let need_key = need_key.clone();
        let max_width = request.max_width;
        move |monitor: &atic_capture::MonitorInfo| {
            let tx = frames_tx.clone();
            let lost = need_key.clone();
            let output = Box::new(move |flags: u8, data: Vec<u8>| {
                let key = flags & (atic_capture::h264::out::KEY | atic_capture::h264::out::FORMAT) != 0;
                if !key && lost.load(Ordering::Relaxed) {
                    return;
                }
                let frame = VideoFrame { flags, pts_us: started.elapsed().as_micros() as u64, data };
                match tx.try_send(frame) {
                    Ok(()) if key => lost.store(false, Ordering::Relaxed),
                    Ok(()) | Err(TrySendError::Closed(_)) => {}
                    Err(TrySendError::Full(_)) => lost.store(true, Ordering::Relaxed),
                }
            });
            // La conexión va atrasada (su cola está llena): ese cuadro ni se codifica.
            let room = frames_tx.clone();
            let ready = Box::new(move || room.capacity() > 0);
            atic_capture::stream::ScreenStream::start(monitor, max_width, bitrate, LIVE_FPS, draw_cursor, output, ready)
        }
    };
    let mut stream = start(monitor)?;
    tracing::info!(equipo = %request.device_id, medidas = ?stream.size(), "compartiendo la pantalla del PC (hardware)");
    let guardia = puntero_aparte.then(|| guardia_puntero(request.device_id.clone(), monitor));
    let aimed = monitor.clone();
    std::thread::Builder::new()
        .name("atic-compartir-pantalla".into())
        .spawn(move || {
            let _guardia = guardia;
            let _aim = PointerAim::on(&aim, &aimed);
            // Los cuadros salen solos (desde el sistema); aquí solo se atienden los pedidos.
            let _frames = frames_tx;
            // Un solo pedido por cada cuadro perdido.
            let mut asked_for_loss = false;
            loop {
                // El plazo del toque emulado vence en esta vuelta (~20 ms).
                crate::platform::control::tick_toque();
                let lost = need_key.load(Ordering::Relaxed);
                if lost && !asked_for_loss {
                    stream.request_keyframe();
                }
                asked_for_loss = lost;
                match asked.try_recv() {
                    Ok(VideoControl::RequestKeyframe) => stream.request_keyframe(),
                    Ok(VideoControl::SetBitrate { bps }) => stream.set_bitrate(bps),
                    Ok(VideoControl::SetMonitor { index }) => {
                        let Some((_, next)) = pick_screen(&atic_capture::monitors::enumerate(), Some(index)) else { continue };
                        // La captura nueva trae su FORMAT y su keyframe; la anterior se suelta al asignar.
                        match start(&next) {
                            Ok(new) => {
                                tracing::info!(pantalla = index, medidas = ?new.size(), "se cambió de pantalla del PC");
                                PointerAim::aim(&aim, &next);
                                if let Some(guardia) = &_guardia {
                                    guardia.aim(&next);
                                }
                                stream = new;
                            }
                            Err(error) => tracing::warn!(%error, pantalla = index, "no se pudo cambiar de pantalla"),
                        }
                    }
                    // Son de la cámara del celular: una pantalla no los recibe.
                    Ok(VideoControl::SetLens { .. } | VideoControl::SetTorch { .. } | VideoControl::SetZoom { .. } | VideoControl::SetSize { .. }) => {}
                    Ok(VideoControl::Stop) | Err(TryRecvError::Disconnected) => {
                        tracing::info!("dejaron de mirar la pantalla del PC");
                        return;
                    }
                    Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(atic_sync::video::ScreenSource { frames, control, max_bitrate: bitrate, monitors: offered.0, monitor: offered.1 })
}
