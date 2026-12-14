//! La pantalla del celular en el PC: cuando la app de Android comparte su pantalla
//! (`atic_sync::video`), se abre una ventana que la muestra. La misma ventana
//! (`PhoneScreen`, según su `Origin`) muestra solo mirar la pantalla de otro
//! computador vinculado (`open_computer`), sin toques ni teclado hacia allá.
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
fn split_annex_b(bytes: &[u8]) -> Vec<&[u8]> {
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
/// otro computador (solo mirar). En el segundo caso, `monitors` se llena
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
fn raise_computer(id: &str, cx: &mut App) -> bool {
    let handles: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneScreen>()).collect();
    let mut found = false;
    for handle in &handles {
        let _ = handle.update(cx, |view, window, _| {
            if matches!(&view.origin, Origin::Computer { id: other, .. } if other.as_str() == id) {
                found = true;
                if crate::win::FOCUS_ON_OPEN {
                    window.activate_window();
                }
                crate::win::bring_to_front(window);
            }
        });
    }
    found
}

/// Abre la ventana que mira la pantalla del computador `id` (solo ver: sin
/// toques ni teclado hacia allá). Si ya hay una ventana para ese equipo, la
/// trae al frente. La parte de red vive en `computers::watch_screen`: aquí
/// solo se arma el canal de cuadros y de control que consume la ventana.
pub fn open_computer(id: String, name: String, cx: &mut App) -> anyhow::Result<()> {
    if raise_computer(&id, cx) {
        return Ok(());
    }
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
    if crate::computers::watch_screen(&id, 1920, None, on_ready, on_frame, on_end, control_rx).is_none() {
        anyhow::bail!("no se pudo pedir la pantalla de «{name}»");
    }
    let hello = VideoHello {
        source: atic_sync::video::VideoSource::Screen,
        direction: atic_sync::video::VideoDirection::Receive,
        codec: "h264".into(),
        width: 1920,
        height: 0,
        rotation: 0,
        monitor: None,
    };
    let link = VideoLink { device_id: id.clone(), hello, frames, control: control_tx };
    let origin = Origin::Computer { id, name: name.clone(), monitors, end };
    // Parte horizontal y grande; con el primer cuadro la ventana toma la
    // forma real (`show` marca el primer reshape para un computador).
    let shape = size(px(1600.), px(1000.));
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
            let view = PhoneScreen::new(link, origin, cx);
            window.focus(&view.focus, cx);
            view
        })
    })?;
    let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
    Ok(())
}

