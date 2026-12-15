//! La cámara y el micrófono del celular en el PC: cuando el celular comparte
//! su cámara (`atic_sync::video`, `source: Camera`), se abre una ventana que
//! la muestra con sus controles; su micrófono (`atic_sync::audio`) queda
//! registrado como micrófono remoto (`remote:<id>`) para usarlo en Reuniones.
//!
//! El canal (`phone.rs`) deja cada video que llega en `INCOMING`; la pill lo
//! abre en su próximo cuadro (`take_incoming`, con la ventana a mano). La
//! ventana decodifica en su propio hilo con el mismo decodificador de la
//! pantalla del celular (`phone_screen::decode_loop`, por software: así el giro y el
//! espejo se aplican al cuadro, ver [`Pose`]) y pinta solo el último cuadro.
//!
//! Si llega micrófono sin cámara, no se abre ventana: el estado queda en el
//! tab de la pill (`tab_status`, vía `computers::tab_status`) y se detiene
//! desde Ajustes → Celular (`phone::stop_camera`). Cerrar la ventana corta
//! cámara y micrófono.
//!
//! `ATIC_CAMERA_TEST=<archivo.h264>` abre la ventana con un video de archivo
//! y un `CameraStateInfo` de ejemplo, como si llegara del celular.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use atic_capture::h264::Frame;
use atic_sync::audio::{AudioControl, AudioLink};
use atic_sync::video::{flags, VideoControl, VideoFormat, VideoFrame, VideoHello, VideoLink};
use atic_sync::{CameraResolution, CameraStateInfo, CameraStatus, Lens};
use futures::StreamExt;
use gpui::{div, img, prelude::*, px, size, App, Context, ObjectFit, RenderImage, SharedString, Window, WindowHandle};

use crate::i18n::{t, tf};
use crate::kit::chrome;
use crate::phone_screen::{Latest, Shown, Decoded};

/// Alto de la barra de arriba y de la de controles de abajo.
const TOP_H: f32 = 38.;
const CONTROLS_H: f32 = 48.;

/// El color del punto del tab cuando se está recibiendo (el mismo rojo de
/// «te están mirando» en `computers::TAB_RED`, que es privado).
const TAB_RED: u32 = 0xe8826a;

/// Los videos que llegaron y todavía no tienen ventana.
static INCOMING: Mutex<Vec<Incoming>> = Mutex::new(Vec::new());

/// Una cámara recién llegada, con el número de su sesión.
pub struct Incoming {
    session: u64,
    link: VideoLink,
}

/// El número de la próxima sesión de cámara: el cierre de una ventana vieja no
/// puede apagar la cámara nueva del mismo celular.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// Lo que se está recibiendo de cada celular, para el tab de la pill, para
/// silenciar el micrófono desde la ventana y para soltarlo al apagar.
struct Live {
    name: String,
    /// La sesión de cámara vigente, si llega alguna.
    camera: Option<u64>,
    mic: bool,
    mic_muted: bool,
    state: Option<CameraStateInfo>,
    audio_control: Option<tokio::sync::mpsc::UnboundedSender<AudioControl>>,
    mic_handle: Option<Arc<atic_audio::RemoteMic>>,
}

static LIVE: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Mutex::default);

fn with_live<R>(device: &str, name: Option<String>, f: impl FnOnce(&mut Live) -> R) -> R {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = live.entry(device.to_string()).or_insert_with(move || Live {
        name: name.unwrap_or_else(|| shown_name_of(device)),
        camera: None,
        mic: false,
        mic_muted: false,
        state: None,
        audio_control: None,
        mic_handle: None,
    });
    f(entry)
}

/// El nombre del celular para mostrar; sin nombre conocido, «tu celular».
fn shown_name_of(device: &str) -> String {
    crate::phone::device_name(device).unwrap_or_else(|| t("pill.phoneCamera.yourPhone").to_string())
}

/// Quita la entrada si ya no llega nada de ese celular.
fn prune(device: &str, live: &mut HashMap<String, Live>) {
    if live.get(device).is_some_and(|e| e.camera.is_none() && !e.mic && e.mic_handle.is_none()) {
        live.remove(device);
    }
}

/// Terminó esa sesión de cámara. `false` si ya no era la vigente: otra la
/// reemplazó y lo de ahora no es suyo.
fn end_camera(device: &str, session: u64) -> bool {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = live.get_mut(device) else { return false };
    if entry.camera != Some(session) {
        return false;
    }
    entry.camera = None;
    prune(device, &mut live);
    true
}

