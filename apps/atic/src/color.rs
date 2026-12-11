//! Color: el cuentagotas, en vivo como el de Atic (`color_picker.rs`,
//! `ColorLoupeSurface.svelte`).
//!
//! Una lupa de 13×13 píxeles sigue al cursor; clic o Enter copia y cierra.
//! R abre la rosa: muestra grande, formato, saturación/brillo, matiz, HEX,
//! matices fijos y recientes. Mejoras respecto de Atic:
//! - Se lee el color también bajo la lupa: se muestrea sin `CAPTUREBLT`, que
//!   ignora las ventanas layered como el overlay, así que la lupa no tapa lo
//!   que mide (y sigue saliendo en grabaciones).
//! - Flechas mueven el cursor 1 px (Shift: 10 px) para clavar el píxel.
//! - Tab cambia el formato sin abrir la rosa.
//! - El color elegido cuelga del notch un momento.

use std::path::PathBuf;
use std::time::Instant;

use atic_capture::{monitors, Frame, MonitorInfo, Rect as PhysRect};
use gpui::{
    actions, canvas, div, fill, linear_color_stop, linear_gradient, outline, point, prelude::*,
    px, rgb, size, App, BorderStyle, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle,
    Entity, EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, MouseButton, MouseDownEvent,
    AnyElement, MouseMoveEvent, MouseUpEvent, SharedString, Subscription, Window,
};

use crate::hover::HoverExt;
use crate::live_loupe::LiveLoupe;
use crate::text_input::{self, TextInput};

/// «Color» en la tira y la rueda.
pub const TOOL: usize = 7;

const LOUPE_PIXELS: i32 = 13;
const LOUPE_CELL: f32 = 10.0;
const LOUPE_OFFSET: f32 = 28.0;
const RECENTS_MAX: usize = 8;

const ROSE_W: f32 = 296.0;
const ROSE_PAD: f32 = 12.0;
const PLANE_H: f32 = 150.0;
const HUE_H: f32 = 14.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Hex,
    Rgb,
    Hsl,
}

impl Format {
    fn next(self) -> Self {
        match self {
            Format::Hex => Format::Rgb,
            Format::Rgb => Format::Hsl,
            Format::Hsl => Format::Hex,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Format::Hex => "hex",
            Format::Rgb => "rgb()",
            Format::Hsl => "hsl()",
        }
    }
}

// --- Matemática de color ----------------------------------------------------

fn channels(color: u32) -> (u8, u8, u8) {
    let [_, r, g, b] = color.to_be_bytes();
    (r, g, b)
}

pub fn format(color: u32, format: Format) -> String {
    let (r, g, b) = channels(color);
    match format {
        Format::Hex => format!("#{r:02X}{g:02X}{b:02X}"),
        Format::Rgb => format!("rgb({r}, {g}, {b})"),
        Format::Hsl => {
            let (h, s, l) = rgb_to_hsl(color);
            format!(
                "hsl({}, {}%, {}%)",
                h.round() as i32,
                (s * 100.0).round() as i32,
                (l * 100.0).round() as i32
            )
        }
    }
}

pub fn rgb_to_hsl(color: u32) -> (f32, f32, f32) {
    let (r, g, b) = channels(color);
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    (hue_of(r, g, b, max, d), s, l)
}

fn hue_of(r: f32, g: f32, b: f32, max: f32, d: f32) -> f32 {
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h * 60.0
}

