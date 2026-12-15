//! El momento del cruce (Fase 1 de `docs/PLAN_CONTROL_DISPOSITIVOS.md`): el
//! cursor pasa de un equipo a otro como una gota de agua.
//!
//! - **Sale de este equipo:** cae una gota en el borde, en el punto exacto del
//!   cruce. El agua se abulta una sola vez y salen ondas hacia adentro
//!   mientras una ola viaja por el borde.
//! - **Entra a este equipo:** algo sale del agua hacia la pantalla en un solo
//!   arco que se asienta, sin rebotes marcados; en los toques sale una onda
//!   más chica. El cruce entero dura ~620 ms en dos tramos (viaje y
//!   asentamiento) con la curva *emphasized decelerate* de M3.
//! - **El cursor de otro se acerca al borde de este equipo:** una franja de
//!   luz en el borde, centrada donde viene, que se enciende según qué tan
//!   cerca está y se apaga con un fundido de ~300 ms.
//! - **Mientras lo controlan desde otro equipo:** un marco semitransparente
//!   de unos 8 px con el color del equipo, quieto (no pide cuadros en reposo).
//! - **Mientras otro mira esta pantalla (o la controla):** un brillo suave
//!   en todo el borde con el color de error, quieto tras un fundido de
//!   ~620 ms. Es un aviso de privacidad: siempre visible, aunque el efecto
//!   del cruce esté apagado.
//!
//! Todo es semitransparente y vive en ventanas `PopUp` transparentes, con los
//! clics pasantes y sin foco. El punto del cruce llega de kvm (`Event::Crossed`)
//! como lado y altura sobre el conjunto de pantallas.
//!
//! **Dos clases de ventana, por costo.** El efecto del cruce (gota, ondas, ola)
//! se anima a la frecuencia de la pantalla (144 Hz en algunas), y componer una
//! ventana transparente del tamaño de la pantalla a esa frecuencia gasta mucho:
//! por eso vive en una ventana chica, solo la franja del borde donde cruzó el
//! cursor (`SplashView`), que se abre con el cruce y se cierra sola al terminar.
//! El marco de control sí es de pantalla completa (`FrameView`), pero está quieto:
//! solo se anima los ~300 ms de su fundido, y se cierra cuando ya no hace falta.
//!
//! El progreso sale del tiempo desde el cruce, no de lo último dibujado: abrir
//! la ventana a mitad del efecto lo muestra en su punto. Con movimiento
//! reducido no hay gota, ni ondas, ni franja del borde (quedan los marcos).
//!
//! Para medirlo: `PILL_FPS=1` imprime, al terminar cada efecto, un informe del
//! radar (`Radar`): cuadros, ritmo, el peor tirón y cuánto tarda armar cada
//! cuadro. `PILL_CROSS_DEMO=1` repite un cruce de salida y otro de entrada cada
//! 9 s sin necesitar el otro equipo.
//!
//! Los números que más se afinan se pueden mover sin compilar con
//! `numbers."cross.*"` en `tweaks.json` (las claves están en `paint_splash` y
//! `paint_frame`). `cross.fps` limita los cuadros por segundo del efecto (0, sin
//! límite: sigue a la pantalla).

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use atic_kvm::Side;
use gpui::{
    div, point, prelude::*, px, size, AnyElement, App, Bounds, Context, Div, Hsla, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use crate::anim::{cubic_bezier, ease_smooth_out, segment};
use crate::computers::{self, Crossed};
use crate::tweak::num;

/// Cada tramo del fundido del marco, en ms.
pub const CROSS_FADE_MS: f32 = 310.0;
/// El fundido del brillo de «te están mirando», en ms (~620 ms, el ritmo de
/// dos tramos de la pill).
pub const WATCH_FADE_MS: f32 = 620.0;
/// Cuánto dura el efecto del cruce, en segundos: ~620 ms en dos tramos.
pub const SPLASH_SECS: f32 = 0.62;
/// El primer tramo del cruce (el viaje), en segundos: la gota cae / lo que
/// sale del agua llega. El segundo tramo es el asentamiento.
const SPLASH_TRAVEL_SECS: f32 = 0.31;
/// La franja que avisa el acercamiento: cuánto se apaga después de que el
/// cursor deja de acercarse (ms) y cada cuánto se redibuja mientras tanto.
const APPROACH_FADE_MS: f32 = 300.0;
const APPROACH_STALE_SECS: f32 = 0.5;
const APPROACH_FPS: f32 = 30.0;
/// La ventana chica del efecto: cuánto entra desde el borde y hasta dónde llega a
/// cada lado del cruce (px). Cabe la ola, las ondas y los rebotes.
const SPLASH_DEPTH: f32 = 360.0;
const SPLASH_SPAN: f32 = 480.0;

/// Lo que dura cada onda que sale del punto del cruce.
const RIPPLE_SECS: f32 = 0.34;
/// Cuántas columnas dibujan la ola que viaja por el borde, y hasta dónde llega
/// (en px a cada lado del cruce).
const WAVE_COLUMNS: usize = 44;
const WAVE_SPAN: f32 = 420.0;
/// El largo de onda de la ola, su alcance y su velocidad (ciclos por segundo).
const WAVE_LENGTH: f32 = 130.0;
const WAVE_REACH: f32 = 210.0;
const WAVE_FREQ: f32 = 2.2;
/// Los toques con el agua al llegar lo que sale de ella, y el tamaño relativo
/// de la onda de cada uno: el del aterrizaje y uno más chico al asentarse.
const BALL_RIPPLES: [(f32, f32); 2] = [(0.20, 1.0), (0.32, 0.6)];
/// Las ondas de la gota que cae: cuándo sale cada una y su tamaño relativo.
const DROP_RIPPLES: [(f32, f32); 3] = [(0.08, 1.0), (0.18, 0.8), (0.28, 0.6)];

/// Un rectángulo en px, para ubicar una pantalla dentro del conjunto.
/// (`file_fly.rs` lo reutiliza para la ventana del vuelo.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

/// El efecto del último cruce.
#[derive(Clone, Copy, Debug)]
struct Splash {
    arrival: bool,
    side: Side,
    mac: bool,
    since: Instant,
}

/// El marco de este equipo: quién lo controla con el mouse, o quién lo está
/// mirando. Uno solo a la vez por pantalla (el de mirar manda: es el aviso
/// de privacidad).
#[derive(Clone, Copy, Debug, PartialEq)]
enum FrameKind {
    /// Otro equipo usa el mouse y el teclado de este (con su color).
    Controlled { mac: bool },
    /// Otro equipo está viendo esta pantalla (o controlándola).
    Watched,
}

impl FrameKind {
    /// Cuánto tarda su fundido de entrada y salida, en ms.
    fn fade_ms(self) -> f32 {
        match self {
            FrameKind::Controlled { .. } => CROSS_FADE_MS,
            FrameKind::Watched => WATCH_FADE_MS,
        }
    }
}

/// Un marco en curso: su clase y desde cuándo.
#[derive(Clone, Copy, Debug)]
struct Frame {
    kind: FrameKind,
    since: Instant,
}

/// El marco de este equipo, en una ventana del tamaño de la pantalla (hay una
/// por pantalla). Quieta, no pide cuadros fuera del fundido.
pub struct FrameView {
    frame: Option<Frame>,
    /// El marco que se está yendo: clase, cuándo se fue y cuánto se veía.
    leaving: Option<(FrameKind, Instant, f32)>,
}

impl FrameView {
    fn new() -> Self {
        Self { frame: None, leaving: None }
    }

    /// Pone la ventana al día con el estado de Computadores. El brillo de
    /// «te están mirando» vale siempre; el marco de control del mouse, solo
    /// con el efecto del cruce prendido (`cross_fx`).
    fn sync(&mut self, status: &computers::Status, cx: &mut Context<Self>) {
        let watched = !status.watched_by.is_empty() || status.controlled_by.is_some();
        let wants = if watched {
            Some(FrameKind::Watched)
        } else if status.cross_fx {
            status.controlled.as_deref().map(|name| FrameKind::Controlled { mac: peer_is_mac(status, name) })
        } else {
            None
        };
        if self.frame.map(|f| f.kind) != wants {
            if let Some(frame) = self.frame {
                let seen = enter_alpha_ms(frame.since.elapsed().as_secs_f32() * 1000.0, frame.kind.fade_ms());
                self.leaving = Some((frame.kind, Instant::now(), seen));
            }
            self.frame = wants.map(|kind| Frame { kind, since: Instant::now() });
        }
        cx.notify();
    }

    /// Si el fundido de entrada o el de salida sigue en curso (hay que pedir cuadros).
    fn fading(&self) -> bool {
        let fading_in =
            self.frame.is_some_and(|f| f.since.elapsed().as_secs_f32() * 1000.0 < f.kind.fade_ms());
        let fading_out =
            self.leaving.is_some_and(|(kind, at, _)| at.elapsed().as_secs_f32() * 1000.0 < kind.fade_ms());
        fading_in || fading_out
    }

    /// Sin marco ni fundido: la ventana ya no hace falta y se cierra.
    fn idle(&self) -> bool {
        self.frame.is_none() && !self.fading()
    }
}

impl Render for FrameView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.leaving.is_some_and(|(kind, at, _)| at.elapsed().as_secs_f32() * 1000.0 >= kind.fade_ms()) {
            self.leaving = None;
        }
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let mut root = div().size_full();
        if let Some((kind, at, seen)) = self.leaving {
            let out = at.elapsed().as_secs_f32() * 1000.0;
            if let Some(el) = paint_frame_kind(kind, seen * leave_alpha_ms(out, kind.fade_ms()), w, h) {
                root = root.child(el);
            }
        }
        if let Some(frame) = self.frame {
            let alpha = enter_alpha_ms(frame.since.elapsed().as_secs_f32() * 1000.0, frame.kind.fade_ms());
            if let Some(el) = paint_frame_kind(frame.kind, alpha, w, h) {
                root = root.child(el);
            }
        }
        // Solo mientras dura el fundido; el último cuadro (ya sin fundido) no pide nada.
        if self.fading() {
            window.request_animation_frame();
        }
        root
    }
}