/// El tamaño de la ventana para un cuadro de `w × h`: vertical, del alto de un celular
/// en pantalla; horizontal, de un ancho cómodo. Con su proporción y la barra arriba.
fn window_size(w: u32, h: u32) -> gpui::Size<gpui::Pixels> {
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
enum Decoded {
    Image(atic_capture::h264::Frame),
    #[cfg(target_os = "macos")]
    Surface(atic_capture::stream::HardwareFrame),
}

/// El último cuadro decodificado, que deja el hilo y toma la ventana.
type Latest = Arc<Mutex<Option<Decoded>>>;

/// Lo que muestra la ventana.
enum Shown {
    Image(Arc<RenderImage>),
    #[cfg(target_os = "macos")]
    Surface(atic_capture::stream::HardwareFrame),
}

pub struct PhoneScreen {
    /// De quién es la pantalla; un computador solo se mira, nunca se toca.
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
            .spawn(move || decode_loop(frames, thread_latest, thread_control, wake))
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
                    // Un computador solo se mira: el control es solo del celular.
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
            scroll_at: Instant::now(), allowed: false, control_asked: None, control_failed: false, image: None, retired: Vec::new(), control, status: None, shape: None, reshape: false, ended: false }
    }

    fn send(&self, event: InputEvent) {
        // Al computador no se le manda nada: `allowed` nunca se prende allá.
        if self.allowed && matches!(self.origin, Origin::Phone) { crate::phone::phone_input(&self.device_id, event); }
    }

    fn position(&self, point: gpui::Point<gpui::Pixels>) -> Option<(f32, f32)> {
        let rect = self.video_rect?;
        if !self.allowed || !rect.contains(&point) { return None; }
        Some((f32::from(point.x - rect.origin.x) / f32::from(rect.size.width),
            f32::from(point.y - rect.origin.y) / f32::from(rect.size.height)))
    }

    fn release(&mut self, event: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.pressed) { return; }
        // Fuera del cuadro se suelta en el último punto válido.
        if let Some((x, y)) = self.position(event.position).or(self.pointer) {
            self.send(InputEvent::PointerTo { x, y });
        }
        self.pending_move = false;
        self.send(InputEvent::Button { button: PhoneButton::Left, down: false });
        cx.notify();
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
fn decode_loop(
    mut frames: tokio::sync::mpsc::Receiver<VideoFrame>,
    latest: Latest,
    control: tokio::sync::mpsc::UnboundedSender<VideoControl>,
    wake: futures::channel::mpsc::UnboundedSender<Result<(), String>>,
) {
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
    let (mut hardware, mut failures) = (Some(atic_capture::stream::HardwareDecoder::new()), 0);
    #[cfg(target_os = "macos")]
    let mut decoder = None;
    #[cfg(not(target_os = "macos"))]
    let Some(mut decoder) = software() else { return };
    // El último cuadro con SPS/PPS, por si hay que cambiar de decodificador a mitad.
    let mut config: Vec<u8> = Vec::new();
    while let Some(frame) = frames.blocking_recv() {
        if frame.flags & flags::FORMAT != 0 {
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
            window.resize(window_size(w, h));
        }
        let viewport = window.viewport_size();
        self.video_rect = self.shape.and_then(|(w, h)| video_rect(viewport, w, h));
        let mut bar = div().flex_none().h(px(TOP_H)).flex().items_center().text_size(px(11.))
            .text_color(gpui::white()).child(div().flex_1().child(chrome::drag(TOP_H)));
        // Un computador: solo mirar. Si ofreció más de una pantalla, un
        // botón por cada una (la marcada es la que se está viendo).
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
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::release))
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
                    .children(shown)
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                        window.focus(&view.focus, cx);
                        if let Some((x, y)) = view.position(event.position) {
                            view.pointer = Some((x, y)); view.pressed = true;
                            view.send(InputEvent::PointerTo { x, y });
                            view.send(InputEvent::Button { button: PhoneButton::Left, down: true });
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(|view, event: &gpui::MouseDownEvent, _, _| {
                        if view.position(event.position).is_some() { view.send(InputEvent::Key { key: PcKey::Escape }); }
                    }))
                    .on_mouse_down(gpui::MouseButton::Middle, cx.listener(|view, event: &gpui::MouseDownEvent, _, _| {
                        if view.position(event.position).is_some() { view.send(InputEvent::Key { key: PcKey::Home }); }
                    }))
                    .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                        if view.pressed {
                            if let Some(point) = view.position(event.position) {
                                view.pointer = Some(point); view.pending_move = true; cx.notify();
                            }
                        }
                    }))
                    .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, _, _| {
                        if let Some((x, y)) = view.position(event.position) {
                            view.send(InputEvent::PointerTo { x, y });
                            if view.scroll == (0., 0.) { view.scroll_at = Instant::now(); }
                            let delta = event.delta.pixel_delta(px(20.));
                            view.scroll.0 -= f32::from(delta.x); view.scroll.1 -= f32::from(delta.y);
                        }
                    }))
                    .when(self.pressed, |el| {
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
    fn separa_las_unidades_nal() {
        let bytes = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        let nals = split_annex_b(&bytes);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0, 0, 0, 1, 0x67, 1, 2]);
        assert_eq!(nals[2], &[0, 0, 0, 1, 0x65, 4, 5]);
    }
}

// --- La pantalla del PC en el celular --------------------------------------------------

/// Cuadros por segundo de la pantalla del PC, como mucho. Si capturar y codificar
/// tardan más, o la red no da, sale a lo que alcance.
const SHARE_FPS: f32 = 30.;
/// El bitrate de partida y el tope: la conexión lo baja según la red (`atic_sync::video`).
const SHARE_BITRATE: u32 = 4_000_000;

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