pub fn rgb_to_hsv(color: u32) -> (f32, f32, f32) {
    let (r, g, b) = channels(color);
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d == 0.0 { 0.0 } else { hue_of(r, g, b, max, d) };
    let s = if max == 0.0 { 0.0 } else { d / max };
    (h, s, max)
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> u32 {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let byte = |value: f32| ((value + m) * 255.0).round().clamp(0.0, 255.0) as u32;
    (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

pub(crate) fn parse_hex(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    let full = match hex.len() {
        3 => hex.chars().flat_map(|ch| [ch, ch]).collect::<String>(),
        6 => hex.to_string(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok()
}

/// Texto legible sobre el color: negro sobre claros, blanco sobre oscuros.
fn ink_on(color: u32) -> Hsla {
    let (r, g, b) = channels(color);
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if luma > 150.0 {
        gpui::black()
    } else {
        gpui::white()
    }
}

// --- Recientes ----------------------------------------------------------------

fn recents_file() -> Option<PathBuf> {
    crate::paths::file("colors.json")
}

pub fn load_recents() -> Vec<u32> {
    recents_file()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .map(|list| list.iter().filter_map(|hex| parse_hex(hex)).collect())
        .unwrap_or_default()
}

fn save_recents(recents: &[u32]) {
    let Some(path) = recents_file() else {
        return;
    };
    let list: Vec<String> = recents.iter().map(|c| format(*c, Format::Hex)).collect();
    if let Ok(raw) = serde_json::to_string(&list) {
        let _ = std::fs::write(path, raw);
    }
}

// --- La vista -------------------------------------------------------------------

actions!(
    color_picker,
    [
        Cancel, Pick, ToggleRose, CycleFormat, NudgeLeft, NudgeRight, NudgeUp, NudgeDown,
        JumpLeft, JumpRight, JumpUp, JumpDown
    ]
);

const KEY_CONTEXT: &str = "ColorPicker";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", Cancel, context),
        KeyBinding::new("enter", Pick, context),
        KeyBinding::new("r", ToggleRose, context),
        KeyBinding::new("tab", CycleFormat, context),
        KeyBinding::new("left", NudgeLeft, context),
        KeyBinding::new("right", NudgeRight, context),
        KeyBinding::new("up", NudgeUp, context),
        KeyBinding::new("down", NudgeDown, context),
        KeyBinding::new("shift-left", JumpLeft, context),
        KeyBinding::new("shift-right", JumpRight, context),
        KeyBinding::new("shift-up", JumpUp, context),
        KeyBinding::new("shift-down", JumpDown, context),
    ]);
}

pub enum ColorEvent {
    Picked { color: u32, text: String },
    Cancelled,
}

/// La rosa abierta: dónde está y el color que se edita (HSV).
struct Rose {
    at: (f32, f32),
    h: f32,
    s: f32,
    v: f32,
}

impl Rose {
    fn color(&self) -> u32 {
        hsv_to_rgb(self.h, self.s, self.v)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Plane,
    Hue,
}

pub struct ColorView {
    focus: FocusHandle,
    /// Píxel físico de la esquina (0, 0) lógica de la ventana. El cursor y la
    /// rosa van en lógico de esa ventana aunque estén en otra pantalla
    /// (`spread.rs`).
    origin: (i32, i32),
    monitors: Vec<MonitorInfo>,
    scale: f32,
    cursor: (f32, f32),
    loupe: LiveLoupe,
    format: Format,
    recents: Vec<u32>,
    rose: Option<Rose>,
    drag: Option<Drag>,
    hex: Entity<TextInput>,
    _hex_changed: Subscription,
    meter: crate::meter::Meter,
    /// macOS: hay una grabación de pantalla en curso. Solo entonces el puntero
    /// se esconde con la lupa (ver `HiddenCursor`): grabando, macOS lo pinta
    /// en lo capturado y taparía el píxel que se mide.
    #[cfg(target_os = "macos")]
    hide_pointer: bool,
    #[cfg(target_os = "macos")]
    hidden_cursor: Option<crate::win::HiddenCursor>,
}

impl EventEmitter<ColorEvent> for ColorView {}

impl Focusable for ColorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ColorView {
    pub fn new(origin: (i32, i32), scale: f32, cursor: (f32, f32), cx: &mut Context<Self>) -> Self {
        let text: Hsla = rgb(0xf0f0ea).into();
        let hex = cx.new(|cx| TextInput::new("#RRGGBB", text, text.opacity(0.5), text, cx));
        let hex_changed = cx.subscribe(&hex, |view, input, _: &text_input::Changed, cx| {
            // Escribir un HEX válido mueve la rosa a ese color.
            if let (Some(color), Some(rose)) = (parse_hex(input.read(cx).text()), view.rose.as_mut()) {
                let (h, s, v) = rgb_to_hsv(color);
                rose.h = h;
                rose.s = s;
                rose.v = v;
                cx.notify();
            }
        });
        let mut view = Self {
            focus: cx.focus_handle(),
            origin,
            monitors: monitors::enumerate(),
            scale,
            cursor,
            loupe: LiveLoupe::default(),
            format: Format::Hex,
            recents: load_recents(),
            rose: None,
            drag: None,
            hex,
            _hex_changed: hex_changed,
            meter: crate::meter::Meter::new("color"),
            #[cfg(target_os = "macos")]
            hide_pointer: false,
            #[cfg(target_os = "macos")]
            hidden_cursor: None,
        };
        view.sample();
        view
    }

    /// Píxeles de pantalla por unidad de las coordenadas del sistema: 1 en
    /// Windows (todo es físico), la escala de Retina en macOS (pantalla en
    /// puntos).
    /// En macOS, la de la pantalla bajo el cursor: puede no ser la de la
    /// ventana.
    fn density(&self) -> f32 {
        if cfg!(target_os = "macos") {
            self.monitor_under_cursor()
                .map_or(self.scale, |monitor| monitor.scale as f32)
        } else {
            1.0
        }
    }

    /// El cursor en pantalla, en coordenadas del sistema.
    fn screen_point(&self) -> (f32, f32) {
        let unit = if cfg!(target_os = "macos") { 1.0 } else { self.scale };
        (
            self.origin.0 as f32 + self.cursor.0 * unit,
            self.origin.1 as f32 + self.cursor.1 * unit,
        )
    }

    fn monitor_under_cursor(&self) -> Option<&MonitorInfo> {
        let (x, y) = self.screen_point();
        self.monitors.iter().find(|monitor| {
            let b = monitor.bounds;
            x >= b.x as f32 && x < b.right() as f32 && y >= b.y as f32 && y < b.bottom() as f32
        })
    }

    /// La pantalla del cursor en lógico de la ventana (izquierda, arriba,
    /// derecha, abajo): ahí se acomodan la lupa y la rosa.
    fn cursor_screen(&self, viewport: (f32, f32)) -> (f32, f32, f32, f32) {
        match self.monitor_under_cursor() {
            Some(monitor) if cfg!(target_os = "macos") => {
                let b = monitor.bounds;
                let (x, y) = ((b.x - self.origin.0) as f32, (b.y - self.origin.1) as f32);
                (x, y, x + b.width as f32, y + b.height as f32)
            }
            _ => (0.0, 0.0, viewport.0, viewport.1),
        }
    }

    fn physical(&self, (x, y): (f32, f32)) -> (i32, i32) {
        let unit = self.scale / self.density();
        (
            self.origin.0 + (x * unit).floor() as i32,
            self.origin.1 + (y * unit).floor() as i32,
        )
    }

    /// El píxel de pantalla bajo el cursor: la clave de cada lectura.
    fn pixel(&self) -> (i32, i32) {
        let k = self.density();
        let (sx, sy) = self.screen_point();
        ((sx * k).floor() as i32, (sy * k).floor() as i32)
    }

    /// Los 13×13 píxeles alrededor del cursor, recién leídos. Para el clic y
    /// las flechas; al mover el mouse se lee en segundo plano.
    fn sample(&mut self) {
        let at = self.pixel();
        self.loupe.set(at, read_loupe(at, self.density()));
    }

    fn request_sample(&mut self, cx: &mut Context<Self>) {
        let (at, k) = (self.pixel(), self.density());
        self.loupe
            .request(at, move || read_loupe(at, k), |view: &mut Self| &mut view.loupe, cx);
    }

    fn under_cursor(&self) -> Option<u32> {
        let half = LOUPE_PIXELS / 2;
        let [r, g, b, _] = self.loupe.frame.as_ref()?.pixel_rgba(half, half)?;
        Some(u32::from_be_bytes([0, r, g, b]))
    }

    fn current(&self) -> Option<u32> {
        match &self.rose {
            Some(rose) => Some(rose.color()),
            None => self.under_cursor(),
        }
    }

    fn pick(&mut self, color: u32, cx: &mut Context<Self>) {
        let text = format(color, self.format);
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.recents.retain(|c| *c != color);
        self.recents.insert(0, color);
        self.recents.truncate(RECENTS_MAX);
        save_recents(&self.recents);
        cx.emit(ColorEvent::Picked { color, text });
    }

    fn on_pick(&mut self, _: &Pick, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(color) = self.current() {
            self.pick(color, cx);
        }
    }

    fn on_cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        // Con la rosa abierta, Esc vuelve a la lupa.
        if self.rose.take().is_some() {
            cx.notify();
        } else {
            cx.emit(ColorEvent::Cancelled);
        }
    }

    fn toggle_rose(&mut self, _: &ToggleRose, window: &mut Window, cx: &mut Context<Self>) {
        if self.rose.take().is_some() {
            window.focus(&self.focus, cx);
        } else {
            self.open_rose(self.under_cursor().unwrap_or(0xE5484D), window, cx);
        }
        cx.notify();
    }

    fn open_rose(&mut self, color: u32, window: &mut Window, cx: &mut Context<Self>) {
        let viewport = window.viewport_size();
        let (left, top, right, bottom) =
            self.cursor_screen((f32::from(viewport.width), f32::from(viewport.height)));
        let rose_h = rose_height();
        let x = (self.cursor.0 + LOUPE_OFFSET).min(right - ROSE_W - 8.0).max(left + 8.0);
        let y = (self.cursor.1 - rose_h / 2.0).clamp(top + 8.0, (bottom - rose_h - 8.0).max(top + 8.0));
        let (h, s, v) = rgb_to_hsv(color);
        self.rose = Some(Rose { at: (x, y), h, s, v });
        self.hex
            .update(cx, |input, cx| input.set_text(format(color, Format::Hex), cx));
    }

    fn set_rose_color(&mut self, color: u32, cx: &mut Context<Self>) {
        if let Some(rose) = self.rose.as_mut() {
            let (h, s, v) = rgb_to_hsv(color);
            rose.h = h;
            rose.s = s;
            rose.v = v;
        }
        self.hex
            .update(cx, |input, cx| input.set_text(format(color, Format::Hex), cx));
        cx.notify();
    }

    /// macOS, con ventanas espejo: el cursor se lee del sistema, porque la
    /// ventana de otra pantalla no siempre recibe los movimientos (la lupa se
    /// quedaba en la pantalla de la pill).
    #[cfg(target_os = "macos")]
    fn follow_cursor(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
            let alive = view.update(cx, |view, cx| {
                if view.rose.is_some() {
                    return;
                }
                let (x, y) = crate::win::cursor_global();
                let cursor = (x as f32 - view.origin.0 as f32, y as f32 - view.origin.1 as f32);
                if cursor != view.cursor {
                    view.cursor = cursor;
                    view.request_sample(cx);
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Mueve el cursor del sistema: las flechas clavan el píxel.
    fn nudge(&mut self, dx: i32, dy: i32, cx: &mut Context<Self>) {
        if self.rose.is_some() {
            return;
        }
        let (x, y) = self.physical(self.cursor);
        set_cursor(x + dx, y + dy);
        self.cursor = (
            self.cursor.0 + dx as f32 / self.scale,
            self.cursor.1 + dy as f32 / self.scale,
        );
        self.sample();
        cx.notify();
    }

    /// Arrastrar en el cuadro o la barra de matiz.
    fn drag_to(&mut self, p: (f32, f32), cx: &mut Context<Self>) {
        let (Some(drag), Some(rose)) = (self.drag, self.rose.as_mut()) else {
            return;
        };
        let (plane, hue) = rose_parts(rose.at);
        match drag {
            Drag::Plane => {
                rose.s = ((p.0 - plane.x) / plane.w).clamp(0.0, 1.0);
                rose.v = 1.0 - ((p.1 - plane.y) / plane.h).clamp(0.0, 1.0);
            }
            Drag::Hue => {
                rose.h = ((p.0 - hue.x) / hue.w).clamp(0.0, 1.0) * 359.0;
            }
        }
        let color = rose.color();
        self.hex
            .update(cx, |input, cx| input.set_text(format(color, Format::Hex), cx));
        cx.notify();
    }
}

/// Lee los 13×13 píxeles centrados en `center` (píxeles de pantalla). Corre
/// fuera del hilo principal.
fn read_loupe(center: (i32, i32), k: f32) -> Option<Frame> {
    let half = LOUPE_PIXELS / 2;
    let around = PhysRect::new(center.0 - half, center.1 - half, LOUPE_PIXELS as u32, LOUPE_PIXELS as u32);
    if (k - 1.0).abs() < f32::EPSILON {
        return atic_capture::engine::capture_rect_without_layered(around).ok();
    }
    // macOS: se capturan los puntos alrededor (salen a `k` píxeles por
    // punto) y se recortan los 13×13 píxeles centrados en el cursor.
    let reach = (half as f32 / k).ceil() as i32 + 1;
    let (px_, py_) = ((center.0 as f32 / k).floor() as i32, (center.1 as f32 / k).floor() as i32);
    let rect = PhysRect::new(px_ - reach, py_ - reach, (reach * 2 + 1) as u32, (reach * 2 + 1) as u32);
    atic_capture::engine::capture_rect_without_layered(rect)
        .ok()
        .and_then(|frame| frame.crop(around))
}

fn set_cursor(x: i32, y: i32) {
    crate::win::set_cursor(x, y);
}

/// Alto total de la rosa: muestra, formatos, cuadro, matiz, HEX, matices y
/// recientes.
fn rose_height() -> f32 {
    ROSE_PAD + 56.0 + 10.0 + 26.0 + 10.0 + PLANE_H + 10.0 + HUE_H + 12.0 + 28.0 + 10.0 + 18.0 + 22.0
        + 18.0
        + ROSE_PAD
}

/// El cuadro de saturación/brillo y la barra de matiz, en la ventana.
fn rose_parts(at: (f32, f32)) -> (crate::geometry::Rect, crate::geometry::Rect) {
    let inner = ROSE_W - ROSE_PAD * 2.0;
    let top = at.1 + ROSE_PAD + 56.0 + 10.0 + 26.0 + 10.0;
    let plane = crate::geometry::Rect::new(at.0 + ROSE_PAD, top, inner, PLANE_H);
    let hue = crate::geometry::Rect::new(at.0 + ROSE_PAD, top + PLANE_H + 10.0, inner, HUE_H);
    (plane, hue)
}

/// La ayuda de arriba de la pantalla. En M3 Expressive, un tooltip rico de
/// M3 con el esquema de la pill (`m3_hint`).
fn chip(text: impl Into<SharedString>) -> gpui::Div {
    if let Some(s) = crate::pill_look::content_scheme() {
        return crate::hover::m3_hint(&s, text);
    }
    div()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(8.))
        .bg(gpui::black().opacity(0.8))
        .text_color(gpui::white())
        .text_size(px(11.))
        .font_family(crate::fonts::UI)
        .child(text.into())
}

impl ColorView {
    fn render_loupe(&self, viewport: (f32, f32), shift: (f32, f32)) -> impl IntoElement {
        let side = LOUPE_PIXELS as f32 * LOUPE_CELL;
        let (_, _, right, bottom) = self.cursor_screen(viewport);
        let (cx_, cy_) = self.cursor;
        let lx = if cx_ + LOUPE_OFFSET + side + 8.0 > right {
            cx_ - LOUPE_OFFSET - side
        } else {
            cx_ + LOUPE_OFFSET
        };
        let ly = if cy_ + LOUPE_OFFSET + side + 40.0 > bottom {
            cy_ - LOUPE_OFFSET - side - 30.0
        } else {
            cy_ + LOUPE_OFFSET
        };
        let (lx, ly) = (lx - shift.0, ly - shift.1);
        let cells: Vec<Hsla> = match &self.loupe.frame {
            Some(frame) => (0..LOUPE_PIXELS * LOUPE_PIXELS)
                .map(|i| match frame.pixel_rgba(i % LOUPE_PIXELS, i / LOUPE_PIXELS) {
                    Some([r, g, b, _]) => rgb(u32::from_be_bytes([0, r, g, b])).into(),
                    None => gpui::black(),
                })
                .collect(),
            None => Vec::new(),
        };
        let color = self.under_cursor();
        let label = color.map(|c| format(c, self.format)).unwrap_or_default();
        let swatch = color.unwrap_or(0);
        // M3: el marco de la lupa en `surface_container`, el píxel en `primary`
        // y el color en una píldora.
        let m3 = crate::pill_look::content_scheme();
        let (rim, center_ink, label_radius) = match m3 {
            Some(s) => (s.surface_container, s.primary, side),
            None => (gpui::white().opacity(0.85), gpui::white(), 8.0),
        };
        div()
            .absolute()
            .left(px(lx))
            .top(px(ly))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .size(px(side))
                    .rounded(px(if m3.is_some() { 16. } else { 14. }))
                    .overflow_hidden()
                    .border_2()
                    .border_color(rim)
                    .map(|el| match m3 {
                        Some(s) => el.shadow(gpui_m3::Elevation::Level3.shadow(&s)),
                        None => el.shadow_lg(),
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds_, _, window, _| {
                                let origin = bounds_.origin;
                                for (i, color) in cells.iter().enumerate() {
                                    let col = (i as i32 % LOUPE_PIXELS) as f32;
                                    let row = (i as i32 / LOUPE_PIXELS) as f32;
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(
                                                origin.x + px(col * LOUPE_CELL),
                                                origin.y + px(row * LOUPE_CELL),
                                            ),
                                            size(px(LOUPE_CELL), px(LOUPE_CELL)),
                                        ),
                                        *color,
                                    ));
                                }
                                let center = (LOUPE_PIXELS / 2) as f32 * LOUPE_CELL;
                                window.paint_quad(outline(
                                    Bounds::new(
                                        point(origin.x + px(center), origin.y + px(center)),
                                        size(px(LOUPE_CELL), px(LOUPE_CELL)),
                                    ),
                                    center_ink,
                                    BorderStyle::Solid,
                                ));
                            },
                        )
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(label_radius))
                    .bg(rgb(swatch))
                    .text_color(ink_on(swatch))
                    .text_size(px(12.))
                    .font_family(crate::fonts::UI)
                    .child(div().flex_1().child(label))
                    .child(div().text_size(px(10.)).opacity(0.7).child(crate::i18n::t("pill.color.edit"))),
            )
    }

    fn render_rose(&self, rose: &Rose, shift: (f32, f32), cx: &mut Context<Self>) -> impl IntoElement {
        let m3 = crate::pill_look::content_scheme();
        let text: Hsla = m3.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let color = rose.color();
        let (plane, hue) = rose_parts(rose.at);
        let pure = hsv_to_rgb(rose.h, 1.0, 1.0);
        // M3: los formatos son un grupo de botones conectado (mismo alto: la
        // rosa se ubica con medidas fijas, `rose_parts`).
        let format_button = |id: &'static str, index: usize, fmt: Format, active: bool| {
            let el = div()
                .id(id)
                .flex_1()
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .text_size(px(11.))
                .cursor_pointer()
                .child(fmt.label())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.format = fmt;
                    cx.notify();
                }));
            match m3 {
                Some(s) => el.fx_cx(SharedString::from(format!("{id}-fx")), move |el, h, window, cx| {
                    let chosen = active.then_some((s.secondary_container, s.on_secondary_container));
                    crate::hover::m3_connected(el, h, (index, 3), chosen, 26.0, &s, window, cx)
                        .0
                        .font_weight(gpui::FontWeight::MEDIUM)
                }),
                None => el.hover_bg(
                    SharedString::from(format!("{id}-fx")),
                    text.opacity(if active { 0.16 } else { 0.0 }),
                    text.opacity(if active { 0.18 } else { 0.09 }),
                ),
            }
        };
        let swatch = |id: (&'static str, usize), c: u32| {
            let el = div()
                .id(id)
                .size(px(18.))
                .relative()
                .cursor_pointer()
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.set_rose_color(c, cx)));
            // M3: la del color de ahora es una galleta (Cookie).
            if m3.is_some() {
                return el.fx((id.0, id.1 + 10_000), move |el, h| {
                    el.child(crate::hover::m3_swatch((id.0, id.1 + 20_000), rgb(c).into(), c == color, 18.0, h))
                });
            }
            // Como `.op-swatch` en la web: crece con el cursor sin mover a
            // las vecinas (el círculo se sale de su casilla).
            el.fx((id.0, id.1 + 10_000), move |el, h| {
                    let grow = 1.3 * h.t - 1.0 * h.press;
                    el.child(
                        div()
                            .absolute()
                            .inset(px(-grow))
                            .rounded(px(9. + grow))
                            .bg(rgb(c))
                            .border_1()
                            .border_color(gpui::white().opacity(0.25 + 0.2 * h.t)),
                    )
                })
        };
        let hues: Vec<_> = (0..12)
            .map(|i| swatch(("color-hue", i), hsv_to_rgb(i as f32 * 30.0, 0.85, 0.95)).into_any_element())
            .collect();
        let recents: Vec<_> = self
            .recents
            .iter()
            .enumerate()
            .map(|(i, &c)| swatch(("color-recent", i), c).into_any_element())
            .collect();
        let s_marker = (plane.x + rose.s * plane.w, plane.y + (1.0 - rose.v) * plane.h);
        let h_marker = hue.x + rose.h / 359.0 * hue.w;

        div()
            .id("color-rose")
            .absolute()
            .left(px(rose.at.0 - shift.0))
            .top(px(rose.at.1 - shift.1))
            .w(px(ROSE_W))
            .p(px(ROSE_PAD))
            .flex()
            .flex_col()
            .gap(px(10.))
            // M3: una tarjeta de diálogo (`surface_container`, esquinas XL,
            // elevación 3).
            .map(|el| match m3 {
                Some(s) => el.rounded(gpui_m3::corner::XL).bg(s.surface_container).shadow(gpui_m3::Elevation::Level3.shadow(&s)),
                None => el.rounded(px(18.)).bg(rgb(0x1a1a18)).shadow_lg(),
            })
            .font_family(crate::fonts::UI)
            .text_color(text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Muestra grande: un clic copia.
            .child(
                div()
                    .id("color-big")
                    .h(px(56.))
                    .rounded(if m3.is_some() { gpui_m3::corner::L } else { px(12.) })
                    .bg(rgb(color))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(ink_on(color))
                    .cursor_pointer()
                    .child(div().text_size(px(14.)).child(format(color, self.format)))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.pick(color, cx)))
                    .fx("color-big-fx", move |el, h| {
                        // Con el cursor encima dice que el clic también copia.
                        el.opacity(1.0 - 0.1 * h.press).child(
                            div()
                                .text_size(px(11.))
                                .opacity(0.75 + 0.25 * h.t)
                                .child(if h.t > 0.5 { crate::i18n::t("pill.color.clickCopy") } else { crate::i18n::t("pill.color.enterCopy") }),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .when(m3.is_some(), |el| el.gap(px(2.)))
                    .child(format_button("color-hex", 0, Format::Hex, self.format == Format::Hex))
                    .child(format_button("color-rgb", 1, Format::Rgb, self.format == Format::Rgb))
                    .child(format_button("color-hsl", 2, Format::Hsl, self.format == Format::Hsl)),
            )
            // Cuadro: blanco → matiz a lo ancho, transparente → negro a lo alto.
            .child(
                div()
                    .id("color-plane")
                    .relative()
                    .h(px(PLANE_H))
                    // M3: concéntrico con la tarjeta (XL menos su margen de 12).
                    .rounded(px(if m3.is_some() { 16. } else { 10. }))
                    .overflow_hidden()
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(gpui::white(), 0.),
                        linear_color_stop(rgb(pure), 1.),
                    ))
                    .cursor(CursorStyle::Crosshair)
                    .child(div().absolute().size_full().bg(linear_gradient(
                        180.,
                        linear_color_stop(gpui::black().opacity(0.), 0.),
                        linear_color_stop(gpui::black(), 1.),
                    )))
                    .child(
                        div()
                            .absolute()
                            .left(px(s_marker.0 - plane.x - 7.0))
                            .top(px(s_marker.1 - plane.y - 7.0))
                            .size(px(14.))
                            .rounded(px(7.))
                            .border_2()
                            .border_color(gpui::white())
                            .shadow_md(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            view.drag = Some(Drag::Plane);
                            view.drag_to(shifted(event.position, shift), cx);
                        }),
                    ),
            )
            // Matiz: 60 franjas, GPUI solo hace degradados de dos paradas.
            .child(
                div()
                    .id("color-hue")
                    .relative()
                    .h(px(HUE_H))
                    .rounded(px(7.))
                    .overflow_hidden()
                    .flex()
                    .children((0..60).map(|i| {
                        div()
                            .flex_1()
                            .h_full()
                            .bg(rgb(hsv_to_rgb(i as f32 * 6.0, 1.0, 1.0)))
                    }))
                    .child(
                        div()
                            .absolute()
                            .left(px(h_marker - hue.x - 3.0))
                            .top(px(0.))
                            .w(px(6.))
                            .h_full()
                            .rounded(px(3.))
                            .border_2()
                            .border_color(gpui::white()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            view.drag = Some(Drag::Hue);
                            view.drag_to(shifted(event.position, shift), cx);
                        }),
                    ),
            )
            .child(
                div()
                    .h(px(28.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(m3.map_or(text.opacity(0.07), |s| s.surface_container_highest))
                    .text_size(px(12.))
                    .child(div().text_size(px(10.)).opacity(0.6).child("HEX"))
                    .child(div().flex_1().child(self.hex.clone())),
            )
            .child(div().flex().justify_between().children(hues))
            .child(div().text_size(px(10.)).opacity(0.6).child(crate::i18n::t("pill.color.recent")))
            .child(div().flex().gap(px(6.)).h(px(18.)).children(recents))
    }
}