/// Quien recibe la cámara en el canal (`Desktop::on_camera`): lo deja para la pill.
pub fn accept(link: VideoLink) -> Result<(), String> {
    let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    crate::phone::camera_arrived(&link.device_id);
    with_live(&link.device_id, None, |e| {
        e.camera = Some(session);
        // Una sesión nueva no hereda el final de la anterior. Uno de «prendiendo»
        // o «en vivo» sí vale: viaja por otro canal y puede llegar antes que el video.
        if e.state.as_ref().is_some_and(|s| matches!(s.status, CameraStatus::Denied | CameraStatus::Stopped)) {
            e.state = None;
        }
    });
    INCOMING.lock().unwrap_or_else(|e| e.into_inner()).push(Incoming { session, link });
    Ok(())
}

/// Lo que llegó desde el último cuadro (la pill abre una ventana por cada uno).
pub fn take_incoming() -> Vec<Incoming> {
    std::mem::take(&mut *INCOMING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Anota el último estado de cámara/micrófono de un celular (lo manda
/// `DesktopEvent::CameraState`): la ventana lo lee por sondeo y el silencio
/// del micrófono se refleja en el remoto.
pub fn note_state(device: &str, state: CameraStateInfo) {
    let muted = state.mic_muted;
    with_live(device, None, |e| {
        e.state = Some(state);
        e.mic_muted = muted;
        if let Some(mic) = &e.mic_handle {
            mic.set_muted(muted);
        }
    });
}

fn state_for(device: &str) -> Option<CameraStateInfo> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).get(device).and_then(|e| e.state.clone())
}

/// Los celulares de los que se está recibiendo cámara y/o micrófono ahora.
pub fn live_devices() -> Vec<String> {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let mut ids: Vec<String> = live.iter().filter(|(_, e)| e.camera.is_some() || e.mic).map(|(id, _)| id.clone()).collect();
    ids.sort();
    ids
}

/// Recorta un nombre para que calce en el tab de la pill.
fn short_name(name: &str) -> String {
    if name.chars().count() <= 18 {
        name.to_string()
    } else {
        format!("{}…", name.chars().take(18).collect::<String>())
    }
}

/// Lo que muestra el tab de la pill (texto y color del punto): cámara primero,
/// micrófono después. Lo consume `computers::tab_status` en su lugar.
pub fn tab_status() -> Option<(String, u32)> {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries: Vec<&Live> = live.values().filter(|e| e.camera.is_some() || e.mic).collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let entry = entries.first()?;
    let name = short_name(&entry.name);
    if entry.camera.is_some() {
        Some((tf("pill.phoneCamera.tabCamera", &[("name", &name)]), TAB_RED))
    } else {
        Some((tf("pill.phoneCamera.tabMic", &[("name", &name)]), TAB_RED))
    }
}

/// Suelta el micrófono remoto de un celular: le manda `Stop`, deja de existir
/// en la lista de entradas y el tab se limpia. La tarea de paquetes termina
/// sola al cerrarse el canal.
pub fn release_mic(device: &str) {
    let (control, handle) = with_live(device, None, |e| {
        e.mic = false;
        e.mic_muted = false;
        (e.audio_control.take(), e.mic_handle.take())
    });
    if let Some(control) = control {
        let _ = control.send(AudioControl::Stop);
    }
    drop(handle);
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    prune(device, &mut live);
}

/// Suelta todos los micrófonos remotos (al apagar la opción en Ajustes).
pub fn release_mic_all() {
    for device in live_devices() {
        release_mic(&device);
    }
}

/// Al apagar la cámara en Ajustes, el estado guardado ya no vale.
pub fn clear_camera_state() {
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for entry in live.values_mut() {
        entry.state = None;
    }
}

/// Silencia o activa el micrófono de un celular: va por el canal de audio y
/// queda reflejado en el micrófono remoto (la pista recibe silencio).
pub fn set_mic_muted(device: &str, muted: bool) -> bool {
    with_live(device, None, |e| {
        e.mic_muted = muted;
        if let Some(mic) = &e.mic_handle {
            mic.set_muted(muted);
        }
        if let Some(control) = &e.audio_control {
            let _ = control.send(AudioControl::Mute { on: muted });
            return true;
        }
        false
    })
}

/// Quien recibe el audio del celular (`Desktop::on_audio`, ya en el runtime
/// del canal): registra el `RemoteMic` y pasa los paquetes hasta que el canal
/// se cierra. Al soltarlo, el micrófono desaparece de la lista de entradas.
pub async fn run_audio(link: AudioLink) {
    let AudioLink { device_id, packets, control, .. } = link;
    crate::phone::camera_arrived(&device_id);
    let name = shown_name_of(&device_id);
    let mic_name = tf("pill.phoneCamera.micName", &[("name", &name)]);
    let mic = Arc::new(atic_audio::remote::register(&device_id, &mic_name));
    with_live(&device_id, Some(name), |e| {
        e.mic = true;
        e.mic_muted = false;
        e.audio_control = Some(control);
        e.mic_handle = Some(mic.clone());
    });
    let mut packets = packets;
    while let Some(packet) = packets.recv().await {
        mic.push(packet.seq, packet.pts_us, &packet.data);
    }
    // El canal se cerró: este micrófono ya no es el vigente (otro lo pudo
    // reemplazar), así que solo se limpia si sigue siendo el nuestro.
    with_live(&device_id, None, |e| {
        if e.mic_handle.as_ref().is_some_and(|h| Arc::ptr_eq(h, &mic)) {
            e.mic = false;
            e.audio_control = None;
            e.mic_handle = None;
        }
    });
    drop(mic);
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    prune(&device_id, &mut live);
}

/// Cierra las ventanas de cámara de un celular (al detener desde Ajustes).
pub fn close_camera_windows_for(device: &str, cx: &mut App) {
    let handles: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneCamera>()).collect();
    for handle in handles {
        let _ = handle.update(cx, |view, window, _| {
            if view.device_id == device {
                window.remove_window();
            }
        });
    }
}