/// El marco de `kind` con esa opacidad (0 a 1), o nada si ya no se ve.
fn paint_frame_kind(kind: FrameKind, alpha: f32, w: f32, h: f32) -> Option<AnyElement> {
    match kind {
        FrameKind::Controlled { mac } => paint_frame(mac, alpha, w, h),
        FrameKind::Watched => paint_watch_frame(alpha, w, h),
    }
}

/// El efecto de un cruce, en una ventana chica pegada al borde por donde cruzó
/// el cursor. Se cierra sola al terminar (`tick`).
pub struct SplashView {
    splash: Splash,
    /// El punto del cruce desde la esquina de esta ventana.
    at: (f32, f32),
    /// Cuándo se dibujó el cuadro anterior (para limitar los cuadros por segundo).
    last_frame: Option<Instant>,
    /// Con `PILL_FPS`, mide los cuadros del efecto.
    radar: Radar,
}

impl SplashView {
    fn new(splash: Splash, at: (f32, f32)) -> Self {
        Self { splash, at, last_frame: None, radar: Radar::new() }
    }

    fn expired(&self) -> bool {
        self.splash.since.elapsed().as_secs_f32() >= SPLASH_SECS
    }

    /// Pide el cuadro siguiente: a la frecuencia de la pantalla, o a la que fije
    /// `cross.fps` si hay límite (con un temporizador de lo que falta).
    fn next_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cap = num("cross.fps", 0.0);
        if cap < 1.0 {
            window.request_animation_frame();
        } else {
            let spent = self.last_frame.map_or(0.0, |at| at.elapsed().as_secs_f32());
            let wait = (1.0 / cap - spent).max(0.0);
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(Duration::from_secs_f32(wait)).await;
                let _ = view.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        self.last_frame = Some(Instant::now());
    }
}

impl Render for SplashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        let t = self.splash.since.elapsed().as_secs_f32();
        let moving = t < SPLASH_SECS;
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let mut root = div().size_full();
        if moving {
            root = root.child(paint_splash(self.splash, t, self.at, w, h));
            self.next_frame(window, cx);
        }
        self.radar.frame(started, moving);
        root
    }
}

/// La franja que avisa que un cursor ajeno se acerca al borde de este equipo,
/// en una ventana chica pegada al borde (14 px de grosor por todo el lado).
/// Sigue al último [`computers::approach`] a ≤30 fps mientras cambia y queda
/// quieta en reposo: si no llega nada por 500 ms, o el cursor cruzó, se apaga
/// con un fundido de ~300 ms y la ventana se cierra sola (`tick`).
/// Con movimiento reducido no se abre (como la gota del cruce).
pub struct ApproachView {
    side: Side,
    /// La pantalla (en nativos) y el escritorio entero, para ubicar el punto.
    screen: Area,
    desk: Area,
    /// El fundido de salida: cuándo empezó y desde qué opacidad (`near`).
    fade: Option<(Instant, f32)>,
    /// Lo último que se vio: qué tan cerca y por dónde (para el fundido).
    last_near: f32,
    last_along: f64,
    /// Cuándo se dibujó el cuadro anterior (para el tope de 30 fps).
    last_frame: Option<Instant>,
}

impl ApproachView {
    fn new(side: Side, screen: Area, desk: Area, near: f32, along: f64) -> Self {
        Self { side, screen, desk, fade: None, last_near: near, last_along: along, last_frame: None }
    }

    /// Si ya se apagó del todo: la ventana cierra sola.
    fn expired(&self) -> bool {
        self.fade.is_some_and(|(at, _)| at.elapsed().as_secs_f32() * 1000.0 >= APPROACH_FADE_MS)
    }

    /// El punto del acercamiento en esta pantalla (fracción 0 a 1 del lado),
    /// si cae aquí; si no, nada (otra pantalla se encarga al sincronizar).
    fn along_on_screen(&self, along: f64) -> Option<f32> {
        let (gx, gy) = edge_global(self.side, along as f32, self.desk);
        if !contains(self.screen, gx, gy) {
            return None;
        }
        let frac = match self.side {
            Side::Left | Side::Right => (gy - self.screen.y) / self.screen.h.max(1.0),
            Side::Top | Side::Bottom => (gx - self.screen.x) / self.screen.w.max(1.0),
        };
        Some(frac.clamp(0.0, 1.0))
    }

    /// Pide el cuadro siguiente a lo más 30 fps (con un temporizador de lo
    /// que falta), como el efecto del cruce.
    fn next_frame(&mut self, cx: &mut Context<Self>) {
        let spent = self.last_frame.map_or(0.0, |at| at.elapsed().as_secs_f32());
        let wait = (1.0 / APPROACH_FPS - spent).max(0.0);
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Duration::from_secs_f32(wait)).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
        self.last_frame = Some(Instant::now());
    }
}