/// Un punto de la ventana en lógico del overlay (`spread.rs`).
fn shifted(p: gpui::Point<gpui::Pixels>, shift: (f32, f32)) -> (f32, f32) {
    (f32::from(p.x) + shift.0, f32::from(p.y) + shift.1)
}

impl Render for ColorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::spread::Spread::render_at(self, (0.0, 0.0), window, cx)
    }
}

impl crate::spread::Spread for ColorView {
    fn render_at(&mut self, shift: (f32, f32), window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.meter.frame(Instant::now());
        // Grabando, la lupa ya marca el píxel y el puntero se esconde; con la
        // rosa abierta vuelve.
        #[cfg(target_os = "macos")]
        {
            let hide = self.hide_pointer && self.rose.is_none();
            if hide != self.hidden_cursor.is_some() {
                self.hidden_cursor = hide.then(crate::win::HiddenCursor::new);
            }
        }
        let viewport = window.viewport_size();
        let viewport = (f32::from(viewport.width), f32::from(viewport.height));
        let hint = if self.rose.is_some() {
            crate::i18n::t("pill.color.roseHint")
        } else {
            crate::i18n::t("pill.color.hint")
        };
        div()
            .id("color")
            .track_focus(&self.focus)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::on_pick))
            .on_action(cx.listener(Self::on_cancel))
            .on_action(cx.listener(Self::toggle_rose))
            .on_action(cx.listener(|view, _: &CycleFormat, _, cx| {
                view.format = view.format.next();
                cx.notify();
            }))
            .on_action(cx.listener(|v, _: &NudgeLeft, _, cx| v.nudge(-1, 0, cx)))
            .on_action(cx.listener(|v, _: &NudgeRight, _, cx| v.nudge(1, 0, cx)))
            .on_action(cx.listener(|v, _: &NudgeUp, _, cx| v.nudge(0, -1, cx)))
            .on_action(cx.listener(|v, _: &NudgeDown, _, cx| v.nudge(0, 1, cx)))
            .on_action(cx.listener(|v, _: &JumpLeft, _, cx| v.nudge(-10, 0, cx)))
            .on_action(cx.listener(|v, _: &JumpRight, _, cx| v.nudge(10, 0, cx)))
            .on_action(cx.listener(|v, _: &JumpUp, _, cx| v.nudge(0, -10, cx)))
            .on_action(cx.listener(|v, _: &JumpDown, _, cx| v.nudge(0, 10, cx)))
            .size_full()
            .relative()
            .cursor(CursorStyle::Crosshair)
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                let p = shifted(event.position, shift);
                if view.drag.is_some() {
                    view.drag_to(p, cx);
                } else if view.rose.is_none() {
                    // La lupa sigue al tiro; sus píxeles llegan después.
                    view.cursor = p;
                    view.request_sample(cx);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, cx| {
                    view.drag = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if view.rose.is_some() {
                        // Fuera de la rosa: tomar el color de ahí y seguir
                        // editando.
                        view.cursor = shifted(event.position, shift);
                        view.sample();
                        if let Some(color) = view.under_cursor() {
                            view.set_rose_color(color, cx);
                        }
                        window.focus(&view.focus, cx);
                    } else {
                        // Leído en el punto del clic, no lo último que llegó.
                        view.cursor = shifted(event.position, shift);
                        view.sample();
                        if let Some(color) = view.under_cursor() {
                            view.pick(color, cx);
                        }
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(ColorEvent::Cancelled)),
            )
            .when(self.rose.is_none(), |el| el.child(self.render_loupe(viewport, shift)))
            .when_some(self.rose.as_ref(), |el, rose| el.child(self.render_rose(rose, shift, cx)))
            .child(
                div()
                    .absolute()
                    .top(px(10.))
                    .left_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(chip(hint)),
            )
            .into_any_element()
    }
}