/// Cierra todas las ventanas de cámara (al apagar la opción en Ajustes).
pub fn close_camera_windows(cx: &mut App) {
    let handles: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<PhoneCamera>()).collect();
    for handle in handles {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Con `ATIC_CAMERA_TEST`, un video de archivo como si llegara del celular, con
/// un estado de ejemplo que ofrece todo (para revisar la ventana sin celular).
pub fn test_link() -> Option<VideoLink> {
    let path = std::env::var_os("ATIC_CAMERA_TEST")?;
    let bytes = std::fs::read(path).ok()?;
    let (tx, frames) = tokio::sync::mpsc::channel(4);
    let (control, _) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        // Las unidades NAL de a una, a 30 cuadros por segundo, en bucle.
        loop {
            let mut pts = 0u64;
            for nal in crate::phone_screen::split_annex_b(&bytes) {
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
    let hello = VideoHello {
        source: atic_sync::video::VideoSource::Camera,
        direction: atic_sync::video::VideoDirection::Send,
        codec: "h264".into(),
        width: 720,
        height: 1280,
        rotation: 0,
        monitor: None,
    };
    let link = VideoLink { device_id: "prueba".into(), hello, frames, control };
    with_live("prueba", Some("Celular de prueba".into()), |_| ());
    Some(link)
}

/// El estado de ejemplo de `ATIC_CAMERA_TEST`: ofrece todo, frontal activa.
fn example_state() -> CameraStateInfo {
    CameraStateInfo {
        status: CameraStatus::Live,
        lenses: vec![Lens::Front, Lens::Back],
        lens: Some(Lens::Front),
        torch_available: true,
        torch_on: false,
        zoom_min: 1.0,
        zoom_max: 4.0,
        zoom: 1.0,
        resolutions: vec![
            CameraResolution { height: 360, fps: 30 },
            CameraResolution { height: 720, fps: 30 },
            CameraResolution { height: 1080, fps: 30 },
        ],
        resolution: Some(CameraResolution { height: 720, fps: 30 }),
        mic_active: true,
        mic_muted: false,
    }
}

/// Abre la ventana de una cámara que llegó.
pub fn open_window(incoming: Incoming, cx: &mut App) -> anyhow::Result<WindowHandle<PhoneCamera>> {
    let Incoming { session, link } = incoming;
    // Una cámara por celular: la ventana de la sesión anterior (quizá ya cortada) sobra.
    close_camera_windows_for(&link.device_id, cx);
    let (w, h) = if link.hello.rotation % 180 == 90 {
        (link.hello.height, link.hello.width)
    } else {
        (link.hello.width, link.hello.height)
    };
    let mut shape = crate::phone_screen::window_size(w, h);
    shape.height += px(CONTROLS_H);
    let options = gpui::WindowOptions {
        titlebar: Some(chrome::titlebar(t("pill.phoneCamera.title"), TOP_H)),
        window_min_size: Some(size(px(260.), px(340.))),
        window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(None, shape, cx))),
        focus: true,
        show: true,
        kind: gpui::WindowKind::Normal,
        inactive_frame_interval: None,
        ..Default::default()
    };
    let handle = cx.open_window_sync(options, |window, cx| {
        chrome::setup(window);
        cx.new(|cx| PhoneCamera::new(session, link, cx))
    })?;
    let _ = handle.update(cx, |_, window, _| crate::win::bring_to_front(window));
    Ok(handle)
}

/// Lo que la ventana ofrece según el último estado: lo que el celular no
/// ofrece, no se muestra.
struct Controles {
    lenses: Vec<Lens>,
    torch: bool,
    zoom: Option<(f32, f32, f32)>,
    resolutions: Vec<CameraResolution>,
    mute: bool,
}

fn controles_visibles(state: &CameraStateInfo) -> Controles {
    let mut lenses: Vec<Lens> = Vec::new();
    for lens in &state.lenses {
        if !lenses.contains(lens) {
            lenses.push(*lens);
        }
    }
    let mut resolutions: Vec<CameraResolution> = Vec::new();
    for res in &state.resolutions {
        if !resolutions.contains(res) {
            resolutions.push(*res);
        }
    }
    let zoom = (state.zoom_max > state.zoom_min && state.zoom_max > 0.0)
        .then(|| {
            let current = if state.zoom > 0.0 { state.zoom.clamp(state.zoom_min, state.zoom_max) } else { state.zoom_min };
            (state.zoom_min, state.zoom_max, current)
        });
    Controles { lenses, torch: state.torch_available, zoom, resolutions, mute: state.mic_active }
}

/// El espejo es solo local: prendido por defecto con la frontal, hasta que
/// quien mira lo cambia.
fn espejo_efectivo(choice: Option<bool>, lens: Option<Lens>) -> bool {
    choice.unwrap_or(lens == Some(Lens::Front))
}

/// Cada cuánto sale un zoom pedido, como mucho (~10 por segundo).
const ZOOM_EVERY: Duration = Duration::from_millis(100);

/// El freno del zoom: manda a lo más uno por `ZOOM_EVERY` y guarda el último
/// pedido para mandarlo cuando toca (siempre el último valor).
#[derive(Default)]
struct ZoomGate {
    last_sent: Option<Instant>,
    pending: Option<f32>,
}

impl ZoomGate {
    /// Ofrece un zoom nuevo: `Some` si sale ahora, `None` si queda en espera.
    fn offer(&mut self, value: f32, now: Instant) -> Option<f32> {
        match self.last_sent {
            None => {
                self.last_sent = Some(now);
                self.pending = None;
                Some(value)
            }
            Some(at) if now.duration_since(at) >= ZOOM_EVERY => {
                self.last_sent = Some(now);
                self.pending = None;
                Some(value)
            }
            Some(_) => {
                self.pending = Some(value);
                None
            }
        }
    }

    /// El zoom en espera, si ya tocó mandarlo.
    fn take_pending(&mut self, now: Instant) -> Option<f32> {
        let pending = self.pending?;
        match self.last_sent {
            Some(at) if now.duration_since(at) < ZOOM_EVERY => None,
            _ => {
                self.last_sent = Some(now);
                self.pending = None;
                Some(pending)
            }
        }
    }
}

/// Cómo hay que poner cada cuadro para verlo derecho. El celular manda la imagen como sale
/// del sensor y dice cuánto girarla (`VideoHello::rotation` y los cuadros `FORMAT`, al girar
/// el celular); el espejo es de quien mira. Lo aplica el hilo que decodifica.
pub(crate) struct Pose {
    /// Grados en el sentido del reloj: 0, 90, 180 o 270.
    rotation: AtomicU32,
    mirror: AtomicBool,
}

impl Pose {
    fn new(rotation: u32) -> Self {
        Self { rotation: AtomicU32::new(rotation), mirror: AtomicBool::new(false) }
    }

    /// Un cuadro `FORMAT`: el JSON del tamaño y el giro nuevos.
    pub(crate) fn note_format(&self, data: &[u8]) {
        if let Ok(format) = serde_json::from_slice::<VideoFormat>(data) {
            self.rotation.store(format.rotation, Ordering::Relaxed);
        }
    }

    pub(crate) fn apply(&self, frame: Frame) -> Frame {
        enderezar(frame, self.rotation.load(Ordering::Relaxed), self.mirror.load(Ordering::Relaxed))
    }
}

/// Gira `rotation` grados en el sentido del reloj y, ya derecho, espeja en horizontal. Un
/// giro que no es de 90 en 90 se ignora.
fn enderezar(frame: Frame, rotation: u32, mirror: bool) -> Frame {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let quarter = if rotation % 90 == 0 { (rotation / 90) % 4 } else { 0 };
    if (quarter == 0 && !mirror) || w == 0 || h == 0 || frame.bgra.len() != w * h * 4 {
        return frame;
    }
    let (out_w, out_h) = if quarter % 2 == 1 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; frame.bgra.len()];
    for (y, row) in out.chunks_exact_mut(out_w * 4).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let x = if mirror { out_w - 1 - x } else { x };
            let (sx, sy) = match quarter {
                0 => (x, y),
                1 => (y, out_w - 1 - x),
                2 => (out_w - 1 - x, out_h - 1 - y),
                _ => (out_h - 1 - y, x),
            };
            let at = (sy * w + sx) * 4;
            pixel.copy_from_slice(&frame.bgra[at..at + 4]);
        }
    }
    Frame { width: out_w as u32, height: out_h as u32, bgra: out }
}