impl Render for ApproachView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let reduced = crate::anim::reduced_motion();
        // Lo que hay ahora: reciente, cerca y de este lado (y de esta pantalla).
        let fresh = computers::approach().filter(|a| {
            a.side == self.side
                && a.near > 0.0
                && a.at.elapsed().as_secs_f32() < APPROACH_STALE_SECS
                && self.along_on_screen(a.along).is_some()
        });
        let mut root = div().size_full();
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let alpha = if let Some(a) = &fresh {
            // Vuelve lo reciente: se cancela cualquier fundido en curso.
            self.fade = None;
            self.last_near = a.near;
            self.last_along = a.along;
            if reduced { 0.0 } else { a.near }
        } else if reduced {
            self.fade = Some((now, 0.0));
            0.0
        } else {
            // Sin novedades (se alejó, cruzó o no llegó nada más): fundido out.
            let (at, from) = *self.fade.get_or_insert((now, self.last_near));
            from * leave_alpha_ms(at.elapsed().as_secs_f32() * 1000.0, APPROACH_FADE_MS)
        };
        if !reduced {
            if let Some(frac) = self.along_on_screen(self.last_along) {
                if let Some(el) = paint_approach(self.side, frac, alpha, w, h) {
                    root = root.child(el);
                }
            }
        }
        // Mientras cambia (o se apaga) pide el cuadro siguiente; en reposo, no.
        if fresh.is_some() || (self.fade.is_some() && !self.expired()) {
            self.next_frame(cx);
        }
        root
    }
}

/// La franja del borde: de largo ~40 % del lado, centrada en `frac`, con el
/// color primario y opacidad proporcional a qué tan cerca viene el cursor.
fn paint_approach(side: Side, frac: f32, near: f32, w: f32, h: f32) -> Option<AnyElement> {
    let alpha = near.clamp(0.0, 1.0);
    if alpha <= 0.001 {
        return None;
    }
    let mut color = peer_color(true);
    color.a = (color.a * alpha).clamp(0.0, 1.0);
    let len_frac = num("cross.approach_len", 0.40).clamp(0.05, 1.0);
    let el = match side {
        Side::Left | Side::Right => {
            let seg = h * len_frac;
            let y = (frac * h - seg / 2.0).clamp(0.0, (h - seg).max(0.0));
            blob(0.0, y, w, seg, color)
        }
        Side::Top | Side::Bottom => {
            let seg = w * len_frac;
            let x = (frac * w - seg / 2.0).clamp(0.0, (w - seg).max(0.0));
            blob(x, 0.0, seg, h, color)
        }
    };
    Some(el.into_any_element())
}

/// El marco de quien controla: tres capas semitransparentes que se apagan
/// hacia adentro, unos 8 px en total.
fn paint_frame(mac: bool, alpha: f32, w: f32, h: f32) -> Option<AnyElement> {
    frame_layers(
        peer_color(mac),
        alpha,
        w,
        h,
        num("cross.frame_a", 0.30),
        num("cross.frame_b", 0.17),
        num("cross.frame_c", 0.38),
    )
}

/// El brillo de «te están mirando»: el mismo marco de capas (~10 px) con el
/// color de error, suave y semitransparente.
fn paint_watch_frame(alpha: f32, w: f32, h: f32) -> Option<AnyElement> {
    frame_layers(
        error_color(),
        alpha,
        w,
        h,
        num("cross.watch_a", 0.55),
        num("cross.watch_b", 0.30),
        num("cross.watch_c", 0.45),
    )
}

/// Tres capas de un color que se apagan hacia adentro (4 + 4 + 2 px).
fn frame_layers(base: Hsla, alpha: f32, w: f32, h: f32, a: f32, b: f32, c: f32) -> Option<AnyElement> {
    if alpha <= 0.0 {
        return None;
    }
    let layer = |inset: f32, weight: f32, thick: u8| {
        let mut color = base;
        color.a = (color.a * weight * alpha).clamp(0.0, 1.0);
        let el = div()
            .absolute()
            .left(px(inset))
            .top(px(inset))
            .w(px((w - 2.0 * inset).max(0.0)))
            .h(px((h - 2.0 * inset).max(0.0)))
            .rounded(px(14.0));
        let el = if thick >= 4 { el.border_4() } else { el.border_2() };
        el.border_color(color)
    };
    Some(
        div()
            .absolute()
            .size_full()
            .child(layer(0.0, a, 4))
            .child(layer(4.0, b, 4))
            .child(layer(8.0, c, 2))
            .into_any_element(),
    )
}

/// El color de error del esquema vigente (rojo suave): el token `bad` con un
/// estilo M3, y si no, el rojo de la tabla de temas (que en claro se oscurece).
fn error_color() -> Hsla {
    if let Some(tokens) = crate::theme::styled() {
        return tokens.bad;
    }
    crate::theme::hsla(0xe5705f)
}

/// El efecto del cruce a `t` segundos de que pasó, en el punto `at` de esta
/// pantalla (de `w` por `h`).
fn paint_splash(splash: Splash, t: f32, at: (f32, f32), w: f32, h: f32) -> AnyElement {
    let base = peer_color(splash.mac);
    // El segundo tramo termina apagando todo el efecto, sin corte de golpe.
    let fade = splash_fade(t);
    let tint = |weight: f32| {
        let mut color = base;
        color.a = (color.a * weight * fade).clamp(0.0, 1.0);
        color
    };
    let (px0, py0) = at;
    let mut root = div().absolute().size_full();

    // La ola que viaja por el borde, de lado a lado del punto.
    let amp = if splash.arrival { num("cross.wave_arrive", 14.0) } else { num("cross.wave_drop", 22.0) };
    let vertical = matches!(splash.side, Side::Left | Side::Right);
    let column = 2.0 * WAVE_SPAN / WAVE_COLUMNS as f32;
    for i in 0..WAVE_COLUMNS {
        let dist = ((i as f32 + 0.5) / WAVE_COLUMNS as f32 * 2.0 - 1.0) * WAVE_SPAN;
        let thick = wave_thickness(dist.abs(), t, amp);
        if thick < 0.8 {
            continue;
        }
        let along = if vertical { py0 + dist } else { px0 + dist };
        let length = if vertical { h } else { w };
        if along < 0.0 || along > length {
            continue;
        }
        let (x, y, cw, ch) = match splash.side {
            Side::Left => (0.0, along - column / 2.0, thick, column),
            Side::Right => (w - thick, along - column / 2.0, thick, column),
            Side::Top => (along - column / 2.0, 0.0, column, thick),
            Side::Bottom => (along - column / 2.0, h - thick, column, thick),
        };
        root = root.child(blob(x, y, cw, ch, tint(num("cross.wave_alpha", 0.30))));
    }

    // Las ondas: anillos que salen del punto y se abren.
    let ripple_max = num("cross.ripple_max", 220.0);
    let table: &[(f32, f32)] = if splash.arrival { &BALL_RIPPLES } else { &DROP_RIPPLES };
    for (delay, scale) in table {
        if let Some((radius, strength)) = ripple(t, *delay, *scale, ripple_max) {
            let mut ring = base;
            ring.a = (ring.a * 0.55 * strength * fade).clamp(0.0, 1.0);
            root = root.child(
                div()
                    .absolute()
                    .left(px(px0 - radius))
                    .top(px(py0 - radius))
                    .w(px(2.0 * radius))
                    .h(px(2.0 * radius))
                    .rounded_full()
                    .border_2()
                    .border_color(ring),
            );
        }
    }

    if splash.arrival {
        // Algo que sale del agua rebotando hacia adentro.
        if let Some((lift, squash, scale)) = ball(t) {
            let r = num("cross.ball_r", 22.0) * scale;
            let height = num("cross.ball_h", 120.0);
            let (ix, iy) = match splash.side {
                Side::Left => (1.0, 0.0),
                Side::Right => (-1.0, 0.0),
                Side::Top => (0.0, 1.0),
                Side::Bottom => (0.0, -1.0),
            };
            let travel = r * 0.4 + lift * height;
            let (cx, cy) = (px0 + ix * travel, py0 + iy * travel);
            // Al tocar el agua se achata en el sentido del movimiento.
            let (long, short) = (2.0 * r * (1.0 + 0.35 * squash), 2.0 * r * (1.0 - 0.3 * squash));
            let (bw, bh) = if ix != 0.0 { (short, long) } else { (long, short) };
            root = root.child(blob(cx - bw / 2.0, cy - bh / 2.0, bw, bh, tint(num("cross.ball_alpha", 0.55))));
            // Un brillo para que se lea como burbuja y no como un disco.
            let shine = r * 0.45;
            let light = Hsla { h: base.h, s: 0.0, l: 1.0, a: (0.30 * scale * fade).clamp(0.0, 1.0) };
            root = root.child(blob(cx - r * 0.35 - shine / 2.0, cy - r * 0.35 - shine / 2.0, shine, shine, light));
        }
    } else {
        // La gota al caer: el agua se abulta, rebota y se hunde.
        let lump = bump(t);
        if lump > 0.0 {
            let r = num("cross.bump_r", 46.0) * lump;
            root = root.child(blob(px0 - r, py0 - r, 2.0 * r, 2.0 * r, tint(num("cross.bump_alpha", 0.42))));
        }
    }
    root.into_any_element()
}