// --- En la pill -----------------------------------------------------------------

impl crate::Pill {
    pub(crate) fn start_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Abierto, el mismo atajo lo cierra: si se perdió el foco y Esc no le
        // llega, esta es la salida (la ventana toma todos los clics).
        if let Some(view) = self.color.clone() {
            view.update(cx, |_, cx| cx.emit(ColorEvent::Cancelled));
            return;
        }
        if self.capture.is_some() || self.board.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        if !crate::platform::permissions::ensure_screen_capture() {
            return;
        }
        let now = Instant::now();
        self.close_wheel();
        self.close_panel(false, cx);
        self.peek.set(0.0, now);
        self.strip.set(0.0, now);
        let previous = crate::paste::foreground_target();
        // Píxel físico de la esquina lógica (0, 0) de la ventana.
        let scale = self.scale_factor;
        let all = monitors::enumerate();
        let monitor = all
            .iter()
            .find(|monitor| monitor.is_primary)
            .or(all.first())
            .map(|monitor| monitor.bounds)
            .unwrap_or(PhysRect::new(0, 0, 0, 0));
        // En macOS la pantalla va en puntos: lo lógico ya es eso.
        let unit = if cfg!(target_os = "macos") { 1.0 } else { scale };
        // La esquina de la ventana en pantalla: la del monitor donde está la
        // pill, no la del principal (con dos pantallas leía la otra).
        let origin = self.overlay.as_ref().and_then(|overlay| overlay.origin()).unwrap_or((
            monitor.x - (self.monitor.x * unit).round() as i32,
            monitor.y - (self.monitor.y * unit).round() as i32,
        ));
        let cursor = self.cursor.unwrap_or_default();
        let view = cx.new(|cx| ColorView::new(origin, scale, cursor, cx));
        #[cfg(target_os = "macos")]
        {
            let recording = self.screen_rec.active();
            view.update(cx, |view, _| view.hide_pointer = recording);
        }
        self.color_events = Some(cx.subscribe(&view, move |pill, _, event: &ColorEvent, cx| {
            pill.end_color(event, previous, cx)
        }));
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_passthrough(false);
            overlay.set_focusable(true);
        }
        window.focus(&view.focus_handle(cx), cx);
        // En macOS la ventana no pasa a las otras pantallas: espejos ahí.
        #[cfg(target_os = "macos")]
        {
            self.mirrors = crate::spread::Mirrors::open(&view, origin, cx);
            if self.mirrors.is_open() {
                view.update(cx, |view, cx| view.follow_cursor(cx));
            }
        }
        self.color = Some(view);
        cx.notify();
    }

    fn end_color(
        &mut self,
        event: &ColorEvent,
        previous: Option<crate::paste::Target>,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.color.take() else {
            return;
        };
        // El puntero vuelve al tiro, sin esperar a que se suelte la vista.
        #[cfg(target_os = "macos")]
        view.update(cx, |view, _| view.hidden_cursor = None);
        #[cfg(not(target_os = "macos"))]
        let _ = view;
        self.mirrors.close(cx);
        self.color_events = None;
        self.settle_after_tool();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_focusable(false);
        }
        if let Some(target) = previous {
            crate::paste::force_foreground(target);
        }
        if let ColorEvent::Picked { color, text } = event {
            println!("color: {text} copiado");
            // Cuelga del notch con la burbuja, como vista previa del color.
            let (r, g, b) = channels(*color);
            let entry = crate::clipboard::Entry::new(
                0,
                "color".into(),
                crate::clipboard::Content::Color(text.clone().into(), rgb(u32::from_be_bytes([0, r, g, b])).into()),
                &crate::i18n::tf("pill.color.copied", &[("text", &text)]),
            );
            self.toast = Some((entry, Instant::now() + std::time::Duration::from_millis(1800)));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatos() {
        assert_eq!(format(0xE5484D, Format::Hex), "#E5484D");
        assert_eq!(format(0xE5484D, Format::Rgb), "rgb(229, 72, 77)");
        assert_eq!(format(0xFFFFFF, Format::Hsl), "hsl(0, 0%, 100%)");
        assert_eq!(format(0x00FF00, Format::Hsl), "hsl(120, 100%, 50%)");
    }

    #[test]
    fn hsv_ida_y_vuelta() {
        for color in [0xE5484D, 0x30A46C, 0x3E8BFF, 0x111111, 0xFFD60A] {
            let (h, s, v) = rgb_to_hsv(color);
            assert_eq!(hsv_to_rgb(h, s, v), color, "{color:06X}");
        }
    }

    #[test]
    fn hex_corto_y_largo() {
        assert_eq!(parse_hex("#abc"), Some(0xAABBCC));
        assert_eq!(parse_hex("E5484D"), Some(0xE5484D));
        assert_eq!(parse_hex("#12"), None);
    }
}