/// La ventana de la cámara del celular.
pub struct PhoneCamera {
    session: u64,
    pose: Arc<Pose>,
    device_id: String,
    name: String,
    control: tokio::sync::mpsc::UnboundedSender<VideoControl>,
    image: Option<Shown>,
    retired: Vec<Arc<RenderImage>>,
    shape: Option<(u32, u32)>,
    reshape: bool,
    /// El último estado que se leyó del celular.
    state: Option<CameraStateInfo>,
    /// Lo pedido que todavía no vuelve en el estado (se limpia al llegar).
    lens_local: Option<Lens>,
    torch_local: Option<bool>,
    resolution_local: Option<CameraResolution>,
    mute_local: Option<bool>,
    zoom_local: Option<f32>,
    zoom_gate: ZoomGate,
    mirror: Option<bool>,
    /// El motivo cuando se cortó, a la vista hasta cerrar.
    ended: Option<SharedString>,
    stopped: bool,
    /// Ya llegó imagen o el estado dijo que transmite: un «detenido» después
    /// de eso sí es un corte; antes, todavía no empezó.
    saw_live: bool,
}

impl PhoneCamera {
    fn new(session: u64, link: VideoLink, cx: &mut Context<Self>) -> Self {
        let VideoLink { device_id, hello, frames, control } = link;
        let pose = Arc::new(Pose::new(hello.rotation));
        let thread_pose = pose.clone();
        let name = with_live(&device_id, None, |e| e.name.clone());
        let initial_state = (device_id == "prueba").then(|| {
            let state = example_state();
            note_state(&device_id, state.clone());
            state
        });
        let latest: Latest = Arc::default();
        let (wake, mut woken) = futures::channel::mpsc::unbounded::<Result<(), String>>();
        let thread_latest = latest.clone();
        let thread_control = control.clone();
        std::thread::Builder::new()
            .name("atic-camara-celular".into())
            .spawn(move || crate::phone_screen::decode_loop(frames, thread_latest, thread_control, wake, Some(thread_pose)))
            .ok();
        let wake_device = device_id.clone();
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
                        Err(reason) => view.ended = Some(reason.into()),
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
            end_camera(&wake_device, session);
            let _ = this.update(cx, |view, cx| {
                if view.ended.is_none() {
                    view.ended = Some(t("pill.phoneCamera.ended").into());
                }
                cx.notify();
            });
        })
        .detach();
        // El estado del celular (controles, zoom en espera, motivos) se mira
        // por sondeo, pero solo se avisa si algo cambió de verdad.
        let poll_device = device_id.clone();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let alive = this.update(cx, |view, cx| {
                let mut changed = false;
                let next = state_for(&poll_device);
                if next != view.state {
                    let reason = next.as_ref().and_then(|state| match state.status {
                        CameraStatus::Denied => Some(t("pill.phoneCamera.denied").into()),
                        CameraStatus::Stopped if view.saw_live => Some(t("pill.phoneCamera.ended").into()),
                        _ => None,
                    });
                    if next.as_ref().is_some_and(|s| matches!(s.status, CameraStatus::Starting | CameraStatus::Live)) {
                        view.saw_live = true;
                    }
                    view.state = next;
                    view.clear_locals_from_state();
                    if view.ended.is_none() {
                        view.ended = reason;
                    }
                    changed = true;
                }
                if let Some(ratio) = view.zoom_gate.take_pending(Instant::now()) {
                    let _ = view.control.send(VideoControl::SetZoom { ratio });
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
        Self {
            session,
            pose,
            device_id,
            name,
            control,
            image: None,
            retired: Vec::new(),
            shape: None,
            reshape: false,
            state: initial_state,
            lens_local: None,
            torch_local: None,
            resolution_local: None,
            mute_local: None,
            zoom_local: None,
            zoom_gate: ZoomGate::default(),
            mirror: None,
            ended: None,
            stopped: false,
            saw_live: false,
        }
    }

    /// Lo pedido localmente que el estado ya confirmó se olvida (manda el estado).
    fn clear_locals_from_state(&mut self) {
        let Some(state) = &self.state else { return };
        if self.lens_local == state.lens {
            self.lens_local = None;
        }
        if self.torch_local == Some(state.torch_on) {
            self.torch_local = None;
        }
        if self.resolution_local == state.resolution {
            self.resolution_local = None;
        }
        if self.mute_local == Some(state.mic_muted) {
            self.mute_local = None;
        }
        if let Some(local) = self.zoom_local {
            if state.zoom > 0.0 && (local - state.zoom).abs() < 0.001 {
                self.zoom_local = None;
            }
        }
    }

    fn espejo(&self) -> bool {
        espejo_efectivo(self.mirror, self.state.as_ref().and_then(|s| s.lens))
    }

    fn show(&mut self, frame: Decoded) {
        self.saw_live = true;
        // La frontal nace espejada y su lente se sabe con el estado: vale desde el próximo cuadro.
        self.pose.mirror.store(self.espejo(), Ordering::Relaxed);
        let shape = match &frame {
            Decoded::Image(frame) => (frame.width, frame.height),
            #[cfg(target_os = "macos")]
            Decoded::Surface(frame) => (frame.width(), frame.height()),
        };
        if self.shape.is_some_and(|old| old != shape) {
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

    /// Pide un zoom: sale ya si toca, o queda como el último en espera.
    fn queue_zoom(&mut self, value: f32, cx: &mut Context<Self>) {
        let clamped = match &self.state {
            Some(state) if state.zoom_max > state.zoom_min => value.clamp(state.zoom_min, state.zoom_max),
            _ => value,
        };
        self.zoom_local = Some(clamped);
        if let Some(ratio) = self.zoom_gate.offer(clamped, Instant::now()) {
            let _ = self.control.send(VideoControl::SetZoom { ratio });
        }
        cx.notify();
    }

    /// Detener: corta cámara y micrófono en el celular y cierra la ventana.
    fn stop_and_close(&mut self, window: &mut Window, _: &mut Context<Self>) {
        self.stop();
        window.remove_window();
    }
}

impl PhoneCamera {
    /// Corta esta cámara y, si sigue siendo la vigente del celular, también su
    /// micrófono. Una ventana vieja solo corta lo suyo.
    fn stop(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        let _ = self.control.send(VideoControl::Stop);
        let replaced = LIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.device_id)
            .is_some_and(|e| e.camera.is_some_and(|now| now != self.session));
        end_camera(&self.device_id, self.session);
        if !replaced {
            crate::phone::stop_camera(&self.device_id);
        }
    }
}

impl Drop for PhoneCamera {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Render for PhoneCamera {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m3_scope = crate::theme::scope_m3(cx);
        let scheme = gpui_m3::Theme::of(cx).clone();
        for old in self.retired.drain(..) {
            let _ = window.drop_image(old);
        }
        if let (true, Some((w, h))) = (std::mem::take(&mut self.reshape), self.shape) {
            let mut shape = crate::phone_screen::window_size(w, h);
            shape.height += px(CONTROLS_H);
            window.resize(shape);
        }
        let shown: Option<gpui::AnyElement> = match &self.image {
            Some(Shown::Image(image)) => Some(img(image.clone()).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element()),
            #[cfg(target_os = "macos")]
            Some(Shown::Surface(frame)) => Some(gpui::surface(crate::platform::video_surface(&frame.0)).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain).into_any_element()),
            None => None,
        };

        // Arriba, siempre visible: que se está recibiendo la cámara de quién.
        let top = div()
            .flex_none()
            .h(px(TOP_H))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .bg(scheme.surface_container_low)
            .child(chrome::drag(TOP_H))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(24.))
                    .px(px(10.))
                    .rounded_full()
                    .bg(scheme.error_container)
                    .text_color(scheme.on_error_container)
                    .child(div().size(px(8.)).rounded_full().bg(scheme.error))
                    .child(div().child(tf("pill.phoneCamera.receiving", &[("name", &self.name)]))),
            );

        let video = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .bg(gpui::black())
            .children(shown)
            .when(self.image.is_none() || self.ended.is_some(), |el| {
                let text: SharedString = self
                    .ended
                    .clone()
                    .unwrap_or_else(|| t("pill.phoneScreen.waiting").into());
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
                        // Sobre el video (negro siempre): blanco fijo, legible
                        // en tema claro y oscuro.
                        .text_color(gpui::white())
                        // Cortada, el último cuadro queda detrás: se oscurece para que se lea.
                        .bg(gpui::black().opacity(0.6))
                        .child(text),
                )
            });

        // Abajo, los controles que el estado ofrece. La entrada es un fundido
        // M3 sin rebote (resorte de efectos lento, ~600 ms al asentarse).
        let fade = gpui_m3::motion::entrance("phone-camera-controls", gpui_m3::Spring::EFFECTS_SLOW, 0.0, window, cx).clamp(0.0, 1.0);
        let mut bar = div()
            .flex_none()
            .min_h(px(CONTROLS_H))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .bg(scheme.surface_container_low)
            .opacity(fade);
        if self.ended.is_none() {
            if let Some(state) = self.state.clone() {
                let controles = controles_visibles(&state);
                let lens_now = self.lens_local.or(state.lens);
                for (i, lens) in controles.lenses.iter().enumerate() {
                    let lens = *lens;
                    let label = match lens {
                        Lens::Front => t("pill.phoneCamera.lensFront"),
                        Lens::Back => t("pill.phoneCamera.lensBack"),
                    };
                    bar = bar.child(
                        gpui_m3::Button::new(("phone-camera-lens", i), label)
                            .selected(lens_now == Some(lens))
                            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
                                view.lens_local = Some(lens);
                                let _ = view.control.send(VideoControl::SetLens { front: lens == Lens::Front });
                                cx.notify();
                            })),
                    );
                }
                if controles.torch {
                    let on = self.torch_local.unwrap_or(state.torch_on);
                    let torch_now = state.torch_on;
                    bar = bar.child(
                        gpui_m3::Button::new("phone-camera-torch", t("pill.phoneCamera.torch"))
                            .selected(on)
                            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
                                let next = !view.torch_local.unwrap_or(torch_now);
                                view.torch_local = Some(next);
                                let _ = view.control.send(VideoControl::SetTorch { on: next });
                                cx.notify();
                            })),
                    );
                }
                if let Some((min, max, current)) = controles.zoom {
                    let value = self.zoom_local.unwrap_or(current);
                    let view_entity = cx.entity().downgrade();
                    bar = bar.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().text_color(scheme.on_surface_variant).child(t("pill.phoneCamera.zoom")))
                            .child(
                                gpui_m3::Slider::new("phone-camera-zoom", value, min..=max)
                                    .width(px(150.))
                                    .value_indicator(true)
                                    .format(|v: f32| format!("{v:.1}×"))
                                    .on_change(move |value, _, cx| {
                                        let _ = view_entity.update(cx, |view, cx| view.queue_zoom(value, cx));
                                    }),
                            )
                            .child(div().text_color(scheme.on_surface).child(format!("{value:.1}×"))),
                    );
                }
                let res_now = self.resolution_local.or(state.resolution);
                for (i, res) in controles.resolutions.iter().enumerate() {
                    let res = *res;
                    bar = bar.child(
                        gpui_m3::Button::new(("phone-camera-res", i), format!("{}p{}", res.height, res.fps))
                            .selected(res_now == Some(res))
                            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
                                view.resolution_local = Some(res);
                                let _ = view.control.send(VideoControl::SetSize { height: res.height, fps: res.fps });
                                cx.notify();
                            })),
                    );
                }
                if controles.mute {
                    let muted = self.mute_local.unwrap_or(state.mic_muted);
                    let label = if muted { "pill.phoneCamera.muteOff" } else { "pill.phoneCamera.muteOn" };
                    let device = self.device_id.clone();
                    bar = bar.child(
                        gpui_m3::Button::new("phone-camera-mute", t(label))
                            .selected(muted)
                            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
                                let next = !view.mute_local.unwrap_or(state.mic_muted);
                                view.mute_local = Some(next);
                                set_mic_muted(&device, next);
                                cx.notify();
                            })),
                    );
                }
            }
            let mirror_on = self.espejo();
            bar = bar.child(
                gpui_m3::Button::new("phone-camera-mirror", t("pill.phoneCamera.mirror"))
                    .selected(mirror_on)
                    .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
                        view.mirror = Some(!view.espejo());
                        cx.notify();
                    })),
            );
        }
        bar = bar.child(
            gpui_m3::Button::new("phone-camera-stop", t("pill.phoneCamera.stop"))
                .tonal()
                .on_click(cx.listener(|view, _: &gpui::ClickEvent, window, cx| view.stop_and_close(window, cx))),
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(gpui::black())
            .child(top)
            .child(video)
            .child(bar)
            .children(m3_scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> CameraStateInfo {
        CameraStateInfo {
            status: CameraStatus::Live,
            lenses: vec![Lens::Front, Lens::Back, Lens::Front],
            lens: Some(Lens::Front),
            torch_available: true,
            torch_on: false,
            zoom_min: 1.0,
            zoom_max: 4.0,
            zoom: 2.0,
            resolutions: vec![
                CameraResolution { height: 720, fps: 30 },
                CameraResolution { height: 720, fps: 30 },
                CameraResolution { height: 1080, fps: 30 },
            ],
            resolution: Some(CameraResolution { height: 720, fps: 30 }),
            mic_active: true,
            mic_muted: false,
        }
    }

    #[test]
    fn los_controles_salen_solo_de_lo_que_ofrece_el_estado() {
        let c = controles_visibles(&state());
        assert_eq!(c.lenses, vec![Lens::Front, Lens::Back], "sin lentes repetidos");
        assert!(c.torch && c.mute);
        assert_eq!(c.zoom, Some((1.0, 4.0, 2.0)));
        assert_eq!(c.resolutions.len(), 2, "sin resoluciones repetidas");

        // Un celular que no sabe nada no ofrece nada.
        let bare = controles_visibles(&CameraStateInfo::default());
        assert!(bare.lenses.is_empty() && !bare.torch && bare.zoom.is_none() && bare.resolutions.is_empty() && !bare.mute);

        // Zoom desconocido (0) parte del mínimo; fuera de rango se recorta.
        let mut unknown = state();
        unknown.zoom = 0.0;
        assert_eq!(controles_visibles(&unknown).zoom, Some((1.0, 4.0, 1.0)));
        unknown.zoom = 99.0;
        assert_eq!(controles_visibles(&unknown).zoom, Some((1.0, 4.0, 4.0)));
    }

    #[test]
    fn el_final_de_una_sesion_vieja_no_toca_a_la_nueva() {
        let device = "sesiones-de-prueba";
        with_live(device, Some("Celular".into()), |e| e.camera = Some(8));
        assert!(!end_camera(device, 7), "la 7 ya no es la vigente");
        assert!(live_devices().contains(&device.to_string()));
        assert!(end_camera(device, 8));
        assert!(!live_devices().contains(&device.to_string()));
        assert!(!end_camera(device, 8), "ya no está");
    }

    #[test]
    fn el_espejo_nace_prendido_con_la_frontal() {
        assert!(espejo_efectivo(None, Some(Lens::Front)));
        assert!(!espejo_efectivo(None, Some(Lens::Back)));
        assert!(!espejo_efectivo(None, None));
        // Lo que eligió quien mira manda sobre el lente.
        assert!(!espejo_efectivo(Some(false), Some(Lens::Front)));
        assert!(espejo_efectivo(Some(true), Some(Lens::Back)));
    }

    #[test]
    fn el_zoom_sale_a_lo_mas_diez_por_segundo_y_siempre_el_ultimo() {
        let t0 = Instant::now();
        let mut gate = ZoomGate::default();
        // El primero sale al tiro.
        assert_eq!(gate.offer(1.5, t0), Some(1.5));
        // Los siguientes dentro del plazo quedan en espera, y manda el último.
        assert_eq!(gate.offer(2.0, t0 + Duration::from_millis(10)), None);
        assert_eq!(gate.offer(2.5, t0 + Duration::from_millis(50)), None);
        assert_eq!(gate.take_pending(t0 + Duration::from_millis(99)), None);
        assert_eq!(gate.take_pending(t0 + Duration::from_millis(100)), Some(2.5));
        assert_eq!(gate.take_pending(t0 + Duration::from_millis(500)), None, "ya salió; no se repite");
        // Pasado el plazo, un pedido nuevo sale al tiro.
        assert_eq!(gate.offer(3.0, t0 + Duration::from_millis(250)), Some(3.0));
    }

    /// Un cuadro de un byte por píxel (repetido en sus cuatro canales), para ver el orden.
    fn cuadro(width: u32, height: u32, pixels: &[u8]) -> Frame {
        Frame { width, height, bgra: pixels.iter().flat_map(|p| [*p; 4]).collect() }
    }

    fn visto(frame: &Frame) -> (u32, u32, Vec<u8>) {
        (frame.width, frame.height, frame.bgra.chunks_exact(4).map(|p| p[0]).collect())
    }

    #[test]
    fn el_cuadro_se_endereza_en_el_sentido_del_reloj() {
        // 1 2 3
        // 4 5 6
        let f = || cuadro(3, 2, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(visto(&enderezar(f(), 0, false)), (3, 2, vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(visto(&enderezar(f(), 90, false)), (2, 3, vec![4, 1, 5, 2, 6, 3]));
        assert_eq!(visto(&enderezar(f(), 180, false)), (3, 2, vec![6, 5, 4, 3, 2, 1]));
        assert_eq!(visto(&enderezar(f(), 270, false)), (2, 3, vec![3, 6, 2, 5, 1, 4]));
        // El espejo va sobre lo ya derecho.
        assert_eq!(visto(&enderezar(f(), 0, true)), (3, 2, vec![3, 2, 1, 6, 5, 4]));
        assert_eq!(visto(&enderezar(f(), 90, true)), (2, 3, vec![1, 4, 2, 5, 3, 6]));
        // Un giro raro o un cuadro que no calza quedan como llegaron.
        assert_eq!(visto(&enderezar(f(), 45, false)).2, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(enderezar(Frame { width: 9, height: 9, bgra: vec![0; 4] }, 90, true).bgra.len(), 4);
    }

    #[test]
    fn el_giro_cambia_con_el_cuadro_de_formato() {
        let pose = Pose::new(90);
        pose.note_format(br#"{"width":1280,"height":720,"rotation":180}"#);
        assert_eq!(visto(&pose.apply(cuadro(2, 1, &[1, 2]))).2, vec![2, 1]);
        pose.note_format(b"no es json");
        assert_eq!(pose.rotation.load(Ordering::Relaxed), 180);
    }
}