/// Un rectángulo redondeado y semitransparente (una gota, una columna de la ola).
fn blob(x: f32, y: f32, w: f32, h: f32, fill: Hsla) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w.max(0.0))).h(px(h.max(0.0))).rounded(px(w.min(h).max(0.0) / 2.0)).bg(fill)
}

/// Si el equipo `name` es un Mac (si no se sabe, sí: el color de siempre).
fn peer_is_mac(status: &computers::Status, name: &str) -> bool {
    status.peers.iter().find(|p| p.name == name).map(|p| p.mac).unwrap_or(true)
}

/// El color del equipo: el Mac en el acento (primario) y el PC en el terciario
/// (el verde del prototipo). Sin estilo M3, los del tab.
fn peer_color(mac: bool) -> Hsla {
    if let Some(tokens) = crate::theme::styled() {
        return if mac { tokens.accent } else { tokens.attention };
    }
    crate::theme::hsla(if mac { computers::TAB_BLUE } else { computers::TAB_GREEN })
}

/// Las ventanas del marco que hay abiertas.
fn frames(cx: &mut App) -> Vec<WindowHandle<FrameView>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<FrameView>()).collect()
}

/// Las ventanas del efecto del cruce que hay abiertas.
fn splashes(cx: &mut App) -> Vec<WindowHandle<SplashView>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<SplashView>()).collect()
}

/// Las ventanas de la franja del borde que hay abiertas.
fn approaches(cx: &mut App) -> Vec<WindowHandle<ApproachView>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<ApproachView>()).collect()
}

/// Cierra todo lo del overlay que haya abierto.
fn close_all(cx: &mut App) {
    for handle in frames(cx) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    for handle in splashes(cx) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    for handle in approaches(cx) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// El último cruce que ya se atendió (`Crossed::seq`).
static LAST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pone el overlay al día con Computadores: abre el marco si lo controlan o
/// lo miran, empieza el efecto de un cruce nuevo, cuida la franja del borde
/// y cierra todo al apagarse o desconectarse. El brillo de «te están
/// mirando» no depende del efecto del cruce: siempre se muestra.
fn apply(cx: &mut App) {
    apply_with(cx, computers::status());
}

fn apply_with(cx: &mut App, status: computers::Status) {
    if !status.running {
        close_all(cx);
        return;
    }
    let watched = !status.watched_by.is_empty() || status.controlled_by.is_some();
    let mut open = frames(cx);
    if open.is_empty() && (watched || (status.cross_fx && status.controlled.is_some())) {
        open = open_frames(cx);
    }
    for handle in &open {
        let status = status.clone();
        let _ = handle.update(cx, |view, _, cx| view.sync(&status, cx));
    }
    if status.cross_fx {
        if let Some(crossed) = status.crossed {
            if crossed.seq != LAST_SEQ.swap(crossed.seq, Ordering::SeqCst) {
                start_splash(cx, crossed);
            }
        }
    }
    ensure_approach(cx, status.cross_fx);
}

/// Sincroniza el overlay con Computadores. La pill la llama en su sondeo
/// cuando `computers::take_cross_dirty` dice que algo cambió.
pub fn sync(cx: &mut App) {
    apply(cx);
}

/// El sondeo de la pill: el demo (con `PILL_CROSS_DEMO`) y cerrar lo que ya
/// terminó, para que no quede ninguna ventana de más componiéndose.
pub fn tick(cx: &mut App) {
    demo(cx);
    for handle in splashes(cx) {
        let _ = handle.update(cx, |view, window, _| {
            if view.expired() {
                window.remove_window();
            }
        });
    }
    for handle in frames(cx) {
        let _ = handle.update(cx, |view, window, _| {
            if view.idle() {
                window.remove_window();
            }
        });
    }
    // La franja del borde: se abre apenas hay un acercamiento reciente (sin
    // esperar la sincronización de arriba) y se cierra cuando se apagó.
    let approaching = computers::approach()
        .is_some_and(|a| a.near > 0.0 && a.at.elapsed().as_secs_f32() < APPROACH_STALE_SECS);
    if approaching || !approaches(cx).is_empty() {
        ensure_approach(cx, computers::status().cross_fx);
    }
    for handle in approaches(cx) {
        let _ = handle.update(cx, |view, window, _| {
            if view.expired() {
                window.remove_window();
            }
        });
    }
}

/// Las pantallas, cada una con su rectángulo en el escritorio.
/// (`file_fly.rs` ubica con esto el borde de origen del vuelo.)
pub(crate) fn screens() -> Vec<Area> {
    atic_capture::monitors::enumerate()
        .into_iter()
        .filter(|m| !m.bounds.is_empty())
        .map(|m| Area { x: m.bounds.x as f32, y: m.bounds.y as f32, w: m.bounds.width as f32, h: m.bounds.height as f32 })
        .collect()
}

/// Cuántos píxeles nativos hay por píxel lógico de GPUI en la pantalla que cubre el punto
/// `(x, y)` del escritorio: 1 en macOS (sus coordenadas ya son puntos) y la escala de la
/// pantalla en Windows (125 %, 150 %…), donde las ventanas se abren con tamaño lógico pero
/// se colocan en píxeles nativos.
pub(crate) fn scale_at(x: f32, y: f32) -> f32 {
    if !cfg!(windows) {
        return 1.0;
    }
    atic_capture::monitors::enumerate()
        .into_iter()
        .find(|m| {
            let (mx, my, mw, mh) = (m.bounds.x as f32, m.bounds.y as f32, m.bounds.width as f32, m.bounds.height as f32);
            x >= mx && x <= mx + mw && y >= my && y <= my + mh
        })
        .map_or(1.0, |m| (m.scale as f32).max(1.0))
}

/// El rectángulo que cubre todas las pantallas.
/// (`file_fly.rs` saca de acá el punto de origen del vuelo.)
pub(crate) fn desk_of(screens: &[Area]) -> Option<Area> {
    let first = screens.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x + first.w, first.y + first.h);
    for s in screens {
        x0 = x0.min(s.x);
        y0 = y0.min(s.y);
        x1 = x1.max(s.x + s.w);
        y1 = y1.max(s.y + s.h);
    }
    Some(Area { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

/// Una ventana `PopUp` transparente en `rect`, con los clics pasantes y sin foco.
/// Como la de la pill y los espejos de `spread.rs`. (`file_fly.rs` abre con
/// esta la ventana del vuelo: chica y con el mismo comportamiento.)
///
/// `rect` va en píxeles nativos del escritorio y `scale` es cuántos nativos hay por píxel
/// lógico (`scale_at`): GPUI abre la ventana con tamaño lógico y, en Windows, no respeta
/// su posición (la deja en una esquina y el efecto aparecía lejos del borde), así que se
/// coloca a mano en nativos con `place_overlay`, como `prepare_mirror` en macOS.
pub(crate) fn open_popup<V: Render + 'static>(
    cx: &mut App,
    rect: Area,
    scale: f32,
    build: impl FnOnce(&mut Context<V>) -> V + 'static,
) -> Option<WindowHandle<V>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(rect.x / scale), px(rect.y / scale)),
            size(px(rect.w / scale), px(rect.h / scale)),
        ))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        // Sin el tope de 30 fps de GPUI 0.3 para ventanas inactivas (ver main.rs).
        inactive_frame_interval: None,
        ..Default::default()
    };
    match cx.open_window_sync(options, |window, cx| {
        #[cfg(target_os = "macos")]
        {
            let target = crate::win::RECT {
                left: rect.x as i32,
                top: rect.y as i32,
                right: (rect.x + rect.w) as i32,
                bottom: (rect.y + rect.h) as i32,
            };
            crate::win::prepare_mirror(window, target);
        }
        #[cfg(windows)]
        crate::win::place_overlay(
            window,
            crate::win::RECT {
                left: rect.x.round() as i32,
                top: rect.y.round() as i32,
                right: (rect.x + rect.w).round() as i32,
                bottom: (rect.y + rect.h).round() as i32,
            },
        );
        crate::win::click_through(window);
        cx.new(build)
    }) {
        Ok(handle) => Some(handle),
        Err(error) => {
            tracing::warn!(%error, "cruce: no se pudo abrir el overlay");
            None
        }
    }
}