/// Mientras el celular mira una pantalla, sus toques caen sobre ella (`control::set_pointer_screen`);
/// al soltarse vuelven a la principal. Solo se arma para el celular: otro computador no toca.
struct PointerAim;

impl PointerAim {
    fn on(monitor: &atic_capture::MonitorInfo) -> Self {
        Self::aim(monitor);
        Self
    }

    fn aim(monitor: &atic_capture::MonitorInfo) {
        let b = &monitor.bounds;
        crate::platform::control::set_pointer_screen(Some((b.x, b.y, b.width, b.height)));
    }
}

impl Drop for PointerAim {
    fn drop(&mut self) {
        crate::platform::control::set_pointer_screen(None);
    }
}

/// Quien comparte la pantalla del PC con el celular
/// (`Desktop::on_screen_request`): sus toques caen sobre la pantalla compartida.
pub fn share(request: atic_sync::video::ScreenRequest) -> Result<atic_sync::video::ScreenSource, String> {
    share_screen(request, true)
}

/// Quien comparte la pantalla del PC con otro computador: solo mirar, sin
/// toques de este lado (el otro no puede usar este mouse ni este teclado).
pub fn share_with_computer(request: atic_sync::video::ScreenRequest) -> Result<atic_sync::video::ScreenSource, String> {
    share_screen(request, false)
}