/// Una ventana del marco por pantalla.
fn open_frames(cx: &mut App) -> Vec<WindowHandle<FrameView>> {
    screens()
        .into_iter()
        .filter_map(|screen| {
            let scale = scale_at(screen.x + 1.0, screen.y + 1.0);
            open_popup::<FrameView>(cx, screen, scale, |_| FrameView::new())
        })
        .collect()
}

/// Empieza el efecto de un cruce: una ventana chica en la pantalla y el borde por
/// donde cruzó, que reemplaza a la del efecto anterior si aún quedaba.
fn start_splash(cx: &mut App, crossed: Crossed) {
    if crate::anim::reduced_motion() || crossed.at.elapsed().as_secs_f32() >= SPLASH_SECS {
        return;
    }
    for handle in splashes(cx) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    let screens = screens();
    let Some(desk) = desk_of(&screens) else {
        return;
    };
    let along = f32::from(crossed.along_permille) / 1000.0;
    let (gx, gy) = edge_global(crossed.side, along, desk);
    let Some(screen) = screens.iter().copied().find(|screen| contains(*screen, gx, gy)) else {
        return;
    };
    let scale = scale_at(screen.x + 1.0, screen.y + 1.0);
    let rect = splash_rect(crossed.side, (gx, gy), screen, scale);
    let splash = Splash {
        arrival: crossed.arrival,
        side: crossed.side,
        mac: crossed.mac,
        // Desde cuándo cruzó de verdad, no desde cuándo se abrió la ventana.
        since: crossed.at,
    };
    // El punto del cruce desde la esquina de la ventana, en píxeles lógicos (lo que dibuja la vista).
    let at = ((gx - rect.x) / scale, (gy - rect.y) / scale);
    open_popup::<SplashView>(cx, rect, scale, move |_| SplashView::new(splash, at));
}

/// Deja abierta (una sola) la ventana de la franja del borde para el último
/// acercamiento reciente, en la pantalla y el lado que toca. Sin efecto del
/// cruce o con movimiento reducido no hay franja; sin acercamiento nuevo, la
/// que esté abierta se apaga sola con su fundido.
fn ensure_approach(cx: &mut App, cross_fx: bool) {
    let reduced = crate::anim::reduced_motion();
    let fresh = computers::approach()
        .filter(|a| a.near > 0.0 && a.at.elapsed().as_secs_f32() < APPROACH_STALE_SECS);
    // (pantalla, escritorio, lado, escala, qué tan cerca, por dónde)
    let desired = if cross_fx && !reduced {
        fresh.and_then(|a| {
            let screens = screens();
            let desk = desk_of(&screens)?;
            let (gx, gy) = edge_global(a.side, a.along as f32, desk);
            let screen = screens.iter().copied().find(|s| contains(*s, gx, gy))?;
            let scale = scale_at(screen.x + 1.0, screen.y + 1.0);
            Some((screen, desk, a.side, scale, a.near, a.along))
        })
    } else {
        None
    };
    match desired {
        Some((screen, desk, side, scale, near, along)) => {
            let mut keep = false;
            for handle in approaches(cx) {
                let matches = handle
                    .update(cx, |view, _, _| view.side == side && view.screen == screen)
                    .unwrap_or(false);
                if matches && !keep {
                    keep = true;
                } else {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
            if !keep {
                let rect = approach_rect(side, screen, scale);
                open_popup::<ApproachView>(cx, rect, scale, move |_| {
                    ApproachView::new(side, screen, desk, near, along)
                });
            }
        }
        None => {
            // Sin el efecto (o con movimiento reducido) la franja no va.
            if !cross_fx || reduced {
                for handle in approaches(cx) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
        }
    }
}

/// La ventana de la franja: pegada al `side` de la pantalla, de
/// `cross.approach_thick` px (14 por defecto) por todo el lado. En lógicos:
/// en nativos se multiplica por `scale`.
fn approach_rect(side: Side, screen: Area, scale: f32) -> Area {
    let thick = num("cross.approach_thick", 14.0) * scale;
    match side {
        Side::Left => Area { x: screen.x, y: screen.y, w: thick.min(screen.w), h: screen.h },
        Side::Right => {
            let w = thick.min(screen.w);
            Area { x: screen.x + screen.w - w, y: screen.y, w, h: screen.h }
        }
        Side::Top => Area { x: screen.x, y: screen.y, w: screen.w, h: thick.min(screen.h) },
        Side::Bottom => {
            let h = thick.min(screen.h);
            Area { x: screen.x, y: screen.y + screen.h - h, w: screen.w, h }
        }
    }
}

/// El punto del cruce en el escritorio: el lado y la altura (`along`, de 0 a 1)
/// valen sobre el conjunto de pantallas. (`file_fly.rs` ubica con esto el
/// borde de origen del vuelo.)
pub(crate) fn edge_global(side: Side, along: f32, desk: Area) -> (f32, f32) {
    let along = along.clamp(0.0, 1.0);
    match side {
        Side::Left => (desk.x, desk.y + along * desk.h),
        Side::Right => (desk.x + desk.w, desk.y + along * desk.h),
        Side::Top => (desk.x + along * desk.w, desk.y),
        Side::Bottom => (desk.x + along * desk.w, desk.y + desk.h),
    }
}

/// Si el punto cae sobre la pantalla (con 2 px de margen: está en su borde).
fn contains(screen: Area, x: f32, y: f32) -> bool {
    let margin = 2.0;
    x >= screen.x - margin && x <= screen.x + screen.w + margin && y >= screen.y - margin && y <= screen.y + screen.h + margin
}

/// La ventana del efecto: una franja pegada al `side` de la pantalla, de
/// `SPLASH_DEPTH` hacia adentro, centrada en el punto del cruce con `SPLASH_SPAN`
/// a cada lado (sujeta a la pantalla). Es mucho más chica que la pantalla, y
/// componer menos píxeles a la frecuencia de la pantalla gasta menos. Las medidas son
/// lógicas: en píxeles nativos se multiplican por `scale`.
fn splash_rect(side: Side, (gx, gy): (f32, f32), screen: Area, scale: f32) -> Area {
    let (depth, span) = (SPLASH_DEPTH * scale, SPLASH_SPAN * scale);
    match side {
        Side::Left | Side::Right => {
            let (y0, y1) = ((gy - span).max(screen.y), (gy + span).min(screen.y + screen.h));
            let depth = depth.min(screen.w);
            let x = if side == Side::Left { screen.x } else { screen.x + screen.w - depth };
            Area { x, y: y0, w: depth, h: (y1 - y0).max(1.0) }
        }
        Side::Top | Side::Bottom => {
            let (x0, x1) = ((gx - span).max(screen.x), (gx + span).min(screen.x + screen.w));
            let depth = depth.min(screen.h);
            let y = if side == Side::Top { screen.y } else { screen.y + screen.h - depth };
            Area { x: x0, y, w: (x1 - x0).max(1.0), h: depth }
        }
    }
}

/// La opacidad de entrada a `elapsed_ms` del cambio, en un fundido de
/// `fade_ms`: curva suave y sin pasarse.
pub fn enter_alpha_ms(elapsed_ms: f32, fade_ms: f32) -> f32 {
    ease_smooth_out(segment(elapsed_ms, 0.0, fade_ms.max(1.0)))
}

/// La opacidad de salida a `elapsed_ms` de que se fue, en un fundido de `fade_ms`.
pub fn leave_alpha_ms(elapsed_ms: f32, fade_ms: f32) -> f32 {
    1.0 - ease_smooth_out(segment(elapsed_ms, 0.0, fade_ms.max(1.0)))
}

/// La opacidad de entrada del marco de control (fundido de [`CROSS_FADE_MS`]).
#[cfg(test)]
pub fn enter_alpha(elapsed_ms: f32) -> f32 {
    enter_alpha_ms(elapsed_ms, CROSS_FADE_MS)
}

/// La opacidad de salida del marco de control.
#[cfg(test)]
pub fn leave_alpha(elapsed_ms: f32) -> f32 {
    leave_alpha_ms(elapsed_ms, CROSS_FADE_MS)
}

/// La curva *emphasized decelerate* de M3 (`cubic-bezier(.05,.7,.1,1)`): sale
/// rápido y frena suave, sin pasarse del destino. Es la del viaje del cruce.
pub fn ease_emphasized_decelerate(t: f32) -> f32 {
    cubic_bezier(0.05, 0.7, 0.1, 1.0, t)
}

/// Cuánto se ve el efecto del cruce a `t` segundos: entero en el viaje y
/// apagándose en el último tramo del asentamiento, sin corte de golpe.
pub fn splash_fade(t: f32) -> f32 {
    1.0 - ease_smooth_out(segment(t, SPLASH_SECS - 0.18, 0.18))
}

fn ease_out_cubic(x: f32) -> f32 {
    1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3)
}

/// El abultamiento del agua cuando cae la gota (0 a 1): una sola subida y
/// bajada en el primer tramo del cruce, sin lóbulos que reboten.
pub fn bump(t: f32) -> f32 {
    if t <= 0.0 || t >= SPLASH_TRAVEL_SECS {
        return 0.0;
    }
    (std::f32::consts::PI * (t / SPLASH_TRAVEL_SECS)).sin().clamp(0.0, 1.0)
}

/// Una onda que sale del punto: su radio (px) y su fuerza (0 a 1), o nada si
/// aún no sale o ya se apagó. `delay` es cuándo sale, `scale` su tamaño relativo.
pub fn ripple(t: f32, delay: f32, scale: f32, max_radius: f32) -> Option<(f32, f32)> {
    let u = (t - delay) / RIPPLE_SECS;
    if u <= 0.0 || u >= 1.0 {
        return None;
    }
    Some((14.0 + max_radius * scale * ease_out_cubic(u), (1.0 - u).powf(1.6)))
}

/// El objeto que sale del agua a `t` segundos: cuánto sube (0 a 1 de la altura
/// del primer tramo), cuánto se achata al tocar el agua (0 a 1) y su tamaño
/// (1, y baja al asentarse), o nada cuando el cruce ya terminó. Sin rebotes
/// marcados: un solo arco de ida (con *emphasized decelerate*) y uno de
/// vuelta que se asienta con un meneo chico.
pub fn ball(t: f32) -> Option<(f32, f32, f32)> {
    if t < 0.0 || t >= SPLASH_SECS {
        return None;
    }
    if t < SPLASH_TRAVEL_SECS {
        let lift = ease_emphasized_decelerate(t / SPLASH_TRAVEL_SECS);
        // Se achata al salir y al tocar el agua otra vez; en lo alto, no.
        let squash = (2.0 * lift - 1.0).abs().powi(6);
        return Some((lift, squash.clamp(0.0, 1.0), 1.0));
    }
    let u = (t - SPLASH_TRAVEL_SECS) / (SPLASH_SECS - SPLASH_TRAVEL_SECS);
    // De vuelta hacia el agua, con un meneo que se apaga (a lo más ~0,07).
    let lift = (1.0 - ease_smooth_out(u) + 0.07 * (1.0 - u) * (TAU * u).sin()).clamp(0.0, 1.0);
    // Recién aterrizado se achata un poco; después nada.
    let squash = if u < 0.3 { (1.0 - u / 0.3) * 0.5 } else { 0.0 };
    let scale = 1.0 - 0.6 * segment(t, SPLASH_SECS - 0.12, 0.12);
    Some((lift, squash, scale))
}

/// Cuánto sobresale la ola del borde a `dist` px del cruce, `t` segundos
/// después: una cresta que se aleja del punto, se apaga con la distancia y con
/// el tiempo. `amp` es lo más alto que llega (px).
pub fn wave_thickness(dist: f32, t: f32, amp: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let reach = (dist / WAVE_REACH).powi(2);
    let fade = (-3.2 * t).exp();
    let crest = 0.5 + 0.5 * (TAU * (dist / WAVE_LENGTH - t * WAVE_FREQ)).cos();
    amp * (-reach).exp() * fade * crest
}

/// El radar de cuadros: junta el momento y lo que tardó armar cada cuadro de un
/// efecto y, cuando termina, dice si fue parejo. Solo con `PILL_FPS`.
struct Radar {
    enabled: bool,
    frames: Vec<(Instant, f32)>,
}

impl Radar {
    fn new() -> Self {
        Self { enabled: std::env::var_os("PILL_FPS").is_some(), frames: Vec::new() }
    }

    /// Un cuadro: `moving` dice si el efecto sigue; el primero que ya no se
    /// mueve cierra la medición y la informa.
    fn frame(&mut self, started: Instant, moving: bool) {
        if !self.enabled {
            return;
        }
        if moving {
            self.frames.push((Instant::now(), started.elapsed().as_secs_f32() * 1000.0));
        } else if !self.frames.is_empty() {
            let intervals: Vec<f32> =
                self.frames.windows(2).map(|pair| pair[1].0.duration_since(pair[0].0).as_secs_f32() * 1000.0).collect();
            let builds: Vec<f32> = self.frames.iter().map(|(_, build)| *build).collect();
            let report = summarize(&intervals, &builds);
            tracing::info!("cruce: {report}");
            eprintln!("cruce: {report}");
            self.frames.clear();
        }
    }
}

/// El informe de un efecto a partir de los intervalos entre cuadros (ms) y lo
/// que tardó armar cada uno (ms): cuántos cuadros, a qué ritmo, el intervalo
/// típico, el peor y la parte que se pierde, y un veredicto.
fn summarize(intervals: &[f32], builds: &[f32]) -> String {
    if intervals.is_empty() {
        return format!("{} cuadro(s): muy poco para medir", builds.len());
    }
    let mut sorted = intervals.to_vec();
    sorted.sort_by(f32::total_cmp);
    let n = intervals.len() as f32;
    let total: f32 = intervals.iter().sum();
    let mean = total / n;
    let median = sorted[sorted.len() / 2];
    let p95 = sorted[((sorted.len() as f32 * 0.95) as usize).min(sorted.len() - 1)];
    let worst = *sorted.last().unwrap_or(&0.0);
    let stddev = (intervals.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n).sqrt();
    // Un cuadro perdido es un intervalo de más de una vez y media lo típico.
    let dropped = intervals.iter().filter(|x| **x > median * 1.5).count();
    let build_mean = builds.iter().sum::<f32>() / builds.len().max(1) as f32;
    let build_worst = builds.iter().cloned().fold(0.0, f32::max);
    let verdict = if worst > 50.0 {
        "hay tirones (un intervalo pasó de 50 ms)"
    } else if stddev / mean > 0.25 || dropped as f32 / n > 0.1 {
        "ritmo desparejo: los cuadros no llegan a intervalos iguales"
    } else if median > 20.0 {
        "parejo pero bajo de 50 cuadros/s"
    } else {
        "fluido"
    };
    format!(
        "{} cuadros en {:.2} s ({:.0}/s), intervalo típico {:.1} ms, p95 {:.1} ms, peor {:.1} ms, desvío {:.1} ms, \
         perdidos {}/{}, armado medio {:.2} ms y peor {:.2} ms: {verdict}",
        intervals.len() + 1,
        total / 1000.0,
        1000.0 / mean,
        median,
        p95,
        worst,
        stddev,
        dropped,
        intervals.len(),
        build_mean,
        build_worst
    )
}

/// `PILL_CROSS_DEMO=1`: un cruce de salida y otro de entrada cada 9 s, con el
/// marco de control entre medio, sin necesitar el otro equipo. La pill la llama
/// en su sondeo.
pub fn demo(cx: &mut App) {
    use std::sync::Mutex;
    static START: Mutex<Option<Instant>> = Mutex::new(None);
    if std::env::var_os("PILL_CROSS_DEMO").is_none() {
        return;
    }
    let started = *START.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
    let elapsed = started.elapsed().as_secs_f32();
    let cycle = (elapsed / 9.0) as u64;
    let at = elapsed % 9.0;
    let base = started + Duration::from_secs_f32(cycle as f32 * 9.0);
    let mut status = computers::status();
    status.running = true;
    status.cross_fx = true;
    // Sale a los 0 s, ya está allá hasta 1 s; entra a los 4 s y lo controlan hasta 7,5 s.
    if at < 1.0 {
        status.away = Some("Demo".into());
    }
    if (4.0..7.5).contains(&at) {
        status.controlled = Some("Demo".into());
    }
    let (arrival, offset) = if at >= 4.0 { (true, 4.0) } else { (false, 0.0) };
    status.crossed = Some(Crossed {
        seq: cycle * 2 + u64::from(arrival) + 1,
        arrival,
        side: Side::Right,
        along_permille: 500,
        at: base + Duration::from_secs_f32(offset),
        mac: true,
    });
    apply_with(cx, status);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_informe_distingue_lo_parejo_de_lo_desparejo() {
        let builds = [0.3; 10];
        // 60 cuadros/s parejos: fluido.
        let even = [16.7f32; 10];
        assert!(summarize(&even, &builds).ends_with("fluido"), "{}", summarize(&even, &builds));
        // 30 cuadros/s parejos: parejo pero bajo.
        let slow = [33.0f32; 10];
        assert!(summarize(&slow, &builds).contains("bajo de 50"), "{}", summarize(&slow, &builds));
        // Alternando 17 y 50 ms (el temporizador contra la pantalla): desparejo.
        let judder = [17.0, 50.0, 17.0, 50.0, 17.0, 50.0, 17.0, 50.0, 17.0, 33.0];
        assert!(summarize(&judder, &builds).contains("desparejo"), "{}", summarize(&judder, &builds));
        // Un tirón de 120 ms.
        let hitch = [16.7, 16.7, 120.0, 16.7, 16.7, 16.7, 16.7, 16.7, 16.7, 16.7];
        assert!(summarize(&hitch, &builds).contains("tirones"), "{}", summarize(&hitch, &builds));
        // Casi nada que medir.
        assert!(summarize(&[], &[0.3]).contains("muy poco"));
    }

    const DESK: Area = Area { x: 0.0, y: 0.0, w: 3000.0, h: 1000.0 };

    #[test]
    fn la_gota_se_abulta_una_sola_vez_en_el_primer_tramo() {
        assert_eq!(bump(0.0), 0.0);
        // El abultamiento llega arriba a mitad del primer tramo.
        let peak = (1..40).map(|i| bump(i as f32 * 0.01)).fold(0.0f32, f32::max);
        assert!(peak > 0.95 && peak <= 1.0, "pico: {peak}");
        // Sin rebote: pasado el primer tramo no queda nada.
        assert_eq!(bump(SPLASH_TRAVEL_SECS), 0.0);
        assert_eq!(bump(1.0), 0.0);
        assert_eq!(bump(5.0), 0.0);
        // Nunca fuera de rango.
        for i in 0..120 {
            let v = bump(i as f32 * 0.01);
            assert!((0.0..=1.0).contains(&v), "t={}: {v}", i as f32 * 0.01);
        }
    }

    #[test]
    fn las_ondas_salen_se_abren_y_se_apagan() {
        // Antes de salir y después de apagarse, nada.
        assert!(ripple(0.0, 0.1, 1.0, 300.0).is_none());
        assert!(ripple(RIPPLE_SECS + 0.2, 0.1, 1.0, 300.0).is_none());
        // Se abre (el radio crece) y se apaga (la fuerza baja).
        let (r1, a1) = ripple(0.08, 0.0, 1.0, 300.0).unwrap();
        let (r2, a2) = ripple(0.25, 0.0, 1.0, 300.0).unwrap();
        assert!(r2 > r1 && a2 < a1);
        assert!(r2 <= 14.0 + 300.0 + 1e-3);
        // Una más chica llega menos lejos.
        let (small, _) = ripple(0.25, 0.0, 0.5, 300.0).unwrap();
        assert!(small < r2);
    }

    #[test]
    fn el_cruce_dura_620ms_en_dos_tramos_sin_pasarse() {
        assert!((SPLASH_SECS - 0.62).abs() < 1e-6);
        assert!((SPLASH_TRAVEL_SECS * 2.0 - SPLASH_SECS).abs() < 1e-6);
        // La curva del viaje no se pasa de 1 ni retrocede.
        let mut prev = 0.0;
        for i in 0..=20 {
            let v = ease_emphasized_decelerate(i as f32 / 20.0);
            assert!((0.0..=1.0).contains(&v) && v >= prev - 1e-6, "t={} v={v}", i as f32 / 20.0);
            prev = v;
        }
        assert_eq!(splash_fade(0.0), 1.0);
        assert_eq!(splash_fade(SPLASH_SECS), 0.0);
        assert!(splash_fade(0.4) > 0.9 && splash_fade(0.55) < 0.5);
    }

    #[test]
    fn el_objeto_sale_en_un_arco_y_se_asienta_sin_rebotes() {
        // Sale del agua: al principio está pegado a ella.
        let (lift0, _, _) = ball(0.0).unwrap();
        assert_eq!(lift0, 0.0);
        // En el primer tramo ya cruzó casi todo el arco (frena suave al final).
        let (top, _, _) = ball(SPLASH_TRAVEL_SECS - 0.01).unwrap();
        assert!(top > 0.9 && top <= 1.0, "{top}");
        // En el segundo tramo vuelve hacia el agua de forma pareja: sin otro
        // pico que se le acerque al primero.
        let settle_peak =
            (31..62).map(|i| ball(i as f32 * 0.01).map(|b| b.0).unwrap_or(0.0)).fold(0.0f32, f32::max);
        let (mid, _, _) = ball(0.45).unwrap();
        assert!(mid < top && settle_peak <= 1.0, "asentamiento: pico {settle_peak}, mitad {mid}");
        // Se achata al salir del agua (t=0) y no en lo alto del arco.
        let (_, near_water, _) = ball(0.0).unwrap();
        let (_, at_top, _) = ball(0.15).unwrap();
        assert!(near_water > at_top, "{near_water} vs {at_top}");
        // Al final se achica y al terminar el cruce ya no está.
        let (_, _, last) = ball(SPLASH_SECS - 0.02).unwrap();
        assert!(last > 0.0 && last < 1.0, "{last}");
        assert!(ball(SPLASH_SECS).is_none());
        assert!(ball(-0.1).is_none());
        // Nunca fuera de rango.
        for i in 0..62 {
            let (lift, _, _) = ball(i as f32 * 0.01).unwrap();
            assert!((0.0..=1.0).contains(&lift), "t={}: {lift}", i as f32 * 0.01);
        }
    }

    #[test]
    fn la_ola_viaja_por_el_borde_y_se_apaga() {
        // Antes de caer la gota no hay ola, y al final casi no queda.
        assert_eq!(wave_thickness(0.0, 0.0, 20.0), 0.0);
        assert!(wave_thickness(0.0, 3.0, 20.0) < 0.1);
        // Lejos del punto casi no llega.
        assert!(wave_thickness(900.0, 0.2, 20.0) < 0.5);
        // Nunca pasa de su amplitud.
        for d in (0..400).step_by(20) {
            for i in 1..40 {
                let v = wave_thickness(d as f32, i as f32 * 0.05, 20.0);
                assert!((0.0..=20.0 + 1e-3).contains(&v), "d={d} i={i}: {v}");
            }
        }
    }

    #[test]
    fn el_punto_del_cruce_cae_solo_en_la_pantalla_del_borde() {
        // Dos pantallas lado a lado: 0..1500 y 1500..3000.
        let left = Area { x: 0.0, y: 0.0, w: 1500.0, h: 1000.0 };
        let right = Area { x: 1500.0, y: 0.0, w: 1500.0, h: 1000.0 };
        let (gx, gy) = edge_global(Side::Right, 0.5, DESK);
        assert_eq!((gx, gy), (3000.0, 500.0));
        assert!(contains(right, gx, gy) && !contains(left, gx, gy));
        let (gx, gy) = edge_global(Side::Left, 0.25, DESK);
        assert_eq!((gx, gy), (0.0, 250.0));
        assert!(contains(left, gx, gy) && !contains(right, gx, gy));
        // Por arriba, en la que cubre esa posición horizontal.
        let (gx, gy) = edge_global(Side::Top, 0.75, DESK);
        assert_eq!((gx, gy), (2250.0, 0.0));
        assert!(contains(right, gx, gy) && !contains(left, gx, gy));
        // Fuera de rango se sujeta.
        assert_eq!(edge_global(Side::Bottom, 2.0, DESK), (3000.0, 1000.0));
    }

    #[test]
    fn la_ventana_del_efecto_es_una_franja_pegada_al_borde() {
        let screen = Area { x: 100.0, y: 50.0, w: 3000.0, h: 2000.0 };
        // Por la derecha: pegada al borde derecho, centrada en el punto.
        let rect = splash_rect(Side::Right, (3100.0, 1000.0), screen, 1.0);
        assert_eq!((rect.x + rect.w, rect.w), (3100.0, SPLASH_DEPTH));
        assert_eq!((rect.y, rect.h), (1000.0 - SPLASH_SPAN, 2.0 * SPLASH_SPAN));
        // Por la izquierda: pegada al borde izquierdo.
        let rect = splash_rect(Side::Left, (100.0, 1000.0), screen, 1.0);
        assert_eq!(rect.x, 100.0);
        // Cerca de una esquina se sujeta a la pantalla, sin salirse.
        let rect = splash_rect(Side::Right, (3100.0, 60.0), screen, 1.0);
        assert!(rect.y >= screen.y && rect.y + rect.h <= screen.y + screen.h + 1e-3);
        // Por arriba y abajo, la franja es horizontal.
        let top = splash_rect(Side::Top, (1000.0, 50.0), screen, 1.0);
        assert_eq!((top.y, top.h, top.w), (50.0, SPLASH_DEPTH, 2.0 * SPLASH_SPAN));
        let bottom = splash_rect(Side::Bottom, (1000.0, 2050.0), screen, 1.0);
        assert_eq!(bottom.y + bottom.h, 2050.0);
        // Es mucho más chica que la pantalla: de ahí sale el ahorro.
        assert!(rect.w * rect.h < screen.w * screen.h / 10.0);
        // Con una pantalla escalada (150 %), la ventana mide lo mismo en lógicos: más nativos.
        let rect = splash_rect(Side::Right, (3100.0, 1000.0), screen, 1.5);
        assert_eq!((rect.w, rect.h), (SPLASH_DEPTH * 1.5, 2.0 * SPLASH_SPAN * 1.5));
        assert_eq!(rect.x + rect.w, 3100.0);
        // Y el punto del cruce queda dentro de su ventana.
        let rect = splash_rect(Side::Right, (3100.0, 1000.0), screen, 1.0);
        let (lx, ly) = (3100.0 - rect.x, 1000.0 - rect.y);
        assert!(lx >= 0.0 && lx <= rect.w && ly >= 0.0 && ly <= rect.h);
    }

    #[test]
    fn la_ventana_de_la_franja_es_un_borde_de_14px_por_todo_el_lado() {
        let screen = Area { x: 100.0, y: 50.0, w: 3000.0, h: 2000.0 };
        // Por la derecha: pegada al borde, fina y de alto entero (el grosor
        // exacto se afina con `cross.approach_thick`, así que aquí manda la forma).
        let rect = approach_rect(Side::Right, screen, 1.0);
        assert_eq!((rect.x + rect.w, rect.y, rect.h), (3100.0, 50.0, 2000.0));
        assert!(rect.w > 0.0 && rect.w < screen.w / 10.0, "ancho: {}", rect.w);
        // Por arriba: horizontal, contra el techo y de ancho entero.
        let rect = approach_rect(Side::Top, screen, 1.0);
        assert_eq!((rect.y, rect.x, rect.w), (50.0, 100.0, 3000.0));
        assert!(rect.h > 0.0 && rect.h < screen.h / 10.0, "alto: {}", rect.h);
        // Con escala 150 %, la ventana mide lo mismo en lógicos: más nativos.
        let base = approach_rect(Side::Bottom, screen, 1.0);
        let scaled = approach_rect(Side::Bottom, screen, 1.5);
        assert_eq!(scaled.h, base.h * 1.5);
        assert_eq!(scaled.y + scaled.h, 2050.0);
        assert_eq!(FrameKind::Watched.fade_ms(), WATCH_FADE_MS);
        assert!((WATCH_FADE_MS - 620.0).abs() < 1e-6);
    }

    #[test]
    fn el_fundido_del_marco_entra_y_sale_en_dos_tramos_suaves() {
        assert_eq!(enter_alpha(0.0), 0.0);
        assert_eq!(enter_alpha(CROSS_FADE_MS), 1.0);
        assert_eq!(leave_alpha(0.0), 1.0);
        assert_eq!(leave_alpha(CROSS_FADE_MS), 0.0);
        let mid = enter_alpha(CROSS_FADE_MS / 2.0);
        assert!(mid > 0.5 && mid <= 1.0, "a mitad: {mid}");
        assert_eq!(enter_alpha(-10.0), 0.0);
        assert_eq!(leave_alpha(10_000.0), 0.0);
    }
}