/// La pantalla que pide quien mira (la principal si no pide ninguna), y puede
/// cambiar a otra mientras mira. Primero por el camino del sistema (captura y
/// codificador de hardware, `atic_capture::stream`); si no se puede,
/// capturada y codificada por software en su propio hilo. Con `aim`, los
/// toques de quien mira caen sobre la pantalla compartida (el celular).
fn share_screen(request: atic_sync::video::ScreenRequest, aim: bool) -> Result<atic_sync::video::ScreenSource, String> {
    let monitors = atic_capture::monitors::enumerate();
    let (index, monitor) = pick_screen(&monitors, request.monitor).ok_or("No se encontró la pantalla del PC.")?;
    let offered = (screen_list(&monitors), index as u32);
    match share_live(&monitor, &request, offered.clone(), aim) {
        Ok(source) => return Ok(source),
        Err(error) => tracing::info!(%error, "pantalla del PC por software"),
    }
    // Una primera captura dice si hay permiso (en macOS, Grabación de pantalla).
    if atic_capture::engine::capture_monitor_for_stream(&monitor).is_none() {
        return Err(t("pill.phoneScreen.noCapture").to_string());
    }
    let (frames_tx, frames) = tokio::sync::mpsc::channel(4);
    let (control, mut asked) = tokio::sync::mpsc::unbounded_channel();
    tracing::info!(equipo = %request.device_id, ancho = request.max_width, pantalla = index, "compartiendo la pantalla del PC");
    let mut monitor = monitor;
    std::thread::Builder::new()
        .name("atic-compartir-pantalla".into())
        .spawn(move || {
            let _aim = aim.then(|| PointerAim::on(&monitor));
            let mut encoder = atic_capture::h264::ScreenEncoder::new(request.max_width, SHARE_BITRATE, SHARE_FPS);
            let started = std::time::Instant::now();
            let period = Duration::from_secs_f32(1. / SHARE_FPS);
            let mut source = FrameSource::new(&monitor);
            loop {
                let tick = std::time::Instant::now();
                loop {
                    match asked.try_recv() {
                        Ok(VideoControl::RequestKeyframe) => encoder.request_keyframe(),
                        Ok(VideoControl::SetBitrate { bps }) => encoder.set_bitrate(bps),
                        Ok(VideoControl::SetMonitor { index }) => {
                            if let Some((_, next)) = pick_screen(&atic_capture::monitors::enumerate(), Some(index)) {
                                tracing::info!(pantalla = index, "se cambió de pantalla del PC");
                                if aim {
                                    PointerAim::aim(&next);
                                }
                                monitor = next;
                                source = FrameSource::new(&monitor);
                                // Si cambian las medidas, el codificador manda el FORMAT solo.
                                encoder.request_keyframe();
                            }
                        }
                        Ok(VideoControl::Stop) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                            tracing::info!("dejaron de mirar la pantalla del PC");
                            return;
                        }
                        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    }
                }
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
    Ok(atic_sync::video::ScreenSource { frames, control, max_bitrate: SHARE_BITRATE, monitors: offered.0, monitor: offered.1 })
}

/// De dónde salen los cuadros por software. En Windows, DXGI Desktop Duplication
/// (avisa cuando algo cambió y no pasa por GDI); si no se puede o se pierde, `BitBlt`.
/// En macOS, la captura a resolución nominal (un tercio de lo que cuesta la completa).
struct FrameSource {
    #[cfg(windows)]
    duplicator: Option<atic_capture::engine::dxgi::Duplicator>,
    /// El último cuadro: con la pantalla quieta, un keyframe pedido sale de él.
    last: Option<atic_capture::Frame>,
}

impl FrameSource {
    fn new(monitor: &atic_capture::MonitorInfo) -> Self {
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
        }
    }

    /// El cuadro a codificar: uno nuevo, o el último si no cambió nada pero hace falta
    /// un keyframe. `None`: nada que mandar.
    fn next(&mut self, monitor: &atic_capture::MonitorInfo, wait: Duration, need_key: bool) -> Option<&atic_capture::Frame> {
        match self.capture(monitor, wait) {
            Some(frame) => self.last = Some(frame),
            None if need_key => {}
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
        atic_capture::engine::capture_monitor_for_stream(monitor)
    }

    #[cfg(not(windows))]
    fn capture(&mut self, monitor: &atic_capture::MonitorInfo, _wait: Duration) -> Option<atic_capture::Frame> {
        atic_capture::engine::capture_monitor_for_stream(monitor)
    }
}

/// La pantalla del PC por el camino del sistema. Lo que pide quien mira lo atiende un
/// hilo que guarda el stream: soltarlo (al parar) detiene la captura. Con `aim`, los
/// toques de quien mira caen sobre la pantalla compartida.
fn share_live(
    monitor: &atic_capture::MonitorInfo,
    request: &atic_sync::video::ScreenRequest,
    offered: (Vec<atic_sync::video::ScreenInfo>, u32),
    aim: bool,
) -> Result<atic_sync::video::ScreenSource, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

    let (frames_tx, frames) = tokio::sync::mpsc::channel(4);
    let (control, mut asked) = tokio::sync::mpsc::unbounded_channel();
    // Un cuadro que no cupo rompe la cadena: se descarta hasta un keyframe, que pide el
    // hilo de los pedidos.
    let need_key = Arc::new(AtomicBool::new(false));
    let started = std::time::Instant::now();
    // Se arma de nuevo con cada pantalla: cada `ScreenStream` toma su salida y su aviso.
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
            atic_capture::stream::ScreenStream::start(monitor, max_width, SHARE_BITRATE, SHARE_FPS as u32, output, ready)
        }
    };
    let mut stream = start(monitor)?;
    tracing::info!(equipo = %request.device_id, medidas = ?stream.size(), "compartiendo la pantalla del PC (hardware)");
    let aimed = monitor.clone();
    std::thread::Builder::new()
        .name("atic-compartir-pantalla".into())
        .spawn(move || {
            let _aim = aim.then(|| PointerAim::on(&aimed));
            // Los cuadros salen solos (desde el sistema); aquí solo se atienden los pedidos.
            let _frames = frames_tx;
            // Un solo pedido por cada cuadro perdido.
            let mut asked_for_loss = false;
            loop {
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
                                if aim {
                                    PointerAim::aim(&next);
                                }
                                stream = new;
                            }
                            Err(error) => tracing::warn!(%error, pantalla = index, "no se pudo cambiar de pantalla"),
                        }
                    }
                    Ok(VideoControl::Stop) | Err(TryRecvError::Disconnected) => {
                        tracing::info!("dejaron de mirar la pantalla del PC");
                        return;
                    }
                    Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(atic_sync::video::ScreenSource { frames, control, max_bitrate: SHARE_BITRATE, monitors: offered.0, monitor: offered.1 })
}
