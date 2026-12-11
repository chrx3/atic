//! Pizarra: dibujar sobre la pantalla congelada.
//!
//! Lo que mejora respecto de la de Atic (un canvas de WebView):
//! - Cada movimiento no redibuja el pantallazo: la foto es una textura y solo
//!   se arman los trazos, a la frecuencia de la pantalla.
//! - Trazos suavizados (Chaikin) con puntas y uniones redondas.
//! - Borrador por trazo y «limpiar todo», que Atic no tiene.
//! - Shift: líneas a 45°, cuadrados y círculos.
//! - La exportación la compone Rust (`tiny-skia`) con las mismas primitivas
//!   que se ven en pantalla, a resolución física: sin base64 ni canvas.
//! - Texto (T): se escribe con el editor de Flip (`TextArea`) y queda como
//!   una forma más; las letras salen de los contornos de Segoe UI
//!   (`ttf-parser`), así que se ven igual en pantalla y en el PNG.

use std::time::{Duration, Instant};

use std::sync::{Arc, OnceLock};

use atic_capture::Frame;
use gpui::{
    actions, canvas, div, img, point, prelude::*, px, rgb, svg, App, ClickEvent, ClipboardItem, Context,
    CursorStyle, Entity, EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, PathStyle, Pixels, Point,
    RenderImage, SharedString, Subscription, Window,
};
use gpui::{LineCap, LineJoin};

use crate::capture::{self, Frozen, Saved};
use crate::hover::{tool_tip as tip, HoverExt, M3Tone};
use crate::i18n::{t, tf};
use crate::photo_editor::{self, compose as photo, StyleEvent, StylePanel};
use crate::text_area::TextArea;
use crate::text_select::{self, Mapping, TextHost, TextLayer};

/// «Pizarra» en la tira y la rueda.
pub const TOOL: usize = 6;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Tool {
    /// Tomar una figura: moverla, borrarla o duplicarla.
    Select,
    /// Recortar: lo de fuera del recuadro no sale al exportar.
    Crop,
    Pen,
    Highlight,
    Line,
    Arrow,
    /// Flecha curva: se dobla hacia donde pasa el arrastre.
    Curve,
    Rect,
    Ellipse,
    /// Pasos numerados: cada clic pone el siguiente número.
    Step,
    /// Tapa lo que hay en el recuadro con bloques de su color promedio.
    Pixelate,
    /// Oscurece todo menos los recuadros marcados.
    Focus,
    /// Copia el texto que hay en el recuadro (OCR); no deja nada dibujado.
    Grab,
    /// Elegir texto de la foto como en un documento y copiarlo
    /// (`text_select.rs`); no dibuja.
    SelectText,
    Text,
    /// Globo de diálogo: se arrastra desde lo que señala hasta donde va el
    /// texto, que queda en una etiqueta con colita.
    Bubble,
    /// Lupa: un círculo que muestra al doble lo que tiene debajo.
    Magnify,
    /// Medir: una línea con su largo en píxeles de la foto.
    Ruler,
    /// Cuentagotas: toma el color de la foto (no dibuja).
    Picker,
    /// Sellos de emoji a color: cada clic pone el elegido.
    Emoji,
    Eraser,
}

/// El tercer campo es la CLAVE del tooltip (`nombre · tecla`): se traduce con `t` al mostrarlo.
pub(crate) const TOOLS: [(Tool, &str, &str); 20] = [
    (
        Tool::Select,
        "icons/mouse-pointer-2.svg",
        if cfg!(target_os = "macos") { "pill.board.tool.selectMac" } else { "pill.board.tool.selectWin" },
    ),
    (Tool::Crop, "icons/crop.svg", "pill.board.tool.crop"),
    (Tool::Pen, "icons/pencil.svg", "pill.board.tool.pen"),
    (Tool::Highlight, "icons/highlighter.svg", "pill.board.tool.highlight"),
    (Tool::Line, "icons/line.svg", "pill.board.tool.line"),
    (Tool::Arrow, "icons/arrow-up-right.svg", "pill.board.tool.arrow"),
    (Tool::Curve, "icons/arrow-curve.svg", "pill.board.tool.curve"),
    (Tool::Rect, "icons/square.svg", "pill.board.tool.rect"),
    (Tool::Ellipse, "icons/circle.svg", "pill.board.tool.ellipse"),
    (Tool::Step, "icons/step.svg", "pill.board.tool.step"),
    (Tool::Text, "icons/type.svg", "pill.board.tool.text"),
    (Tool::Bubble, "icons/bubble.svg", "pill.board.tool.bubble"),
    (Tool::Emoji, "icons/smile.svg", "pill.board.tool.emoji"),
    (Tool::Pixelate, "icons/pixelate.svg", "pill.board.tool.pixelate"),
    (Tool::Focus, "icons/focus.svg", "pill.board.tool.focus"),
    (Tool::Magnify, "icons/magnify.svg", "pill.board.tool.magnify"),
    (Tool::Ruler, "icons/ruler.svg", "pill.board.tool.ruler"),
    (Tool::SelectText, "icons/scan-text.svg", "pill.board.tool.selectText"),
    (Tool::Picker, "icons/pipette.svg", "pill.board.tool.picker"),
    (Tool::Eraser, "icons/eraser.svg", "pill.board.tool.eraser"),
];

/// Un botón de la barra: junta herramientas que sirven para lo mismo, abre un
/// menú con ellas y muestra la última que se usó.
pub(crate) struct Group {
    pub id: &'static str,
    /// CLAVE del nombre escrito al lado del ícono (los que se buscan por nombre).
    pub label: Option<&'static str>,
    pub tip: &'static str,
    pub tools: &'static [Tool],
    /// Un ícono fijo; si no, el de la última herramienta del grupo.
    pub icon: Option<&'static str>,
    /// «Detectar datos» va en el menú de Ocultar, aunque no es una herramienta.
    pub hide: bool,
}

/// La guía de primera vez de la Pizarra (`coach.rs`).
static GUIDE: crate::coach::Guide = crate::coach::Guide {
    id: "board",
    marks: &[
        crate::coach::Mark { anchor: "board.tools", title: "pill.coach.board.tools.title", body: "pill.coach.board.tools.body" },
        crate::coach::Mark { anchor: "board.hide", title: "pill.coach.board.hide.title", body: "pill.coach.board.hide.body" },
        crate::coach::Mark { anchor: "board.done", title: "pill.coach.board.done.title", body: "pill.coach.board.done.body" },
    ],
};

/// La guía de primera vez del editor de capturas (Editar del estante): la
/// Pizarra con el panel de estilo (`photo_editor/`).
static PHOTO_GUIDE: crate::coach::Guide = crate::coach::Guide {
    id: "photo",
    marks: &[
        crate::coach::Mark { anchor: "photo.style", title: "pill.coach.photo.style.title", body: "pill.coach.photo.style.body" },
        crate::coach::Mark { anchor: "board.tools", title: "pill.coach.photo.tools.title", body: "pill.coach.photo.tools.body" },
        crate::coach::Mark {
            anchor: "photo.text",
            title: "pill.coach.photo.text.title",
            body: if cfg!(target_os = "macos") { "pill.coach.photo.text.bodyMac" } else { "pill.coach.photo.text.body" },
        },
        crate::coach::Mark { anchor: "photo.finish", title: "pill.coach.photo.finish.title", body: "pill.coach.photo.finish.body" },
    ],
};

pub(crate) const GROUPS: [Group; 8] = [
    Group { id: "board-g-select", label: None, icon: None, tip: "", tools: &[Tool::Select], hide: false },
    Group { id: "board-g-draw", label: None, icon: None, tip: "pill.board.group.tipDraw", tools: &[Tool::Pen, Tool::Highlight], hide: false },
    Group {
        id: "board-g-shapes",
        label: None,
        icon: None,
        tip: "pill.board.group.tipShapes",
        tools: &[Tool::Arrow, Tool::Curve, Tool::Line, Tool::Rect, Tool::Ellipse],
        hide: false,
    },
    Group { id: "board-g-write", label: None, icon: None, tip: "pill.board.group.tipWrite", tools: &[Tool::Text, Tool::Bubble, Tool::Step], hide: false },
    Group {
        id: "board-g-hide",
        label: Some("pill.board.group.hide"),
        icon: Some("icons/eye-off.svg"),
        tip: "pill.board.group.tipHide",
        tools: &[Tool::Pixelate],
        hide: true,
    },
    Group {
        id: "board-g-text",
        label: Some("pill.board.group.copyText"),
        icon: None,
        tip: "pill.board.group.tipText",
        tools: &[Tool::SelectText],
        hide: false,
    },
    Group {
        id: "board-g-more",
        label: None,
        icon: None,
        tip: "pill.board.group.tipMore",
        tools: &[Tool::Focus, Tool::Magnify, Tool::Ruler, Tool::Picker, Tool::Emoji],
        hide: false,
    },
    Group { id: "board-g-eraser", label: None, icon: None, tip: "", tools: &[Tool::Eraser], hide: false },
];

/// Qué hace cada herramienta, en el menú de su grupo.
fn tool_help(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => t("pill.board.help.select"),
        Tool::Crop => t("pill.board.help.crop"),
        Tool::Pen => t("pill.board.help.pen"),
        Tool::Highlight => t("pill.board.help.highlight"),
        Tool::Arrow => t("pill.board.help.arrow"),
        Tool::Curve => t("pill.board.help.curve"),
        Tool::Line => t("pill.board.help.line"),
        Tool::Rect => t("pill.board.help.rect"),
        Tool::Ellipse => t("pill.board.help.ellipse"),
        Tool::Text => t("pill.board.help.text"),
        Tool::Bubble => t("pill.board.help.bubble"),
        Tool::Step => t("pill.board.help.step"),
        Tool::Pixelate => t("pill.board.help.pixelate"),
        Tool::Focus => t("pill.board.help.focus"),
        Tool::Magnify => t("pill.board.help.magnify"),
        Tool::Ruler => t("pill.board.help.ruler"),
        Tool::Picker => t("pill.board.help.picker"),
        Tool::Emoji => t("pill.board.help.emoji"),
        Tool::Grab | Tool::SelectText => t("pill.board.help.selectText"),
        Tool::Eraser => t("pill.board.help.eraser"),
    }
}

/// El nombre de una herramienta y su tecla, de su etiqueta en `TOOLS`.
fn tool_name(tool: Tool) -> (&'static str, &'static str) {
    let label = TOOLS.iter().find(|(t, ..)| *t == tool).map_or("", |(_, _, label)| t(*label));
    let mut parts = label.split(" · ");
    (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
}

fn tool_icon(tool: Tool) -> &'static str {
    TOOLS.iter().find(|(t, ..)| *t == tool).map_or("icons/pencil.svg", |(_, icon, _)| *icon)
}

/// La letra de los textos.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Font {
    #[default]
    Sans,
    Mono,
    Hand,
}

impl Font {
    const ALL: [Font; 3] = [Font::Sans, Font::Mono, Font::Hand];

    /// La familia para el editor (GPUI) y los archivos para dibujarla.
    fn family(self) -> &'static str {
        match self {
            Font::Sans => crate::fonts::BOARD_SANS,
            Font::Mono => crate::fonts::MONO_ALT,
            Font::Hand => crate::fonts::HAND,
        }
    }

    fn files(self) -> Vec<std::path::PathBuf> {
        crate::fonts::files(match self {
            Font::Sans => crate::fonts::Kind::Sans,
            Font::Mono => crate::fonts::Kind::Mono,
            Font::Hand => crate::fonts::Kind::Hand,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Font::Sans => t("pill.board.font.normal"),
            Font::Mono => t("pill.board.font.mono"),
            Font::Hand => t("pill.board.font.hand"),
        }
    }
}

/// Lo que cambia el aspecto de una figura además del color y el grosor.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Style {
    /// Trazo punteado (líneas, flechas, figuras).
    #[serde(default)]
    pub dashed: bool,
    /// Una sombra suave debajo: se despega de la foto.
    #[serde(default)]
    pub shadow: bool,
    #[serde(default)]
    pub font: Font,
}

/// Cómo van rectángulos, elipses y textos: solo el borde (o la letra), llenos
/// del color, o con un relleno suave y el borde encima. En un texto, lleno es
/// una etiqueta: el fondo del color y la letra en blanco o negro.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Fill {
    #[default]
    Outline,
    Solid,
    Soft,
}

impl Fill {
    fn next(self) -> Self {
        match self {
            Fill::Outline => Fill::Solid,
            Fill::Solid => Fill::Soft,
            Fill::Soft => Fill::Outline,
        }
    }
}

/// La transparencia del relleno suave.
const SOFT_ALPHA: f32 = 0.25;
/// El fondo suave de un texto: oscuro y translúcido, para que la letra de
/// color se lea sobre cualquier imagen (un tinte del mismo color no se leía).
const SOFT_TEXT_BG: (u32, f32) = (0x111111, 0.6);
/// El radio de las esquinas de los rectángulos.
const RECT_RADIUS: f32 = 6.0;
/// El radio de los pasos numerados según el grosor.
const STEP_RADII: [f32; 3] = [11.0, 14.0, 19.0];
/// Lo que se separa el fondo de un texto de sus letras.
const LABEL_PAD: (f32, f32) = (8.0, 3.0);
/// El lado de cada bloque al pixelar, en píxeles lógicos.
const PIXEL_BLOCK: f32 = 12.0;
/// Cuánto se oscurece lo que queda fuera del foco.
const FOCUS_DIM: f32 = 0.55;
/// Lo que dura un aviso («Texto copiado») en lugar de la ayuda.
const NOTICE_FOR: Duration = Duration::from_millis(2600);
/// Cuánto agranda la lupa.
const MAGNIFY_ZOOM: f32 = 2.0;
/// La sombra: cuánto se corre y qué tan oscura.
const SHADOW_OFFSET: (f32, f32) = (2.0, 3.0);
const SHADOW_ALPHA: f32 = 0.35;

/// El recuadro `(x0, y0, x1, y1)` de la pizarra recortado de la foto, en
/// BGRA, para el OCR. Si es bajo se agranda al doble: el OCR de Windows lee
/// mal las letras chicas. `None` si casi no tiene tamaño.
fn crop(photo: &Frame, (x0, y0, x1, y1): (f32, f32, f32, f32), scale: f32) -> Option<(u32, u32, Vec<u8>)> {
    let clamp = |v: f32, max: u32| (v * scale).round().clamp(0.0, max as f32) as u32;
    let (x0, y0) = (clamp(x0, photo.width()), clamp(y0, photo.height()));
    let (x1, y1) = (clamp(x1, photo.width()), clamp(y1, photo.height()));
    let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if w < 8 || h < 8 {
        return None;
    }
    let zoom = if h < 120 { 2 } else { 1 };
    let stride = photo.width() as usize * 4;
    let mut out = Vec::with_capacity((w * h * 4 * zoom * zoom) as usize);
    for y in 0..h * zoom {
        let row = (y0 + y / zoom) as usize * stride;
        for x in 0..w * zoom {
            let i = row + (x0 + x / zoom) as usize * 4;
            out.extend_from_slice(&photo.bgra[i..i + 4]);
        }
    }
    Some((w * zoom, h * zoom, out))
}

/// Rojo por defecto, como Atic.
pub(crate) const COLORS: [u32; 7] = [
    0xE5484D, 0xF5A524, 0xFFD60A, 0x30A46C, 0x3E8BFF, 0xFFFFFF, 0x111111,
];
/// Grosor lógico; el resaltador va 4 veces más ancho.
const WIDTHS: [f32; 3] = [2.5, 4.5, 8.0];
/// El tamaño de la letra según el grosor elegido.
const TEXT_SIZES: [f32; 3] = [18.0, 26.0, 40.0];
/// El alto de cada línea de texto, en veces el tamaño de la letra.
const TEXT_LINE: f32 = 1.3;
/// Hasta dónde llega una línea antes de saltar, si la imagen deja.
const TEXT_WRAP_MAX: f32 = 720.0;
const TEXT_WRAP_MIN: f32 = 60.0;
const HIGHLIGHT_WIDTH: f32 = 4.0;
const HIGHLIGHT_ALPHA: f32 = 0.35;
/// Distancia mínima entre puntos del lápiz: un arrastre lento no mete cientos.
const MIN_STEP: f32 = 2.5;
/// El segundo Esc dentro de este rato descarta lo dibujado.
const CLOSE_ARM: Duration = Duration::from_millis(1600);

const BAR_H: f32 = 44.0;
/// Pasos que se pueden deshacer (como `UNDO_MAX` de Flip).
const UNDO_MAX: usize = 50;
/// Ancho aproximado de la barra, para centrarla bajo una captura.
const TOOLBAR_W: f32 = 1400.0;
pub(crate) const BUTTON: f32 = 34.0;
/// El texto y los íconos de la barra, sobre `CARD`.
pub(crate) const INK: u32 = 0xf0f0ea;
/// El fondo de las islas y los paneles: el de la tarjeta oscura de Flip.
pub(crate) const CARD: u32 = 0x1e1e1c;

/// Los colores de la barra y de sus paneles: con la pill en Atic, los de
/// siempre (`INK` sobre `CARD`, `scheme` en `None`); en M3 Expressive, el
/// esquema de la pill, para que combine con lo que se eligió en Apariencia.
#[derive(Clone, Copy)]
pub(crate) struct Colors {
    pub scheme: Option<gpui_m3::Scheme>,
}

impl Colors {
    pub(crate) fn current() -> Self {
        Self { scheme: crate::pill_look::content_scheme() }
    }

    /// El lado de los botones de la barra.
    pub(crate) fn button(self) -> f32 {
        if self.scheme.is_some() {
            crate::hover::M3_TOOL
        } else {
            BUTTON
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Shape {
    pub tool: Tool,
    pub color: u32,
    /// El grosor del trazo; en un texto, el tamaño de la letra.
    pub width: f32,
    /// En un texto: la esquina de arriba a la izquierda y, en el segundo, el
    /// borde derecho donde salta de línea.
    pub points: Vec<(f32, f32)>,
    /// Lo escrito, en un texto; el número, en un paso; vacío en lo demás.
    pub text: String,
    /// Rectángulo, elipse y texto: borde, lleno o suave.
    pub fill: Fill,
    /// Punteado, sombra y letra. Lo guardado antes de que existiera vale lo
    /// de siempre.
    #[serde(default)]
    pub style: Style,
}

/// Lo que se dibuja, igual en pantalla y en el PNG.
#[derive(Debug, PartialEq)]
pub enum Prim {
    Stroke {
        points: Vec<(f32, f32)>,
        width: f32,
        closed: bool,
    },
    /// Un relleno, con su propia transparencia (la del relleno suave).
    Fill(Vec<(f32, f32)>, f32),
    Dot((f32, f32), f32),
}

/// Blanco o negro, lo que se lee sobre `color`.
fn contrast(color: u32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes();
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if luma > 160.0 {
        0x111111
    } else {
        0xFFFFFF
    }
}

/// Un rectángulo con las esquinas redondeadas, como polígono (cada esquina
/// en arcos cortos).
fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) -> Vec<(f32, f32)> {
    let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    let corners = [
        ((x1 - r, y0 + r), -std::f32::consts::FRAC_PI_2),
        ((x1 - r, y1 - r), 0.0),
        ((x0 + r, y1 - r), std::f32::consts::FRAC_PI_2),
        ((x0 + r, y0 + r), std::f32::consts::PI),
    ];
    let mut points = Vec::with_capacity(4 * 7);
    for (center, start) in corners {
        for i in 0..=6 {
            let t = start + i as f32 / 6.0 * std::f32::consts::FRAC_PI_2;
            points.push((center.0 + r * t.cos(), center.1 + r * t.sin()));
        }
    }
    points
}

/// El contorno de una figura, según su relleno: lleno es solo el relleno;
/// suave, el relleno transparente con el borde encima; borde, solo el borde.
fn filled(points: Vec<(f32, f32)>, width: f32, fill: Fill) -> Vec<Prim> {
    match fill {
        Fill::Solid => vec![Prim::Fill(points, 1.0)],
        Fill::Soft => vec![
            Prim::Fill(points.clone(), SOFT_ALPHA),
            Prim::Stroke { points, width, closed: true },
        ],
        Fill::Outline => vec![Prim::Stroke { points, width, closed: true }],
    }
}

/// El punto por donde pasa la flecha curva: el del arrastre más lejos de la
/// recta entre los extremos. Si el arrastre fue recto, se dobla igual un poco
/// (hacia la izquierda de la dirección), para que se note que es curva.
fn curve_through(points: &[(f32, f32)]) -> (f32, f32) {
    let (a, b) = (points[0], points[points.len() - 1]);
    let far = points
        .iter()
        .copied()
        .max_by(|p, q| segment_distance(*p, a, b).total_cmp(&segment_distance(*q, a, b)))
        .unwrap_or(a);
    if segment_distance(far, a, b) >= 6.0 {
        return far;
    }
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    (mid.0 + dy * 0.2, mid.1 - dx * 0.2)
}

/// La curva cuadrática que pasa por `a`, `m` (a la mitad) y `b`, en puntos.
fn quad_points(a: (f32, f32), m: (f32, f32), b: (f32, f32)) -> Vec<(f32, f32)> {
    // El punto de control que hace pasar la curva por `m` en t = 0,5.
    let c = (2.0 * m.0 - (a.0 + b.0) / 2.0, 2.0 * m.1 - (a.1 + b.1) / 2.0);
    (0..=40)
        .map(|i| {
            let t = i as f32 / 40.0;
            let u = 1.0 - t;
            (
                u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
                u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
            )
        })
        .collect()
}

/// La punta de una flecha que llega a `tip` desde la dirección `angle`, y
/// dónde termina el asta (dentro de la punta, para no asomar por ella).
fn arrow_head(tip: (f32, f32), angle: f32, head: f32) -> (Prim, (f32, f32)) {
    let spread = 0.45;
    let wing = |side: f32| {
        (
            tip.0 - head * (angle + side * spread).cos(),
            tip.1 - head * (angle + side * spread).sin(),
        )
    };
    let shaft_end = (tip.0 - head * 0.6 * angle.cos(), tip.1 - head * 0.6 * angle.sin());
    (Prim::Fill(vec![tip, wing(1.0), wing(-1.0)], 1.0), shaft_end)
}

impl Shape {
    /// Lo que ocupa la figura, para el recuadro de la selección:
    /// (x0, y0, x1, y1).
    fn bounds(&self) -> (f32, f32, f32, f32) {
        let first = self.points.first().copied().unwrap_or_default();
        match self.tool {
            Tool::Text => {
                let (x, y, w, h) = self.text_box();
                let (px, py) = if self.fill == Fill::Outline { (0.0, 0.0) } else { LABEL_PAD };
                (x - px, y - py, x + w + px, y + h + py)
            }
            Tool::Step => (first.0 - self.width, first.1 - self.width, first.0 + self.width, first.1 + self.width),
            Tool::Emoji => {
                let half = self.width / 2.0;
                (first.0 - half, first.1 - half, first.0 + half, first.1 + half)
            }
            Tool::Magnify => {
                let r = distance(first, self.points.last().copied().unwrap_or(first));
                (first.0 - r, first.1 - r, first.0 + r, first.1 + r)
            }
            Tool::Pixelate | Tool::Focus => self.corners(),
            _ => {
                let pad = self.stroke_width() / 2.0;
                let mut points = self.prims().into_iter().flat_map(|prim| match prim {
                    Prim::Stroke { points, .. } | Prim::Fill(points, _) => points,
                    Prim::Dot(c, r) => vec![(c.0 - r, c.1 - r), (c.0 + r, c.1 + r)],
                });
                let Some(p) = points.next() else {
                    return (first.0, first.1, first.0, first.1);
                };
                let (x0, y0, x1, y1) = points.fold((p.0, p.1, p.0, p.1), |(x0, y0, x1, y1), q| {
                    (x0.min(q.0), y0.min(q.1), x1.max(q.0), y1.max(q.1))
                });
                (x0 - pad, y0 - pad, x1 + pad, y1 + pad)
            }
        }
    }

    /// La misma figura corrida `(dx, dy)`.
    fn moved(&self, dx: f32, dy: f32) -> Shape {
        Shape { points: self.points.iter().map(|&(x, y)| (x + dx, y + dy)).collect(), ..self.clone() }
    }

    /// El recuadro entre el primer y el último punto: (x0, y0, x1, y1).
    fn corners(&self) -> (f32, f32, f32, f32) {
        let first = self.points.first().copied().unwrap_or_default();
        let last = self.points.last().copied().unwrap_or(first);
        (first.0.min(last.0), first.1.min(last.1), first.0.max(last.0), first.1.max(last.1))
    }

    fn alpha(&self) -> f32 {
        if self.tool == Tool::Highlight {
            HIGHLIGHT_ALPHA
        } else {
            1.0
        }
    }

    fn stroke_width(&self) -> f32 {
        if self.tool == Tool::Highlight {
            self.width * HIGHLIGHT_WIDTH
        } else {
            self.width
        }
    }

    pub fn prims(&self) -> Vec<Prim> {
        let width = self.stroke_width();
        let (Some(&first), Some(&last)) = (self.points.first(), self.points.last()) else {
            return Vec::new();
        };
        match self.tool {
            Tool::Pen | Tool::Highlight => {
                if self.points.len() == 1 || distance(first, last) < 0.5 && self.points.len() < 3 {
                    return vec![Prim::Dot(first, width / 2.0)];
                }
                vec![Prim::Stroke {
                    points: smooth(&self.points),
                    width,
                    closed: false,
                }]
            }
            Tool::Line => vec![Prim::Stroke {
                points: vec![first, last],
                width,
                closed: false,
            }],
            Tool::Arrow => {
                let angle = (last.1 - first.1).atan2(last.0 - first.0);
                let head = (width * 4.0).max(12.0).min(distance(first, last) * 0.6);
                let (tip, shaft_end) = arrow_head(last, angle, head);
                vec![
                    Prim::Stroke {
                        points: vec![first, shaft_end],
                        width,
                        closed: false,
                    },
                    tip,
                ]
            }
            Tool::Curve => {
                let curve = quad_points(first, curve_through(&self.points), last);
                let head = (width * 4.0).max(12.0).min(distance(first, last) * 0.6);
                // La punta sigue la curva: la dirección del último tramo que
                // queda fuera de ella.
                let from = curve
                    .iter()
                    .rev()
                    .find(|p| distance(**p, last) >= head)
                    .copied()
                    .unwrap_or(first);
                let angle = (last.1 - from.1).atan2(last.0 - from.0);
                let (tip, shaft_end) = arrow_head(last, angle, head);
                let mut shaft: Vec<_> = curve.into_iter().filter(|p| distance(*p, last) >= head * 0.6).collect();
                shaft.push(shaft_end);
                vec![
                    Prim::Stroke {
                        points: shaft,
                        width,
                        closed: false,
                    },
                    tip,
                ]
            }
            Tool::Rect => {
                let (x0, y0, x1, y1) = (
                    first.0.min(last.0),
                    first.1.min(last.1),
                    first.0.max(last.0),
                    first.1.max(last.1),
                );
                filled(rounded_rect(x0, y0, x1, y1, RECT_RADIUS), width, self.fill)
            }
            Tool::Ellipse => {
                let center = ((first.0 + last.0) / 2.0, (first.1 + last.1) / 2.0);
                let (rx, ry) = ((last.0 - first.0).abs() / 2.0, (last.1 - first.1).abs() / 2.0);
                let points = (0..72)
                    .map(|i| {
                        let t = i as f32 / 72.0 * std::f32::consts::TAU;
                        (center.0 + rx * t.cos(), center.1 + ry * t.sin())
                    })
                    .collect();
                filled(points, width, self.fill)
            }
            // El círculo del paso; el número lo pone `draw_step`.
            Tool::Step => vec![Prim::Dot(first, self.width)],
            // Mientras se arrastra se ve el recuadro; el efecto lo hacen
            // `draw_pixelate` y `draw_focus` sobre la foto.
            // Mientras se arrastra: el círculo de la lupa (el aumento lo pone
            // `draw_magnify`) y la línea del globo hacia lo que señala.
            Tool::Magnify => {
                let r = distance(first, last);
                let ring = (0..48)
                    .map(|i| {
                        let t = i as f32 / 48.0 * std::f32::consts::TAU;
                        (first.0 + r * t.cos(), first.1 + r * t.sin())
                    })
                    .collect();
                vec![Prim::Stroke { points: ring, width: width.max(2.0), closed: true }]
            }
            Tool::Bubble => vec![Prim::Stroke { points: vec![first, last], width: 2.0, closed: false }],
            // Medir: la línea con una rayita en cada punta; el largo lo pone
            // `draw_ruler_label`.
            Tool::Ruler => {
                let (dx, dy) = (last.0 - first.0, last.1 - first.1);
                let len = dx.hypot(dy).max(1.0);
                let tick = (width * 2.5).max(7.0);
                let (nx, ny) = (-dy / len * tick, dx / len * tick);
                let end = |p: (f32, f32)| Prim::Stroke {
                    points: vec![(p.0 + nx, p.1 + ny), (p.0 - nx, p.1 - ny)],
                    width,
                    closed: false,
                };
                vec![Prim::Stroke { points: vec![first, last], width, closed: false }, end(first), end(last)]
            }
            // El cuentagotas y mover no dibujan; el emoji lo pinta `draw_emoji`.
            Tool::Picker | Tool::Emoji | Tool::Select | Tool::SelectText => Vec::new(),
            // Mientras se arrastra el recorte se ve su recuadro.
            Tool::Crop => {
                let (x0, y0, x1, y1) = self.corners();
                vec![Prim::Stroke { points: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)], width: 1.5, closed: true }]
            }
            Tool::Pixelate | Tool::Focus | Tool::Grab => {
                let (x0, y0, x1, y1) = self.corners();
                vec![Prim::Stroke {
                    points: rounded_rect(x0, y0, x1, y1, RECT_RADIUS),
                    width: 1.5,
                    closed: true,
                }]
            }
            // El texto no son trazos: lo dibuja `draw_text`.
            Tool::Text | Tool::Eraser => Vec::new(),
        }
    }

    /// El trazo pasa a menos de `slack` del punto; en un texto, el punto cae
    /// en su caja; en algo relleno, dentro de él.
    fn hit(&self, p: (f32, f32), slack: f32) -> bool {
        if self.tool == Tool::Text {
            let (x, y, w, h) = self.text_box();
            return p.0 >= x - slack && p.0 <= x + w + slack && p.1 >= y - slack && p.1 <= y + h + slack;
        }
        if matches!(self.tool, Tool::Pixelate | Tool::Focus) {
            let (x0, y0, x1, y1) = self.corners();
            return p.0 >= x0 - slack && p.0 <= x1 + slack && p.1 >= y0 - slack && p.1 <= y1 + slack;
        }
        if self.tool == Tool::Magnify {
            let (Some(&center), Some(&edge)) = (self.points.first(), self.points.last()) else {
                return false;
            };
            return distance(p, center) <= distance(center, edge) + slack;
        }
        if self.tool == Tool::Emoji {
            let Some(&center) = self.points.first() else {
                return false;
            };
            let half = self.width / 2.0 + slack;
            return (p.0 - center.0).abs() <= half && (p.1 - center.1).abs() <= half;
        }
        self.prims().iter().any(|prim| match prim {
            Prim::Dot(center, r) => distance(*center, p) <= r + slack,
            Prim::Fill(points, _) => inside(p, points) || points.iter().any(|q| distance(*q, p) <= slack * 2.0),
            Prim::Stroke {
                points,
                width,
                closed,
            } => {
                let reach = width / 2.0 + slack;
                let mut segments: Vec<((f32, f32), (f32, f32))> =
                    points.windows(2).map(|w| (w[0], w[1])).collect();
                if *closed {
                    if let (Some(a), Some(b)) = (points.last(), points.first()) {
                        segments.push((*a, *b));
                    }
                }
                segments.iter().any(|(a, b)| segment_distance(p, *a, *b) <= reach)
            }
        })
    }
}

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    if len == 0.0 {
        return distance(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0);
    distance(p, (a.0 + t * dx, a.1 + t * dy))
}

/// `p` cae dentro del polígono (regla par-impar).
fn inside(p: (f32, f32), polygon: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = polygon.len().wrapping_sub(1);
    for i in 0..polygon.len() {
        let (a, b) = (polygon[i], polygon[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

// --- Texto ------------------------------------------------------------------

/// La letra `kind` (Segoe UI seminegrita, Consolas o Segoe Print, o la que
/// haya parecida), la misma del editor. Se lee una vez y vive lo que el proceso.
fn font_of(kind: Font) -> Option<&'static ttf_parser::Face<'static>> {
    static FACES: [OnceLock<Option<ttf_parser::Face<'static>>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let index = Font::ALL.iter().position(|f| *f == kind).unwrap_or(0);
    FACES[index]
        .get_or_init(|| {
            kind.files().iter().find_map(|path| {
                let data: &'static [u8] = Box::leak(std::fs::read(path).ok()?.into_boxed_slice());
                ttf_parser::Face::parse(data, 0).ok()
            })
        })
        .as_ref()
        // Si falta, la normal.
        .or_else(|| (kind != Font::Sans).then(|| font_of(Font::Sans)).flatten())
}

fn font() -> Option<&'static ttf_parser::Face<'static>> {
    font_of(Font::Sans)
}

/// El ancho de `text` a `size` en la letra normal.
fn text_width(text: &str, size: f32) -> f32 {
    text_width_in(text, size, Font::Sans)
}

/// El ancho de `text` a `size` en la letra `kind`. Sin la fuente, una
/// aproximación.
fn text_width_in(text: &str, size: f32, kind: Font) -> f32 {
    let Some(face) = font_of(kind) else {
        return text.chars().count() as f32 * size * 0.55;
    };
    let em = size / face.units_per_em() as f32;
    text.chars()
        .map(|ch| {
            face.glyph_index(ch)
                .and_then(|id| face.glyph_hor_advance(id))
                .map_or(size * 0.5, |advance| advance as f32 * em)
        })
        .sum()
}

/// Las líneas como se ven: cada salto escrito y, si una no cabe en `wrap`,
/// salta en el último espacio (o corta la palabra si es más larga).
fn wrap_lines(body: &str, wrap: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in body.split('\n') {
        let mut line = String::new();
        for word in raw.split_inclusive(' ') {
            let candidate = format!("{line}{word}");
            if !line.is_empty() && measure(candidate.trim_end()) > wrap {
                lines.push(line.trim_end().to_string());
                line = word.to_string();
            } else {
                line = candidate;
            }
            // Una palabra sola más larga que la línea: se corta a la fuerza.
            while measure(line.trim_end()) > wrap && line.trim_end().chars().count() > 1 {
                let mut head = String::new();
                for ch in line.chars() {
                    if !head.is_empty() && measure(&format!("{head}{ch}")) > wrap {
                        break;
                    }
                    head.push(ch);
                }
                let rest = line[head.len()..].to_string();
                lines.push(head);
                line = rest;
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

impl Shape {
    fn text_lines(&self) -> Vec<String> {
        let wrap = self.points.get(1).map_or(TEXT_WRAP_MAX, |end| end.0 - self.points[0].0);
        wrap_lines(&self.text, wrap, |s| text_width_in(s, self.width, self.style.font))
    }

    /// La caja que ocupa un texto: (x, y, ancho, alto).
    fn text_box(&self) -> (f32, f32, f32, f32) {
        let (x, y) = self.points.first().copied().unwrap_or_default();
        let lines = self.text_lines();
        let w = lines.iter().map(|line| text_width_in(line, self.width, self.style.font)).fold(0.0, f32::max);
        (x, y, w, lines.len() as f32 * self.width * TEXT_LINE)
    }
}

/// Lleva los contornos de una letra a un camino de `tiny-skia`: de las
/// unidades de la fuente (y hacia arriba) a la imagen (y hacia abajo).
struct Outline<'a> {
    path: &'a mut tiny_skia::PathBuilder,
    x: f32,
    baseline: f32,
    em: f32,
}

impl Outline<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.em, self.baseline - y * self.em)
    }
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.path.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ((x1, y1), (x, y)) = (self.at(x1, y1), self.at(x, y));
        self.path.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let ((x1, y1), (x2, y2), (x, y)) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.path.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.path.close();
    }
}

/// Las letras de un texto, rellenas. Cada línea centra la letra en su alto,
/// como el editor de GPUI, para que al terminar no se corra.
fn draw_text(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, paint: &tiny_skia::Paint, transform: tiny_skia::Transform) {
    let Some(face) = font_of(shape.style.font) else {
        return;
    };
    let size = shape.width;
    let (ascent, descent) = metrics(face, size);
    let line_h = size * TEXT_LINE;
    let (x0, y0) = shape.points.first().copied().unwrap_or_default();
    let mut path = tiny_skia::PathBuilder::new();
    for (row, line) in shape.text_lines().iter().enumerate() {
        let top = y0 + row as f32 * line_h;
        let baseline = top + (line_h - (ascent + descent)) / 2.0 + ascent;
        glyph_line(&mut path, face, line, x0, baseline, size);
    }
    if let Some(path) = path.finish() {
        pixmap.fill_path(&path, paint, tiny_skia::FillRule::Winding, transform, None);
    }
}

/// Lo que sube y baja la letra de la línea base, a `size`.
fn metrics(face: &ttf_parser::Face, size: f32) -> (f32, f32) {
    let em = size / face.units_per_em() as f32;
    (face.ascender() as f32 * em, -face.descender() as f32 * em)
}

/// Los contornos de una línea, desde `x` sobre `baseline`.
fn glyph_line(path: &mut tiny_skia::PathBuilder, face: &ttf_parser::Face, line: &str, mut x: f32, baseline: f32, size: f32) {
    let em = size / face.units_per_em() as f32;
    for ch in line.chars() {
        let Some(id) = face.glyph_index(ch) else {
            x += size * 0.5;
            continue;
        };
        face.outline_glyph(id, &mut Outline { path, x, baseline, em });
        x += face.glyph_hor_advance(id).unwrap_or(0) as f32 * em;
    }
}

/// El fondo de un texto lleno o suave: una etiqueta redondeada alrededor.
fn label_box(shape: &Shape) -> Vec<(f32, f32)> {
    let (x, y, w, h) = shape.text_box();
    let (px, py) = LABEL_PAD;
    rounded_rect(x - px, y - py, x + w + px, y + h + py, (shape.width * 0.45).max(6.0))
}

/// El número de un paso, centrado en su círculo, en blanco o negro.
fn draw_step(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, transform: tiny_skia::Transform) {
    let Some(face) = font() else {
        return;
    };
    let Some(&center) = shape.points.first() else {
        return;
    };
    let size = shape.width * 1.15;
    let (ascent, descent) = metrics(face, size);
    // Las cifras no bajan de la línea base: se centra lo que sube.
    let digits = face.capital_height().map_or(ascent - descent, |h| h as f32 * size / face.units_per_em() as f32);
    let x = center.0 - text_width(&shape.text, size) / 2.0;
    let baseline = center.1 + digits / 2.0;
    let mut path = tiny_skia::PathBuilder::new();
    glyph_line(&mut path, face, &shape.text, x, baseline, size);
    let [_, r, g, b] = contrast(shape.color).to_be_bytes();
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(r, g, b, 255);
    paint.anti_alias = true;
    if let Some(path) = path.finish() {
        pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, transform, None);
    }
}

/// Chaikin, dos pasadas: redondea las esquinas que deja el muestreo del mouse
/// sin correr los extremos.
pub fn smooth(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut current = points.to_vec();
    for _ in 0..2 {
        if current.len() < 3 {
            break;
        }
        let mut next = Vec::with_capacity(current.len() * 2);
        next.push(current[0]);
        for pair in current.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            next.push((a.0 * 0.75 + b.0 * 0.25, a.1 * 0.75 + b.1 * 0.25));
            next.push((a.0 * 0.25 + b.0 * 0.75, a.1 * 0.25 + b.1 * 0.75));
        }
        next.push(*current.last().unwrap());
        current = next;
    }
    current
}

/// Shift: la flecha a múltiplos de 45°, rectángulo y elipse parejos, el lápiz
/// recto.
fn constrain(tool: Tool, from: (f32, f32), to: (f32, f32)) -> (f32, f32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    match tool {
        Tool::Rect | Tool::Ellipse | Tool::Pixelate | Tool::Focus | Tool::Grab | Tool::Crop => {
            let side = dx.abs().max(dy.abs());
            (from.0 + side * dx.signum(), from.1 + side * dy.signum())
        }
        _ => {
            let step = std::f32::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let len = dx.hypot(dy);
            (from.0 + len * angle.cos(), from.1 + len * angle.sin())
        }
    }
}

fn hsla(color: u32, alpha: f32) -> Hsla {
    let mut c: Hsla = rgb(color).into();
    c.a = alpha;
    c
}

fn gpoint((x, y): (f32, f32), offset: (f32, f32)) -> Point<Pixels> {
    point(px(x + offset.0), px(y + offset.1))
}

/// Un recuadro fino con borde oscuro (se ve sobre cualquier foto).
fn outline(window: &mut Window, (x0, y0, x1, y1): (f32, f32, f32, f32), offset: (f32, f32), color: Hsla) {
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|p| gpoint(p, offset));
    for (width, color) in [(3.0, gpui::black().opacity(0.5)), (1.5, color)] {
        let mut builder = PathBuilder::stroke(px(width));
        builder.add_polygon(&corners, true);
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}

/// Pinta una forma con los trazos de GPUI.
fn paint_shape(shape: &Shape, offset: (f32, f32), window: &mut Window) {
    let color = hsla(shape.color, shape.alpha());
    for prim in shape.prims() {
        let path = match prim {
            Prim::Stroke {
                points,
                width,
                closed,
            } => {
                let options = gpui::StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
                let mut builder =
                    PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(options));
                let gpoints: Vec<_> = points.into_iter().map(|p| gpoint(p, offset)).collect();
                builder.add_polygon(&gpoints, closed);
                builder.build()
            }
            Prim::Fill(points, alpha) => {
                let mut builder = PathBuilder::fill();
                let gpoints: Vec<_> = points.into_iter().map(|p| gpoint(p, offset)).collect();
                builder.add_polygon(&gpoints, true);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color.opacity(alpha));
                }
                continue;
            }
            Prim::Dot(center, r) => {
                let mut builder = PathBuilder::fill();
                let ring: Vec<_> = (0..24)
                    .map(|i| {
                        let t = i as f32 / 24.0 * std::f32::consts::TAU;
                        gpoint((center.0 + r * t.cos(), center.1 + r * t.sin()), offset)
                    })
                    .collect();
                builder.add_polygon(&ring, true);
                builder.build()
            }
        };
        if let Ok(path) = path {
            window.paint_path(path, color);
        }
    }
}

/// Tapa el recuadro con bloques del color promedio de la foto debajo. Usa la
/// foto, no lo pintado: así lo dibujado encima del pixelado sigue nítido.
fn draw_pixelate(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, scale: f32, photo: &Frame) {
    let (w, h) = (photo.width().min(pixmap.width()), photo.height().min(pixmap.height()));
    let (x0, y0, x1, y1) = shape.corners();
    let clamp = |v: f32, max: u32| (v * scale).round().clamp(0.0, max as f32) as u32;
    let (x0, y0, x1, y1) = (clamp(x0, w), clamp(y0, h), clamp(x1, w), clamp(y1, h));
    let block = (PIXEL_BLOCK * scale).round().max(4.0) as u32;
    let stride = photo.width() as usize * 4;
    let mut by = y0;
    while by < y1 {
        let bh = block.min(y1 - by);
        let mut bx = x0;
        while bx < x1 {
            let bw = block.min(x1 - bx);
            let mut sum = [0u64; 3];
            for y in by..by + bh {
                let row = y as usize * stride;
                for x in bx..bx + bw {
                    let i = row + x as usize * 4;
                    sum[0] += photo.bgra[i + 2] as u64;
                    sum[1] += photo.bgra[i + 1] as u64;
                    sum[2] += photo.bgra[i] as u64;
                }
            }
            let n = (bw * bh) as u64;
            let mut paint = tiny_skia::Paint::default();
            paint.set_color_rgba8((sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, 255);
            if let Some(rect) = tiny_skia::Rect::from_xywh(bx as f32, by as f32, bw as f32, bh as f32) {
                pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
            }
            bx += bw;
        }
        by += bh;
    }
}

/// Oscurece toda la imagen menos los recuadros de foco (todos a la vez: uno
/// solo no apaga a los otros).
fn draw_focus(pixmap: &mut tiny_skia::Pixmap, shapes: &[Shape], scale: f32) {
    let spots: Vec<_> = shapes.iter().filter(|shape| shape.tool == Tool::Focus).collect();
    if spots.is_empty() {
        return;
    }
    let (w, h) = (pixmap.width() as f32 / scale, pixmap.height() as f32 / scale);
    let mut path = tiny_skia::PathBuilder::new();
    if let Some(all) = tiny_skia::Rect::from_xywh(0.0, 0.0, w, h) {
        path.push_rect(all);
    }
    for spot in spots {
        let (x0, y0, x1, y1) = spot.corners();
        let ring = rounded_rect(x0, y0, x1, y1, RECT_RADIUS * 2.0);
        path.move_to(ring[0].0, ring[0].1);
        for p in &ring[1..] {
            path.line_to(p.0, p.1);
        }
        path.close();
    }
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(0, 0, 0, (FOCUS_DIM * 255.0).round() as u8);
    paint.anti_alias = true;
    if let Some(path) = path.finish() {
        // Par-impar: lo de dentro de cada recuadro queda sin oscurecer.
        pixmap.fill_path(&path, &paint, tiny_skia::FillRule::EvenOdd, tiny_skia::Transform::from_scale(scale, scale), None);
    }
}

/// Muestra al doble lo que hay bajo el círculo de la lupa (de la foto, sin
/// lo dibujado) y le pone un aro del color.
fn draw_magnify(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, scale: f32, photo: &Frame, transform: tiny_skia::Transform) {
    let (Some(&center), Some(&edge)) = (shape.points.first(), shape.points.last()) else {
        return;
    };
    let r = distance(center, edge);
    if r < 4.0 {
        return;
    }
    let (cx, cy, rr) = (center.0 * scale, center.1 * scale, r * scale);
    let (pw, ph) = (pixmap.width().min(photo.width()) as i64, pixmap.height().min(photo.height()) as i64);
    let stride = photo.width() as usize * 4;
    let width = pixmap.width() as usize;
    let pixels = pixmap.pixels_mut();
    let (y0, y1) = (((cy - rr).floor() as i64).max(0), ((cy + rr).ceil() as i64).min(ph - 1));
    let (x0, x1) = (((cx - rr).floor() as i64).max(0), ((cx + rr).ceil() as i64).min(pw - 1));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            if dx * dx + dy * dy > rr * rr {
                continue;
            }
            let sx = ((cx + dx / MAGNIFY_ZOOM).round() as i64).clamp(0, pw - 1) as usize;
            let sy = ((cy + dy / MAGNIFY_ZOOM).round() as i64).clamp(0, ph - 1) as usize;
            let i = sy * stride + sx * 4;
            let (b, g, r) = (photo.bgra[i], photo.bgra[i + 1], photo.bgra[i + 2]);
            if let Some(color) = tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, 255) {
                pixels[y as usize * width + x as usize] = color;
            }
        }
    }
    // El aro, del color y del grosor elegidos.
    let mut paint = tiny_skia::Paint::default();
    let [_, r8, g8, b8] = shape.color.to_be_bytes();
    paint.set_color_rgba8(r8, g8, b8, 255);
    paint.anti_alias = true;
    if let Some(path) = tiny_skia::PathBuilder::from_circle(center.0, center.1, r) {
        let stroke = tiny_skia::Stroke { width: shape.width.max(2.0), ..tiny_skia::Stroke::default() };
        pixmap.stroke_path(&path, &paint, &stroke, transform, None);
    }
}

/// El largo de una medida, en píxeles de la foto: «245 px».
fn ruler_label(from: (f32, f32), to: (f32, f32), scale: f32) -> String {
    format!("{} px", (distance(from, to) * scale).round() as i64)
}

/// La etiqueta de una medida: oscura, con el largo en blanco, a un costado
/// de la mitad de la línea.
fn draw_ruler_label(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, transform: tiny_skia::Transform) {
    let (Some(face), Some(&a), Some(&b)) = (font(), shape.points.first(), shape.points.last()) else {
        return;
    };
    if shape.text.is_empty() {
        return;
    }
    let size = 13.0;
    let (ascent, descent) = metrics(face, size);
    let w = text_width(&shape.text, size);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy).max(1.0);
    // Hacia arriba de la línea (o a la izquierda si es vertical).
    let (nx, ny) = if dy.abs() > dx.abs() { (-1.0, 0.0) } else { (dy / len * dx.signum(), -dx.abs() / len) };
    let mid = ((a.0 + b.0) / 2.0 + nx * 16.0, (a.1 + b.1) / 2.0 + ny * 16.0);
    let (bw, bh) = (w + 12.0, ascent + descent + 6.0);
    let (x0, y0) = (mid.0 - bw / 2.0, mid.1 - bh / 2.0);
    let mut bg = tiny_skia::Paint::default();
    bg.set_color_rgba8(17, 17, 17, 220);
    bg.anti_alias = true;
    let ring = rounded_rect(x0, y0, x0 + bw, y0 + bh, bh / 2.0);
    let mut path = tiny_skia::PathBuilder::new();
    path.move_to(ring[0].0, ring[0].1);
    for p in &ring[1..] {
        path.line_to(p.0, p.1);
    }
    path.close();
    if let Some(path) = path.finish() {
        pixmap.fill_path(&path, &bg, tiny_skia::FillRule::Winding, transform, None);
    }
    let mut glyphs = tiny_skia::PathBuilder::new();
    glyph_line(&mut glyphs, face, &shape.text, x0 + 6.0, y0 + 3.0 + ascent, size);
    let mut ink = tiny_skia::Paint::default();
    ink.set_color_rgba8(255, 255, 255, 255);
    ink.anti_alias = true;
    if let Some(path) = glyphs.finish() {
        pixmap.fill_path(&path, &ink, tiny_skia::FillRule::Winding, transform, None);
    }
}

/// La colita de un globo: un triángulo del color del fondo que sale del
/// centro de la etiqueta hacia lo que señala.
fn bubble_tail(shape: &Shape) -> Option<Vec<(f32, f32)>> {
    let &tip = shape.points.get(2)?;
    let (x, y, w, h) = shape.text_box();
    let center = (x + w / 2.0, y + h / 2.0);
    let (dx, dy) = (tip.0 - center.0, tip.1 - center.1);
    let len = dx.hypot(dy);
    if len < 1.0 {
        return None;
    }
    let half = (shape.width * 0.4).clamp(6.0, 14.0);
    let (px, py) = (-dy / len * half, dx / len * half);
    Some(vec![(center.0 + px, center.1 + py), tip, (center.0 - px, center.1 - py)])
}

fn polyline(points: &[(f32, f32)], close: bool) -> Option<tiny_skia::Path> {
    let mut builder = tiny_skia::PathBuilder::new();
    builder.move_to(points.first()?.0, points[0].1);
    for p in &points[1..] {
        builder.line_to(p.0, p.1);
    }
    if close {
        builder.close();
    }
    builder.finish()
}

/// Una figura. Con `tint`, toda de ese color y transparencia (la sombra).
fn draw_one(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, transform: tiny_skia::Transform, tint: Option<(u32, f32)>) {
    use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Stroke, StrokeDash};
    let paint_of = |color: u32, alpha: f32| {
        let (color, alpha) = tint.map_or((color, alpha), |(c, a)| (c, a * alpha));
        let [_, r, g, b] = color.to_be_bytes();
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, (alpha * 255.0).round() as u8);
        paint.anti_alias = true;
        paint
    };
    let paint = paint_of(shape.color, shape.alpha());
    if shape.tool == Tool::Text {
        // Con fondo: la etiqueta (y la colita, si es globo) primero; llena, la
        // letra en blanco o negro.
        if shape.fill != Fill::Outline {
            let (color, alpha) = if shape.fill == Fill::Solid { (shape.color, 1.0) } else { SOFT_TEXT_BG };
            let bg = paint_of(color, alpha);
            if let Some(path) = polyline(&label_box(shape), true) {
                pixmap.fill_path(&path, &bg, FillRule::Winding, transform, None);
            }
            if let Some(path) = bubble_tail(shape).and_then(|tail| polyline(&tail, true)) {
                pixmap.fill_path(&path, &bg, FillRule::Winding, transform, None);
            }
        }
        let ink = if shape.fill == Fill::Solid { paint_of(contrast(shape.color), 1.0) } else { paint.clone() };
        draw_text(pixmap, shape, &ink, transform);
        return;
    }
    for prim in shape.prims() {
        match prim {
            Prim::Stroke { points, width, closed } => {
                if let Some(path) = polyline(&points, closed) {
                    let dash = shape.style.dashed.then(|| StrokeDash::new(vec![width * 2.6, width * 2.0], 0.0)).flatten();
                    let stroke = Stroke {
                        width,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        dash,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &paint, &stroke, transform, None);
                }
            }
            Prim::Fill(points, alpha) => {
                if let Some(path) = polyline(&points, true) {
                    let fill = paint_of(shape.color, shape.alpha() * alpha);
                    pixmap.fill_path(&path, &fill, FillRule::Winding, transform, None);
                }
            }
            Prim::Dot(center, r) => {
                if let Some(path) = PathBuilder::from_circle(center.0, center.1, r) {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
        }
    }
    if tint.is_none() {
        match shape.tool {
            Tool::Step => draw_step(pixmap, shape, transform),
            Tool::Ruler => draw_ruler_label(pixmap, shape, transform),
            _ => {}
        }
    }
}

/// Las formas con `tiny-skia`, a resolución física. Primero lo que cambia la
/// foto (pixelar, foco, lupa) y encima las anotaciones, que así siempre se
/// leen.
fn draw_shapes(pixmap: &mut tiny_skia::Pixmap, shapes: &[Shape], scale: f32, photo: &Frame) {
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    for shape in shapes.iter().filter(|shape| shape.tool == Tool::Pixelate) {
        draw_pixelate(pixmap, shape, scale, photo);
    }
    draw_focus(pixmap, shapes, scale);
    for shape in shapes.iter().filter(|shape| shape.tool == Tool::Magnify) {
        draw_magnify(pixmap, shape, scale, photo, transform);
    }
    for shape in shapes {
        if matches!(shape.tool, Tool::Pixelate | Tool::Focus | Tool::Grab | Tool::Magnify) {
            continue;
        }
        if shape.tool == Tool::Emoji {
            draw_emoji(pixmap, shape, scale);
            continue;
        }
        // La sombra: la misma figura en negro translúcido, un poco más abajo.
        if shape.style.shadow {
            let (dx, dy) = SHADOW_OFFSET;
            draw_one(pixmap, shape, transform.pre_translate(dx, dy), Some((0x000000, SHADOW_ALPHA)));
        }
        draw_one(pixmap, shape, transform, None);
    }
}

/// La foto con los trazos encima, a resolución física.
pub fn compose(frame: &Frame, shapes: &[Shape], scale: f32) -> Result<Frame, String> {
    let (w, h) = (frame.width(), frame.height());
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("tamaño inválido")?;
    for (dst, src) in pixmap.data_mut().chunks_exact_mut(4).zip(frame.bgra.chunks_exact(4)) {
        dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
    }
    draw_shapes(&mut pixmap, shapes, scale, frame);
    // La foto es opaca: premultiplicado y directo coinciden.
    let mut bgra = pixmap.take();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Ok(Frame::new(frame.bounds, bgra))
}

/// Los trazos terminados en una capa transparente, para pintarla como una
/// imagen más. Redibujarlos todos en cada cuadro como trazos de GPUI hacía
/// que la pizarra se arrastrara a medida que crecía el dibujo.
fn rasterize(shapes: &[Shape], photo: &Frame, scale: f32) -> Option<Arc<RenderImage>> {
    if shapes.is_empty() {
        return None;
    }
    let (width, height) = (photo.width(), photo.height());
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    draw_shapes(&mut pixmap, shapes, scale, photo);
    // GPUI espera BGRA con alfa directo; tiny-skia lo da premultiplicado.
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        bgra.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

/// Una imagen ya tomada lista para la pizarra (sin ventanas ni tiempos).
pub fn frozen_for(frame: Frame, scale: f32, offset: (f32, f32)) -> Option<Frozen> {
    let buffer = image::RgbaImage::from_raw(frame.width(), frame.height(), frame.bgra.clone())?;
    Some(Frozen {
        image: Arc::new(RenderImage::new([image::Frame::new(buffer)])),
        area: frame.bounds,
        frame,
        scale,
        windows: Vec::new(),
        took: Duration::ZERO,
        offset,
    })
}

// --- La vista ---------------------------------------------------------------

actions!(
    board,
    [
        Close, Done, Save, Undo, Redo, Clear, PickPen, PickHighlight, PickLine, PickArrow, PickCurve,
        PickRect, PickEllipse, PickStep, PickPixelate, PickFocus, PickGrab, PickText, PickEraser,
        PickBubble, PickMagnify, PickRuler, PickPicker, PickEmoji, ToggleDashed, ToggleShadow,
        PickSelect, PickCrop, Duplicate, NudgeLeft, NudgeRight, NudgeUp, NudgeDown, ZoomIn, ZoomOut,
        ZoomReset,
        EndText, CycleFill, HideData, PickSelectText, SelectAllText
    ]
);

const KEY_CONTEXT: &str = "Board";
/// Escribiendo un texto: las letras son del editor, no atajos de la barra.
const TYPING_CONTEXT: &str = "BoardText";

pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", Close, context),
        KeyBinding::new("enter", Done, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-c"), Done, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-s"), Save, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-z"), Undo, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-y"), Redo, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-shift-z"), Redo, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-backspace"), Clear, context),
        KeyBinding::new("delete", Clear, context),
        // En el orden de la barra: letra y número.
        KeyBinding::new("p", PickPen, context),
        KeyBinding::new("1", PickPen, context),
        KeyBinding::new("h", PickHighlight, context),
        KeyBinding::new("2", PickHighlight, context),
        KeyBinding::new("l", PickLine, context),
        KeyBinding::new("3", PickLine, context),
        KeyBinding::new("a", PickArrow, context),
        KeyBinding::new("4", PickArrow, context),
        KeyBinding::new("c", PickCurve, context),
        KeyBinding::new("5", PickCurve, context),
        KeyBinding::new("r", PickRect, context),
        KeyBinding::new("6", PickRect, context),
        KeyBinding::new("e", PickEllipse, context),
        KeyBinding::new("7", PickEllipse, context),
        KeyBinding::new("n", PickStep, context),
        KeyBinding::new("8", PickStep, context),
        // Sin número: ya no quedan.
        KeyBinding::new("b", PickPixelate, context),
        KeyBinding::new("o", PickFocus, context),
        // «Copiar texto» quedó en la G, como en la mira; la W sigue andando.
        KeyBinding::new("g", PickSelectText, context),
        KeyBinding::new("w", PickSelectText, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-a"), SelectAllText, context),
        KeyBinding::new("u", PickBubble, context),
        KeyBinding::new("z", PickMagnify, context),
        KeyBinding::new("m", PickRuler, context),
        KeyBinding::new("i", PickPicker, context),
        KeyBinding::new("j", PickEmoji, context),
        KeyBinding::new("v", PickSelect, context),
        KeyBinding::new("k", PickCrop, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-d"), Duplicate, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-="), ZoomIn, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-+"), ZoomIn, context),
        KeyBinding::new(&crate::keymap::primary("ctrl--"), ZoomOut, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-0"), ZoomReset, context),
        KeyBinding::new("left", NudgeLeft, context),
        KeyBinding::new("right", NudgeRight, context),
        KeyBinding::new("up", NudgeUp, context),
        KeyBinding::new("down", NudgeDown, context),
        KeyBinding::new("shift-left", NudgeLeft, context),
        KeyBinding::new("shift-right", NudgeRight, context),
        KeyBinding::new("shift-up", NudgeUp, context),
        KeyBinding::new("shift-down", NudgeDown, context),
        KeyBinding::new("d", ToggleDashed, context),
        KeyBinding::new("s", ToggleShadow, context),
        KeyBinding::new(&crate::keymap::primary("ctrl-h"), HideData, context),
        KeyBinding::new("t", PickText, context),
        KeyBinding::new("9", PickText, context),
        KeyBinding::new("x", PickEraser, context),
        KeyBinding::new("0", PickEraser, context),
        KeyBinding::new("f", CycleFill, context),
        // Enter es salto de línea (`TextArea`); Esc o Ctrl+Enter terminan.
        KeyBinding::new("escape", EndText, Some(TYPING_CONTEXT)),
        KeyBinding::new(&crate::keymap::primary("ctrl-enter"), EndText, Some(TYPING_CONTEXT)),
    ]);
}

/// Dónde va la imagen tras un zoom de `k` (cuánto crece lo dibujado) para
/// que `focus` (un punto de la imagen) quede en el mismo lugar de la pantalla.
/// Nunca (0, 0): ese origen es el de la pantalla entera.
fn zoom_origin(origin: (f32, f32), focus: (f32, f32), k: f32) -> (f32, f32) {
    let next = (origin.0 + focus.0 - focus.0 * k, origin.1 + focus.1 - focus.1 * k);
    if next == (0.0, 0.0) {
        (0.5, 0.5)
    } else {
        next
    }
}

/// Una figura que se está moviendo con Mover.
struct Dragging {
    start: (f32, f32),
    delta: (f32, f32),
    before: Vec<Shape>,
}

/// Un texto que se está escribiendo: dónde, cómo, y lo que había antes de
/// empezar (deshacer lo devuelve de una vez).
struct Typing {
    at: (f32, f32),
    wrap: f32,
    color: u32,
    size: f32,
    fill: Fill,
    style: Style,
    /// Un globo: adónde apunta su colita.
    tail: Option<(f32, f32)>,
    editor: Entity<TextArea>,
    /// Cada letra redibuja la pizarra: la caja crece con el texto.
    _changed: Subscription,
    before: Vec<Shape>,
}

/// El editor del texto en curso, con la letra como va a quedar: sobre una
/// etiqueta llena, en blanco o negro.
fn text_editor(body: &str, color: u32, fill: Fill, cx: &mut Context<BoardView>) -> (Entity<TextArea>, Subscription) {
    let ink = hsla(if fill == Fill::Solid { contrast(color) } else { color }, 1.0);
    let editor = cx.new(|cx| {
        let mut editor = TextArea::new(t("pill.board.typeHere"), ink, ink.opacity(0.45), ink, cx);
        editor.set_text(body, cx);
        editor
    });
    let changed = cx.subscribe(&editor, |_, _, _: &crate::text_input::Changed, cx| cx.notify());
    (editor, changed)
}

/// La herramienta, el color, el grosor, el relleno y el estilo de la última
/// pizarra: la próxima empieza igual. El vistazo de la tira también los elige.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Prefs {
    pub tool: Tool,
    pub color: u32,
    pub width: usize,
    pub fill: Fill,
    pub style: Style,
}

/// Herramientas que dibujan algo. Las demás (mover, recortar, borrar, tomar texto o color)
/// se usan de paso y la pizarra no abre con ellas.
fn draws(tool: Tool) -> bool {
    !matches!(tool, Tool::Select | Tool::Crop | Tool::Grab | Tool::SelectText | Tool::Picker | Tool::Eraser)
}

impl Default for Prefs {
    fn default() -> Self {
        Self { tool: Tool::Pen, color: COLORS[0], width: 1, fill: Fill::Outline, style: Style::default() }
    }
}

/// Cada herramienta con su nombre en `pizarra.txt`.
const TOOL_NAMES: [(Tool, &str); 21] = [
    (Tool::Select, "select"),
    (Tool::Crop, "crop"),
    (Tool::Pen, "pen"),
    (Tool::Highlight, "highlight"),
    (Tool::Line, "line"),
    (Tool::Arrow, "arrow"),
    (Tool::Curve, "curve"),
    (Tool::Rect, "rect"),
    (Tool::Ellipse, "ellipse"),
    (Tool::Step, "step"),
    (Tool::Text, "text"),
    (Tool::Bubble, "bubble"),
    (Tool::Emoji, "emoji"),
    (Tool::Pixelate, "pixelate"),
    (Tool::Focus, "focus"),
    (Tool::Magnify, "magnify"),
    (Tool::Ruler, "ruler"),
    (Tool::Grab, "grab"),
    (Tool::SelectText, "select-text"),
    (Tool::Picker, "picker"),
    (Tool::Eraser, "eraser"),
];

impl Prefs {
    fn file() -> Option<std::path::PathBuf> {
        crate::paths::file("pizarra.txt")
    }

    /// `pen e5484d 1 solid dashed shadow mono`, como lo guarda `save`. Lo que
    /// viene después del grosor puede faltar: así lo guardaban las versiones
    /// anteriores.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split_whitespace();
        let name = parts.next()?;
        let tool = TOOL_NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(tool, _)| *tool)
            // El borrador, el cuentagotas y elegir texto no se recuerdan:
            // abrir con ellos no sirve.
            .filter(|tool| !matches!(tool, Tool::Eraser | Tool::Picker | Tool::SelectText | Tool::Grab))
            .unwrap_or(Tool::Pen);
        let color = u32::from_str_radix(parts.next()?, 16).ok()?;
        let width = parts.next()?.parse::<usize>().ok()?.min(WIDTHS.len() - 1);
        let mut fill = Fill::Outline;
        let mut style = Style::default();
        for word in parts {
            match word {
                "solid" => fill = Fill::Solid,
                "soft" => fill = Fill::Soft,
                "dashed" => style.dashed = true,
                "shadow" => style.shadow = true,
                "mono" => style.font = Font::Mono,
                "hand" => style.font = Font::Hand,
                _ => {}
            }
        }
        Some(Self { tool, color, width, fill, style })
    }

    fn text(&self) -> String {
        let tool = TOOL_NAMES.iter().find(|(t, _)| *t == self.tool).map_or("pen", |(_, n)| n);
        let fill = match self.fill {
            Fill::Outline => "outline",
            Fill::Solid => "solid",
            Fill::Soft => "soft",
        };
        let mut text = format!("{tool} {:06x} {} {fill}", self.color, self.width);
        if self.style.dashed {
            text.push_str(" dashed");
        }
        if self.style.shadow {
            text.push_str(" shadow");
        }
        match self.style.font {
            Font::Sans => {}
            Font::Mono => text.push_str(" mono"),
            Font::Hand => text.push_str(" hand"),
        }
        text
    }

    pub fn load() -> Self {
        Self::file()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::file() {
            let _ = std::fs::write(path, self.text());
        }
    }
}

/// Adónde va además lo dibujado al terminar.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SendTo {
    /// Una página nueva del tablero de Flip.
    Flip,
}

pub enum BoardEvent {
    Done {
        frame: Frame,
        shapes: Vec<Shape>,
        scale: f32,
        send: Option<SendTo>,
        /// Lo que sale: el recorte, en coordenadas de la pizarra.
        crop: Option<(f32, f32, f32, f32)>,
    },
    Closed,
    /// La pizarra necesita una foto de la pantalla sin ella (y sin la pill):
    /// la pill la toma con su ventana fuera de las capturas y la entrega con
    /// `BoardView::snapped`.
    Snap(Snap),
}

/// Para qué es la foto que pide la pizarra.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Snap {
    /// La misma pantalla, sin la pill.
    WithoutPill,
    /// En vivo, «Listo»: la foto sobre la que salen las figuras.
    Finish(Option<SendTo>),
}

impl Drop for BoardView {
    fn drop(&mut self) {
        crate::release::maybe(self.layer.take());
        crate::release::maybe(self.drag_layer.take());
        crate::release::maybe(self.other.take().map(|(_, image)| image));
    }
}

pub struct BoardView {
    frozen: Frozen,
    /// Lo que tapa el notch arriba (la cámara de las MacBook), en lógico: la
    /// barra de herramientas baja eso para no quedar debajo. 0 sin notch.
    top_inset: f32,
    /// Dónde va la imagen dentro del monitor, en lógico: (0, 0) para la
    /// pantalla entera, o donde se tomó una captura para dibujarle encima.
    origin: (f32, f32),
    pub previous: Option<crate::paste::Target>,
    shapes: Vec<Shape>,
    /// Estados anteriores y deshechos: deshacer revierte por igual un trazo,
    /// un borrado o un «limpiar».
    past: Vec<Vec<Shape>>,
    future: Vec<Vec<Shape>>,
    current: Option<Shape>,
    /// Arrastrando el borrador; el estado previo se guardó al primer toque.
    erasing: bool,
    erase_saved: bool,
    /// Los trazos terminados, ya rasterizados.
    layer: Option<Arc<RenderImage>>,
    tool: Tool,
    color: u32,
    width: usize,
    fill: Fill,
    style: Style,
    /// La herramienta de antes del cuentagotas: se vuelve a ella al tomar el color.
    prev_tool: Tool,
    /// El panel de estilo (relleno, punteado, sombra, letra) abierto.
    style_open: bool,
    /// El menú de un grupo de la barra abierto (índice en `GROUPS`).
    menu: Option<usize>,
    /// La última herramienta de cada grupo: el botón la muestra y la elige.
    picks: [Tool; GROUPS.len()],
    /// Cómo sale al terminar, y si su panel está abierto.
    export: Export,
    export_open: bool,
    /// El emoji que pone la herramienta Emoji, y los usados hace poco.
    emoji: String,
    recent_emojis: Vec<String>,
    /// La figura tomada con Mover.
    selected: Option<usize>,
    /// Arrastrándola: desde dónde, cuánto va y cómo estaba todo antes.
    dragging: Option<Dragging>,
    /// La figura que se arrastra, pintada aparte: se corre la imagen, no se
    /// vuelve a pintar todo en cada movimiento.
    drag_layer: Option<Arc<RenderImage>>,
    /// El recorte (x0, y0, x1, y1): al exportar sale solo eso.
    crop: Option<(f32, f32, f32, f32)>,
    /// La escala con que se abrió (Ctrl+0 vuelve a ella) y el tamaño de la
    /// ventana del último cuadro, para el zoom.
    base_scale: f32,
    viewport: (f32, f32),
    /// Los últimos colores de la herramienta Color, junto a la paleta.
    recent: Vec<u32>,
    cursor: (f32, f32),
    /// Primer Esc con algo dibujado: el segundo, dentro de `CLOSE_ARM`, cierra.
    close_armed: Option<Instant>,
    /// El texto que se está escribiendo.
    typing: Option<Typing>,
    /// El foco cambia en el próximo cuadro (hace falta la ventana): al
    /// editor al empezar un texto, a la pizarra al terminarlo.
    focus_editor: bool,
    refocus: bool,
    /// Un aviso corto en vez de la ayuda («Texto copiado», «Oculté 3 datos»).
    notice: Option<(String, Instant)>,
    /// El recuadro de «Copiar texto» mientras el OCR lo lee.
    grabbing: Option<Shape>,
    /// «Ocultar datos» buscando: el botón queda encendido.
    hiding: bool,
    /// El texto de la foto para «Seleccionar texto»: se lee al elegir la
    /// herramienta, una sola vez por pizarra.
    text: Option<TextLayer>,
    /// La herramienta de antes de «Seleccionar texto»: Esc vuelve a ella.
    text_prev_tool: Tool,
    /// La última herramienta que dibuja: con la que abre la próxima pizarra.
    draw_tool: Tool,
    focus: FocusHandle,
    meter: crate::meter::Meter,
    /// La pizarra de la pantalla entera puede alternar la pill y el modo en
    /// vivo; la que se abre sobre una captura ya recortada, no.
    can_snap: bool,
    /// La foto muestra la pill (así se abre).
    pill_shown: bool,
    /// La otra foto (con la pill o sin ella): alternar no congela de nuevo.
    other: Option<(Frame, Arc<RenderImage>)>,
    /// En vivo: se dibuja sobre la pantalla real y la foto se toma al
    /// terminar, como en la mira.
    live: bool,
    /// Esperando la foto que se le pidió a la pill.
    snapping: bool,
    /// Editando una captura del estante: el panel de estilo a la derecha.
    polish: Option<Polish>,
    /// El alto de la barra al editar una captura (en una pantalla angosta, o
    /// con el panel ancho, salta a dos filas): la foto va debajo.
    polish_bar_h: f32,
}

/// «Editar» del estante: la pizarra sobre la captura con el panel de estilo
/// (`photo_editor/`). Se anota y se le da estilo en la misma pantalla: la
/// barra arriba, la foto sobre su fondo al centro y el panel a la derecha,
/// con Copiar y Guardar.
///
/// Al cambiar el lienzo (margen, proporción) o el ancho del panel (la pestaña
/// Texto), la foto y el panel se reacomodan con el mismo resorte espacial
/// (`motion`): un solo dueño, la Pizarra, que en cada cuadro lleva la escala
/// y el origen de la foto a lo que dicen los resortes (`step_polish`).
struct Polish {
    panel: Entity<StylePanel>,
    /// La captura que se edita: Guardar deja la editada a su lado.
    capture: std::path::PathBuf,
    /// El tamaño del monitor, en lógico.
    monitor: (f32, f32),
    /// La escala de 1:1 (un píxel de la captura por píxel de la pantalla): la
    /// foto nunca se agranda más que eso.
    min_scale: f32,
    motion: PolishMotion,
    _events: Subscription,
}

/// Los resortes del reacomodo: el tamaño de la foto (1 / escala), su origen y
/// el ancho del panel. Van juntos: se fijan a la vez y con el mismo resorte.
struct PolishMotion {
    size: crate::anim::SpringTrack,
    x: crate::anim::SpringTrack,
    y: crate::anim::SpringTrack,
    panel_w: crate::anim::SpringTrack,
    /// Moviéndose: la Pizarra sigue a los resortes. Al acercar o alejar a mano
    /// se suelta (si no, los resortes la devolverían).
    moving: bool,
}

impl PolishMotion {
    fn new(panel_w: f32) -> Self {
        let track = |value| crate::anim::SpringTrack::new(value, crate::anim::SpringKind::Spatial);
        Self { size: track(1.0), x: track(0.0), y: track(0.0), panel_w: track(panel_w), moving: false }
    }

    /// Hacia `scale`, `origin` y `panel_w`; sin `animate`, salta.
    fn set(&mut self, scale: f32, origin: (f32, f32), panel_w: f32, animate: bool, now: Instant) {
        let size = 1.0 / scale.max(1e-4);
        if animate {
            self.size.set(size, now);
            self.x.set(origin.0, now);
            self.y.set(origin.1, now);
            self.panel_w.set(panel_w, now);
        } else {
            self.size.snap(size);
            self.x.snap(origin.0);
            self.y.snap(origin.1);
            self.panel_w.snap(panel_w);
        }
        self.moving = true;
    }

    fn running(&self, now: Instant) -> bool {
        self.size.is_running(now) || self.x.is_running(now) || self.y.is_running(now) || self.panel_w.is_running(now)
    }
}

/// La distancia del panel de estilo a los bordes del monitor.
const POLISH_INSET: f32 = 12.0;
/// El aire alrededor de la foto con su fondo, como parte del espacio libre:
/// la foto nunca llena todo, y en una pantalla grande el aire crece.
const POLISH_AIR: f32 = 0.08;
const POLISH_AIR_MIN: f32 = 40.0;
const POLISH_AIR_MAX: f32 = 96.0;

/// Dónde va el panel de estilo en el monitor con ancho `w`: x, y, ancho, alto (lógico).
fn polish_panel_rect(monitor: (f32, f32), w: f32) -> (f32, f32, f32, f32) {
    (monitor.0 - w - POLISH_INSET, POLISH_INSET, w, (monitor.1 - 2.0 * POLISH_INSET).max(200.0))
}

/// El ancho del panel en el monitor: el que pide, sin pasar de la mitad.
fn polish_panel_w(monitor: (f32, f32), wanted: f32) -> f32 {
    wanted.min(monitor.0 * 0.5).max(photo_editor::PANEL_W.min(wanted))
}

/// El espacio libre para la foto con su fondo: a la izquierda del panel (de
/// ancho `panel_w`) y bajo la barra (y su aviso). x, y, ancho, alto.
fn polish_stage(monitor: (f32, f32), bar_h: f32, panel_w: f32) -> (f32, f32, f32, f32) {
    let top = POLISH_INSET + bar_h + 44.0;
    let right = monitor.0 - panel_w - 2.0 * POLISH_INSET;
    let w = (right - POLISH_INSET).max(120.0);
    let h = (monitor.1 - top - POLISH_INSET).max(120.0);
    (POLISH_INSET, top, w, h)
}

/// Cómo cabe un lienzo de `canvas` píxeles en `stage`: la escala (píxeles de
/// la captura por punto) y la esquina del lienzo. Entero y centrado, con aire
/// alrededor, y nunca más grande que 1:1 (`min_scale`).
fn polish_fit(canvas: (f32, f32), stage: (f32, f32, f32, f32), min_scale: f32) -> (f32, (f32, f32)) {
    let (sx, sy, sw, sh) = stage;
    let air = (sw.min(sh) * POLISH_AIR).clamp(POLISH_AIR_MIN, POLISH_AIR_MAX);
    let (aw, ah) = ((sw - 2.0 * air).max(80.0), (sh - 2.0 * air).max(80.0));
    let scale = (canvas.0 / aw).max(canvas.1 / ah).max(min_scale);
    (scale, (sx + (sw - canvas.0 / scale) / 2.0, sy + (sh - canvas.1 / scale) / 2.0))
}

impl EventEmitter<BoardEvent> for BoardView {}

impl TextHost for BoardView {
    fn text_layer(&mut self) -> Option<&mut TextLayer> {
        self.text.as_mut()
    }
}

impl Focusable for BoardView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BoardView {
    pub fn new(
        frozen: Frozen,
        origin: (f32, f32),
        cursor: (f32, f32),
        previous: Option<crate::paste::Target>,
        prefs: Prefs,
        cx: &mut Context<Self>,
    ) -> Self {
        let frozen_scale = frozen.scale;
        Self {
            frozen,
            top_inset: 0.0,
            origin,
            previous,
            shapes: Vec::new(),
            past: Vec::new(),
            future: Vec::new(),
            current: None,
            erasing: false,
            erase_saved: false,
            layer: None,
            // Lo guardado por versiones anteriores puede ser «mover» o «recortar».
            tool: if draws(prefs.tool) { prefs.tool } else { Tool::Pen },
            color: prefs.color,
            width: prefs.width.min(WIDTHS.len() - 1),
            fill: prefs.fill,
            style: prefs.style,
            prev_tool: Tool::Pen,
            style_open: false,
            menu: None,
            picks: std::array::from_fn(|i| {
                let tools = GROUPS[i].tools;
                if tools.contains(&prefs.tool) { prefs.tool } else { tools[0] }
            }),
            export: Export::load(),
            export_open: false,
            emoji: recent_emojis().into_iter().next().unwrap_or_else(|| EMOJIS[0].to_string()),
            recent_emojis: recent_emojis(),
            selected: None,
            dragging: None,
            drag_layer: None,
            crop: None,
            base_scale: frozen_scale,
            viewport: (0.0, 0.0),
            recent: crate::color::load_recents(),
            cursor,
            close_armed: None,
            typing: None,
            focus_editor: false,
            refocus: false,
            notice: None,
            grabbing: None,
            hiding: false,
            text: None,
            text_prev_tool: Tool::Pen,
            draw_tool: if draws(prefs.tool) { prefs.tool } else { Tool::Pen },
            focus: cx.focus_handle(),
            meter: crate::meter::Meter::new("pizarra"),
            can_snap: origin == (0.0, 0.0),
            pill_shown: true,
            other: None,
            live: false,
            snapping: false,
            polish: None,
            polish_bar_h: 0.0,
        }
    }

    /// Mostrar u ocultar la pill en la foto. En vivo vuelve a la foto con la
    /// pill: la pantalla real nunca la trae (es la ventana de la pizarra).
    fn toggle_pill(&mut self, cx: &mut Context<Self>) {
        if self.snapping || !self.can_snap {
            return;
        }
        if self.live {
            self.live = false;
            if self.pill_shown {
                cx.notify();
                return;
            }
        }
        if let Some((frame, image)) = self.other.take() {
            let frame = std::mem::replace(&mut self.frozen.frame, frame);
            let image = std::mem::replace(&mut self.frozen.image, image);
            self.other = Some((frame, image));
            self.pill_shown = !self.pill_shown;
            self.photo_changed();
        } else if self.pill_shown {
            self.snapping = true;
            cx.emit(BoardEvent::Snap(Snap::WithoutPill));
        }
        cx.notify();
    }

    fn toggle_live(&mut self, cx: &mut Context<Self>) {
        if self.snapping || !self.can_snap {
            return;
        }
        self.live = !self.live;
        self.notify_user(
            if self.live {
                t("pill.board.live.on")
            } else {
                t("pill.board.live.off")
            },
            cx,
        );
        cx.notify();
    }

    /// La foto que se pidió con `BoardEvent::Snap`.
    pub(crate) fn snapped(&mut self, snap: Snap, frame: Result<Frame, String>, cx: &mut Context<Self>) {
        self.snapping = false;
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                tracing::warn!(%error, "pizarra: no se pudo tomar la foto");
                self.notify_user(t("pill.board.snapFailed"), cx);
                return;
            }
        };
        match snap {
            Snap::WithoutPill => {
                let Some(image) = capture::image_of(&frame) else {
                    return;
                };
                let frame = std::mem::replace(&mut self.frozen.frame, frame);
                let image = std::mem::replace(&mut self.frozen.image, image);
                self.other = Some((frame, image));
                self.pill_shown = false;
                self.photo_changed();
                cx.notify();
            }
            Snap::Finish(send) => cx.emit(BoardEvent::Done {
                frame,
                shapes: self.shapes.clone(),
                scale: self.frozen.scale,
                send,
                crop: self.crop,
            }),
        }
    }

    /// Otra foto debajo: su texto se lee de nuevo y lo pixelado se rehace.
    fn photo_changed(&mut self) {
        self.text = None;
        self.rebuild_layer();
    }

    /// Un punto de la ventana, en coordenadas de la imagen.
    fn local(&self, p: Point<Pixels>) -> (f32, f32) {
        let (x, y) = self.frozen.local(p);
        (x - self.origin.0, y - self.origin.1)
    }

    fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        self.end_text(cx);
        if tool != Tool::Select {
            self.selected = None;
        }
        if tool == Tool::Picker && self.tool != Tool::Picker {
            self.prev_tool = self.tool;
        }
        // Elegir texto: el OCR de la foto corre la primera vez; después solo
        // se anima la entrada.
        if tool == Tool::SelectText && self.tool != Tool::SelectText {
            self.text_prev_tool = self.tool;
            match self.text.as_mut() {
                Some(layer) => layer.replay(),
                None => self.text = Some(text_select::start(&self.frozen.frame, cx)),
            }
        }
        if tool != Tool::SelectText {
            if let Some(layer) = self.text.as_mut() {
                layer.release();
            }
        }
        if let Some(i) = GROUPS.iter().position(|group| group.tools.contains(&tool)) {
            self.picks[i] = tool;
        }
        self.tool = tool;
        if draws(tool) {
            self.draw_tool = tool;
        }
        cx.notify();
    }

    /// Dónde está la foto en la ventana, para la capa de texto.
    fn text_map(&self) -> Mapping {
        Mapping::new(
            self.frozen.scale,
            (self.frozen.offset.0 + self.origin.0, self.frozen.offset.1 + self.origin.1),
            (self.frozen.frame.width() as f32, self.frozen.frame.height() as f32),
        )
    }

    /// Cambia el estilo y lo aplica al texto en curso.
    fn set_style(&mut self, change: impl FnOnce(&mut Style), cx: &mut Context<Self>) {
        change(&mut self.style);
        self.restyle_text(cx);
        cx.notify();
    }

    /// El cuentagotas: el color de la foto en `p` pasa a ser el de dibujar, y
    /// se vuelve a la herramienta de antes.
    fn pick_color(&mut self, p: (f32, f32), cx: &mut Context<Self>) {
        let frame = &self.frozen.frame;
        let (x, y) = ((p.0 * self.frozen.scale) as i64, (p.1 * self.frozen.scale) as i64);
        if x < 0 || y < 0 || x >= frame.width() as i64 || y >= frame.height() as i64 {
            return;
        }
        let i = (y as usize * frame.width() as usize + x as usize) * 4;
        let (b, g, r) = (frame.bgra[i], frame.bgra[i + 1], frame.bgra[i + 2]);
        self.color = u32::from_be_bytes([0, r, g, b]);
        self.tool = self.prev_tool;
        self.restyle_text(cx);
        self.notify_user(tf("pill.board.colorReady", &[("color", &format!("{:06X}", self.color))]), cx);
    }

    fn prefs(&self) -> Prefs {
        // La de dibujar: terminar moviendo o recortando no hace que la próxima abra así.
        Prefs { tool: self.draw_tool, color: self.color, width: self.width, fill: self.fill, style: self.style }
    }

    // --- Texto --------------------------------------------------------------

    /// Empieza un texto en `p`, o vuelve a editar el que está ahí. `tail`: un
    /// globo, con la colita apuntando ahí.
    fn start_text(&mut self, p: (f32, f32), tail: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let before = self.shapes.clone();
        let existing = if tail.is_some() {
            None
        } else {
            self.shapes.iter().rposition(|shape| shape.tool == Tool::Text && shape.hit(p, 4.0))
        };
        let (at, wrap, color, size, fill, style, tail, body) = match existing {
            Some(index) => {
                // Sale de la capa mientras se edita: el editor va en su lugar.
                let shape = self.shapes.remove(index);
                self.rebuild_layer();
                let (x, y) = shape.points[0];
                let wrap = shape.points.get(1).map_or(TEXT_WRAP_MAX, |end| end.0 - x);
                let tail = shape.points.get(2).copied();
                ((x, y), wrap, shape.color, shape.width, shape.fill, shape.style, tail, shape.text)
            }
            None => {
                let size = TEXT_SIZES[self.width];
                // El clic queda a media altura de la primera línea.
                let at = (p.0, p.1 - size * TEXT_LINE / 2.0);
                let image_w = self.frozen.frame.width() as f32 / self.frozen.scale;
                let wrap = (image_w - at.0).clamp(TEXT_WRAP_MIN, TEXT_WRAP_MAX);
                // Un globo sin fondo no se ve como globo: va lleno.
                let fill = if tail.is_some() && self.fill == Fill::Outline { Fill::Solid } else { self.fill };
                (at, wrap, self.color, size, fill, self.style, tail, String::new())
            }
        };
        let (editor, _changed) = text_editor(&body, color, fill, cx);
        self.typing = Some(Typing { at, wrap, color, size, fill, style, tail, editor, _changed, before });
        self.focus_editor = true;
        cx.notify();
    }

    /// Cambiar el color, el grosor, el relleno o el estilo mientras se escribe
    /// cambia ese texto: el editor se rehace con lo escrito (su color no se
    /// cambia por fuera).
    fn restyle_text(&mut self, cx: &mut Context<Self>) {
        let (color, size, fill, style) = (self.color, TEXT_SIZES[self.width], self.fill, self.style);
        let Some((body, tail)) = self.typing.as_ref().map(|t| (t.editor.read(cx).text().to_string(), t.tail)) else {
            return;
        };
        let fill = if tail.is_some() && fill == Fill::Outline { Fill::Solid } else { fill };
        let (editor, changed) = text_editor(&body, color, fill, cx);
        if let Some(typing) = self.typing.as_mut() {
            typing.color = color;
            typing.size = size;
            typing.fill = fill;
            typing.style = style;
            typing.editor = editor;
            typing._changed = changed;
        }
        self.focus_editor = true;
    }

    /// Termina el texto: lo escrito queda como una forma (si no está vacío).
    fn end_text(&mut self, cx: &mut Context<Self>) {
        let Some(typing) = self.typing.take() else {
            return;
        };
        let body = typing.editor.read(cx).text().trim_end().to_string();
        if !body.trim().is_empty() {
            // Un globo guarda, de tercer punto, adónde apunta su colita.
            let mut points = vec![typing.at, (typing.at.0 + typing.wrap, typing.at.1)];
            points.extend(typing.tail);
            self.shapes.push(Shape {
                tool: Tool::Text,
                color: typing.color,
                width: typing.size,
                points,
                text: body,
                fill: typing.fill,
                style: typing.style,
            });
        }
        // Un solo paso para deshacer, sea texto nuevo, editado o borrado.
        if self.shapes != typing.before {
            self.past.push(typing.before);
            self.future.clear();
        }
        self.rebuild_layer();
        self.refocus = true;
        cx.notify();
    }

    fn rebuild_layer(&mut self) {
        let started = Instant::now();
        let frame = &self.frozen.frame;
        crate::release::maybe(std::mem::replace(&mut self.layer, rasterize(&self.shapes, frame, self.frozen.scale)));
        if std::env::var_os("PILL_FPS").is_some() {
            eprintln!(
                "pizarra: capa de {} trazos en {} ms",
                self.shapes.len(),
                started.elapsed().as_millis()
            );
        }
    }

    /// Guarda el estado actual para deshacer y descarta lo deshecho.
    fn remember(&mut self) {
        self.past.push(self.shapes.clone());
        // Cada paso es una copia de todas las figuras: los más viejos se van.
        if self.past.len() > UNDO_MAX {
            self.past.remove(0);
        }
        self.future.clear();
    }

    fn erase_at(&mut self, p: (f32, f32)) {
        let slack = 4.0;
        if let Some(index) = self.shapes.iter().rposition(|shape| shape.hit(p, slack)) {
            if !self.erase_saved {
                self.remember();
                self.erase_saved = true;
            }
            self.shapes.remove(index);
            self.rebuild_layer();
        }
    }

    fn undo_step(&mut self) {
        self.selected = None;
        if let Some(previous) = self.past.pop() {
            self.future.push(std::mem::replace(&mut self.shapes, previous));
            self.rebuild_layer();
        }
    }

    fn redo_step(&mut self) {
        self.selected = None;
        if let Some(next) = self.future.pop() {
            self.past.push(std::mem::replace(&mut self.shapes, next));
            self.rebuild_layer();
        }
    }

    fn clear_all(&mut self) {
        if !self.shapes.is_empty() {
            self.remember();
            self.shapes.clear();
            self.rebuild_layer();
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.undo_step();
        cx.notify();
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.redo_step();
        cx.notify();
    }

    fn clear(&mut self, _: &Clear, _: &mut Window, cx: &mut Context<Self>) {
        if !self.delete_selected() {
            self.clear_all();
        }
        cx.notify();
    }

    fn done(&mut self, _: &Done, _: &mut Window, cx: &mut Context<Self>) {
        // Eligiendo texto, Enter y Ctrl+C copian lo elegido (la barra sigue
        // teniendo «Listo» para terminar).
        if self.tool == Tool::SelectText {
            if !text_select::copy(self, false, cx) {
                self.notify_user(crate::keymap::hint(t("pill.board.selectFirst")), cx);
            }
            return;
        }
        // Editando una captura, Enter y Ctrl+C copian la editada.
        if self.polish.is_some() {
            self.polish_finish(photo_editor::Finish::Copy, cx);
            return;
        }
        self.finish(cx);
    }

    /// Ctrl+S: editando una captura, guarda la editada junto a la original;
    /// si no, es «Listo».
    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.polish.is_some() && self.tool != Tool::SelectText {
            self.polish_finish(photo_editor::Finish::Save, cx);
            return;
        }
        self.done(&Done, window, cx);
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.end_text(cx);
        self.finish_to(None, cx);
    }

    /// Termina y, además de guardar y copiar, lo manda a Flip o a un agente.
    fn finish_to(&mut self, send: Option<SendTo>, cx: &mut Context<Self>) {
        self.end_text(cx);
        if self.snapping {
            return;
        }
        // En vivo la foto es de ahora, sin la pizarra encima.
        if self.live {
            self.snapping = true;
            cx.emit(BoardEvent::Snap(Snap::Finish(send)));
            return;
        }
        cx.emit(BoardEvent::Done {
            frame: self.frozen.frame.clone(),
            shapes: self.shapes.clone(),
            scale: self.frozen.scale,
            send,
            crop: self.crop,
        });
    }

    fn close(&mut self, _: &Close, _: &mut Window, cx: &mut Context<Self>) {
        // Eligiendo texto, Esc borra la selección y, sin ella, vuelve a la
        // herramienta de antes.
        if self.tool == Tool::SelectText {
            if !self.text.as_mut().is_some_and(TextLayer::escape) {
                let back = self.text_prev_tool;
                self.set_tool(back, cx);
            }
            cx.notify();
            return;
        }
        let armed = self
            .close_armed
            .is_some_and(|at| at.elapsed() < CLOSE_ARM);
        if self.shapes.is_empty() || armed {
            cx.emit(BoardEvent::Closed);
        } else {
            self.close_armed = Some(Instant::now());
            cx.notify();
        }
    }

    fn down(&mut self, p: (f32, f32), cx: &mut Context<Self>) {
        self.cursor = p;
        self.close_armed = None;
        self.menu = None;
        // Un clic fuera del texto lo termina; el siguiente empieza otro.
        if self.typing.is_some() {
            self.end_text(cx);
            return;
        }
        if self.tool == Tool::Text {
            self.start_text(p, None, cx);
        } else if self.tool == Tool::Picker {
            self.pick_color(p, cx);
        } else if self.tool == Tool::Emoji {
            self.place_emoji(p);
        } else if self.tool == Tool::Select {
            self.grab_shape(p);
        } else if self.tool == Tool::Step {
            self.place_step(p);
        } else if self.tool == Tool::Eraser {
            self.erasing = true;
            self.erase_saved = false;
            self.erase_at(p);
        } else {
            self.current = Some(Shape {
                tool: self.tool,
                color: self.color,
                width: WIDTHS[self.width],
                points: vec![p],
                text: String::new(),
                fill: self.fill,
                style: self.style,
            });
        }
        cx.notify();
    }

    fn moved(&mut self, p: (f32, f32), shift: bool, cx: &mut Context<Self>) {
        self.cursor = p;
        if self.erasing {
            self.erase_at(p);
        }
        if let Some(drag) = self.dragging.as_mut() {
            let (dx, dy) = (p.0 - drag.start.0, p.1 - drag.start.1);
            // Shift: solo en horizontal o en vertical.
            drag.delta = if shift { if dx.abs() >= dy.abs() { (dx, 0.0) } else { (0.0, dy) } } else { (dx, dy) };
            cx.notify();
            return;
        }
        if let Some(shape) = self.current.as_mut() {
            let first = shape.points[0];
            match shape.tool {
                // La curva guarda el arrastre entero: se dobla por donde pasó.
                Tool::Pen | Tool::Highlight | Tool::Curve if !shift => {
                    let last = *shape.points.last().unwrap();
                    if distance(last, p) >= MIN_STEP {
                        shape.points.push(p);
                    }
                }
                tool => {
                    let to = if shift { constrain(tool, first, p) } else { p };
                    shape.points = vec![first, to];
                }
            }
            // Medir: el largo se ve mientras se arrastra.
            if shape.tool == Tool::Ruler {
                let (from, to) = (shape.points[0], *shape.points.last().unwrap());
                shape.text = ruler_label(from, to, self.frozen.scale);
            }
        }
        cx.notify();
    }

    // --- Mover --------------------------------------------------------------

    /// Toma la figura de más arriba bajo `p` y empieza a arrastrarla.
    fn grab_shape(&mut self, p: (f32, f32)) {
        self.selected = self.shapes.iter().rposition(|shape| shape.hit(p, 6.0));
        let Some(index) = self.selected else {
            return;
        };
        self.dragging = Some(Dragging { start: p, delta: (0.0, 0.0), before: self.shapes.clone() });
        // Sin ella en la capa de siempre, y ella sola en la suya.
        let frame = &self.frozen.frame;
        let others: Vec<Shape> = self.shapes.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, s)| s.clone()).collect();
        crate::release::maybe(std::mem::replace(&mut self.layer, rasterize(&others, frame, self.frozen.scale)));
        crate::release::maybe(std::mem::replace(&mut self.drag_layer, rasterize(&self.shapes[index..=index], frame, self.frozen.scale)));
    }

    /// Suelta la figura donde quedó (un paso para deshacer).
    fn drop_shape(&mut self, drag: Dragging) {
        crate::release::maybe(self.drag_layer.take());
        if let Some(index) = self.selected.filter(|i| *i < self.shapes.len()) {
            if drag.delta != (0.0, 0.0) {
                self.shapes[index] = self.shapes[index].moved(drag.delta.0, drag.delta.1);
                self.past.push(drag.before);
                self.future.clear();
            }
        }
        self.rebuild_layer();
    }

    /// Supr: la figura tomada; sin ninguna, todo (como antes).
    fn delete_selected(&mut self) -> bool {
        let Some(index) = self.selected.take().filter(|i| *i < self.shapes.len()) else {
            return false;
        };
        self.remember();
        self.shapes.remove(index);
        self.rebuild_layer();
        true
    }

    /// Ctrl+D: una copia un poco corrida, que queda tomada.
    fn duplicate_selected(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected.filter(|i| *i < self.shapes.len()) else {
            return;
        };
        self.remember();
        let copy = self.shapes[index].moved(14.0, 14.0);
        self.shapes.push(copy);
        self.selected = Some(self.shapes.len() - 1);
        self.rebuild_layer();
        cx.notify();
    }

    /// Las flechas corren la figura tomada 1 px (10 con Shift).
    fn nudge(&mut self, dx: f32, dy: f32, window: &Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected.filter(|i| *i < self.shapes.len()) else {
            return;
        };
        let step = if window.modifiers().shift { 10.0 } else { 1.0 };
        self.remember();
        self.shapes[index] = self.shapes[index].moved(dx * step, dy * step);
        self.rebuild_layer();
        cx.notify();
    }

    // --- Zoom ----------------------------------------------------------------

    /// Acerca (`factor` > 1) o aleja la imagen dejando quieto lo que está bajo
    /// el cursor. Solo sobre una captura (no la pantalla entera congelada):
    /// cambia la escala de la vista, y lo dibujado se lleva a la nueva.
    fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let target = self.frozen.scale / factor;
        self.zoom_to(target, cx);
    }

    fn zoom_to(&mut self, target: f32, cx: &mut Context<Self>) {
        if self.origin == (0.0, 0.0) {
            self.notify_user(t("pill.board.zoomOnlyCaptures"), cx);
            return;
        }
        // Acercar a mano suelta el reacomodo: si no, los resortes la devolverían.
        if let Some(polish) = self.polish.as_mut() {
            polish.motion.moving = false;
        }
        // Entre la cuarta parte y cuatro veces lo de al abrir.
        let new = target.clamp(self.base_scale / 4.0, self.base_scale * 4.0);
        if (new - self.frozen.scale).abs() < f32::EPSILON {
            return;
        }
        let k = self.rescale(new, cx);
        let focus = self.cursor;
        self.origin = zoom_origin(self.origin, focus, k);
        self.cursor = (focus.0 * k, focus.1 * k);
        self.rebuild_layer();
        let percent = (self.base_scale / new * 100.0).round();
        self.notify_user(crate::keymap::hint_owned(tf("pill.board.zoomed", &[("percent", &percent)])), cx);
    }

    /// Cambia la escala de la vista a `new` y lleva lo dibujado a ella (las
    /// figuras van en lógico). Devuelve cuánto crece lo de la pantalla.
    fn rescale(&mut self, new: f32, cx: &mut Context<Self>) -> f32 {
        self.end_text(cx);
        self.dragging = None;
        crate::release::maybe(self.drag_layer.take());
        let k = self.frozen.scale / new;
        self.shapes = scale_shapes(&self.shapes, k);
        self.past = self.past.iter().map(|state| scale_shapes(state, k)).collect();
        self.future = self.future.iter().map(|state| scale_shapes(state, k)).collect();
        self.current = None;
        self.crop = self.crop.map(|(x0, y0, x1, y1)| (x0 * k, y0 * k, x1 * k, y1 * k));
        self.frozen.scale = new;
        k
    }

    // --- Editar una captura (con el panel de estilo) ------------------------

    /// Pone el panel de estilo: la pizarra pasa a ser el editor de la captura
    /// `capture`. `monitor` es el tamaño del monitor en lógico y
    /// `device_scale`, su escala.
    pub(crate) fn start_polish(&mut self, capture: std::path::PathBuf, monitor: (f32, f32), device_scale: f32, cx: &mut Context<Self>) {
        let panel = cx.new(|cx| StylePanel::new(&self.frozen.frame, cx));
        let events = cx.subscribe(&panel, |board, _, event: &StyleEvent, cx| {
            match event {
                StyleEvent::Changed => board.fit_polish(true, cx),
                StyleEvent::Finish(finish) => board.polish_finish(*finish, cx),
            }
            cx.notify();
        });
        let panel_w = polish_panel_w(monitor, photo_editor::PANEL_W);
        self.polish = Some(Polish { panel, capture, monitor, min_scale: device_scale, motion: PolishMotion::new(panel_w), _events: events });
        self.fit_polish(false, cx);
        cx.notify();
    }

    /// La foto con su fondo, entera y centrada a la izquierda del panel
    /// (`polish_fit`). Se rehace al cambiar el estilo (el margen o la
    /// proporción cambian el lienzo) o el ancho del panel; con `animate`, se
    /// llega con el resorte. Ctrl+0 vuelve a la escala de aquí.
    fn fit_polish(&mut self, animate: bool, cx: &mut Context<Self>) {
        let Some(polish) = self.polish.as_mut() else {
            return;
        };
        let panel = polish.panel.read(cx);
        let (style, wanted) = (panel.style(), panel.width());
        let (monitor, min_scale) = (polish.monitor, polish.min_scale);
        let panel_w = polish_panel_w(monitor, wanted);
        let colors = Colors::current();
        let stage = polish_stage(monitor, (BAR_H + colors.button() - BUTTON).max(self.polish_bar_h), panel_w);
        // Siempre sobre la captura entera: recortar no la mueve.
        let layout = photo::layout((self.frozen.frame.width(), self.frozen.frame.height()), &style);
        let (fit, corner) = polish_fit((layout.canvas.0 as f32, layout.canvas.1 as f32), stage, min_scale);
        // De la esquina del lienzo a la de la captura dentro de él.
        let origin = (corner.0 + layout.at.0 as f32 / fit, corner.1 + layout.at.1 as f32 / fit);
        self.base_scale = fit;
        let now = Instant::now();
        let animate = animate && !crate::anim::reduced_motion();
        if animate && !polish.motion.moving {
            // Parte de lo que se ve ahora (quizá acercado a mano).
            polish.motion.set(self.frozen.scale, self.origin, polish.motion.panel_w.value(now), false, now);
        }
        polish.motion.set(fit, origin, panel_w, animate, now);
        self.step_polish(now, cx);
    }

    /// Lleva la foto a lo que dicen los resortes del reacomodo. Devuelve si
    /// siguen moviéndose (hay que pedir otro cuadro).
    fn step_polish(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let Some(motion) = self.polish.as_mut().map(|polish| &mut polish.motion).filter(|motion| motion.moving) else {
            return false;
        };
        let running = motion.running(now);
        motion.moving = running;
        let scale = 1.0 / motion.size.value(now).max(1e-4);
        let origin = (motion.x.value(now), motion.y.value(now));
        if (scale - self.frozen.scale).abs() > 1e-6 {
            // Lo de la capa ya está en píxeles de la foto: no hace falta rehacerla.
            let k = self.rescale(scale, cx);
            self.cursor = (self.cursor.0 * k, self.cursor.1 * k);
        }
        // Nunca (0, 0): ese origen es el de la pantalla entera.
        self.origin = (origin.0.max(1.0), origin.1.max(1.0));
        running
    }

    /// El ancho del panel que se ve ahora (crece o se achica con el resorte).
    fn polish_panel_shown(&self, now: Instant) -> Option<f32> {
        self.polish.as_ref().map(|polish| polish.motion.panel_w.value(now).max(1.0))
    }

    /// El recorte en píxeles de la foto (como lo corta `export_frame`).
    fn crop_area(&self) -> Option<photo_editor::Area> {
        let (x0, y0, x1, y1) = self.crop?;
        let (w, h) = (self.frozen.frame.width(), self.frozen.frame.height());
        let scale = self.frozen.scale;
        let clamp = |v: f32, max: u32| (v * scale).round().clamp(0.0, max as f32) as u32;
        let (x0, y0, x1, y1) = (clamp(x0, w), clamp(y0, h), clamp(x1, w), clamp(y1, h));
        (x1 >= x0 + 2 && y1 >= y0 + 2).then_some((x0, y0, x1 - x0, y1 - y0))
    }

    /// El fondo de la vista previa va alrededor de lo que sale: el recorte o
    /// la foto entera.
    fn sync_polish_area(&mut self, cx: &mut Context<Self>) {
        let area = self.crop_area();
        if let Some(polish) = self.polish.as_ref() {
            polish.panel.update(cx, |panel, cx| panel.set_area(area, cx));
        }
    }

    /// Copiar o Guardar del panel (o Enter, Ctrl+C, Ctrl+S): la captura con
    /// lo dibujado, el recorte y el estilo, armada en otro hilo. Copiar cierra
    /// la pizarra; Guardar la deja abierta y avisa en el panel.
    fn polish_finish(&mut self, finish: photo_editor::Finish, cx: &mut Context<Self>) {
        self.end_text(cx);
        let Some(polish) = self.polish.as_ref() else {
            return;
        };
        let panel = polish.panel.clone();
        if !panel.update(cx, |panel, cx| panel.begin_finish(cx)) {
            return;
        }
        let style = panel.read(cx).style();
        let capture = polish.capture.clone();
        let (frame, shapes, scale, crop) = (self.frozen.frame.clone(), self.shapes.clone(), self.frozen.scale, self.crop);
        let suffix = t("pill.photoEditor.editedSuffix");
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    let annotated = export_frame(&frame, &shapes, scale, Export::default(), crop)?;
                    let saved = photo_editor::finish(&annotated, &style, finish, &capture, suffix)?;
                    // Para seguir editando la guardada: la foto limpia y sus figuras.
                    if let Some(path) = saved.as_ref() {
                        if let Err(error) = save_edit(path, &frame, &shapes, scale) {
                            tracing::warn!(%error, "pizarra: no se guardó la edición");
                        }
                    }
                    Ok::<_, String>(saved)
                })
                .await;
            let _ = this.update(cx, |_, cx| {
                let copied = matches!(done, Ok(None));
                panel.update(cx, |panel, cx| panel.finished(done, cx));
                // Copiar es lo último que se hace: copia y se va, como en el estante.
                if copied {
                    cx.emit(BoardEvent::Closed);
                }
            });
        })
        .detach();
    }

    /// La rueda mueve la imagen (si quedó más grande que la ventana); con
    /// Ctrl, acerca o aleja.
    fn wheel(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(40.0));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if crate::keymap::primary_held(&event.modifiers) {
            if dy != 0.0 {
                self.zoom_by(if dy > 0.0 { 1.12 } else { 1.0 / 1.12 }, cx);
            }
            return;
        }
        if self.origin == (0.0, 0.0) {
            return;
        }
        let (w, h) = (self.frozen.frame.width() as f32 / self.frozen.scale, self.frozen.frame.height() as f32 / self.frozen.scale);
        let (vw, vh) = self.viewport;
        // Solo si no cabe; y sin dejar la imagen fuera de la vista.
        let pan = |origin: f32, d: f32, size: f32, view: f32| {
            if size <= view { origin } else { (origin + d).clamp(view - size - 40.0, 40.0) }
        };
        let next = (pan(self.origin.0, dx, w, vw), pan(self.origin.1, dy, h, vh));
        if next != self.origin {
            self.origin = if next == (0.0, 0.0) { (0.5, 0.5) } else { next };
            cx.notify();
        }
    }

    /// Un sello del emoji elegido, centrado donde se hizo clic.
    fn place_emoji(&mut self, p: (f32, f32)) {
        self.remember();
        self.shapes.push(Shape {
            tool: Tool::Emoji,
            color: 0,
            width: EMOJI_SIZES[self.width],
            points: vec![p],
            text: self.emoji.clone(),
            fill: Fill::Outline,
            style: Style::default(),
        });
        self.rebuild_layer();
        remember_emoji(&self.emoji);
        self.recent_emojis.retain(|e| *e != self.emoji);
        self.recent_emojis.insert(0, self.emoji.clone());
        self.recent_emojis.truncate(8);
    }

    /// Los emojis para elegir, bajo la barra mientras la herramienta es Emoji.
    fn emoji_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = Colors::current().scheme.map_or(rgb(0xf0f0ea).into(), |s| s.on_surface);
        let mut list: Vec<String> = self.recent_emojis.clone();
        for emoji in EMOJIS {
            if !list.iter().any(|e| e == emoji) {
                list.push(emoji.to_string());
            }
        }
        let cells = list.into_iter().enumerate().map(|(i, emoji)| {
            let on = emoji == self.emoji;
            let pick = emoji.clone();
            div()
                .id(("board-emoji-pick", i))
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                // Concéntrica con el panel (16 menos su margen de 6).
                .rounded(px(10.))
                .cursor_pointer()
                .text_size(px(18.))
                .font_family(crate::fonts::EMOJI)
                .when(on, |el| el.border_1().border_color(text.opacity(0.7)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.emoji = pick.clone();
                    cx.notify();
                }))
                .child(emoji)
                .hover_bg(("board-emoji-fx", i), text.opacity(if on { 0.14 } else { 0.0 }), text.opacity(0.12))
        });
        card("board-emoji-panel", Colors::current())
            .max_w(px(560.))
            .p(px(6.))
            .flex()
            .flex_wrap()
            .gap(px(2.))
            .children(cells)
    }

    /// Un paso numerado donde se hizo clic: el número que sigue al más alto.
    fn place_step(&mut self, p: (f32, f32)) {
        let next = self
            .shapes
            .iter()
            .filter(|shape| shape.tool == Tool::Step)
            .filter_map(|shape| shape.text.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        self.remember();
        self.shapes.push(Shape {
            tool: Tool::Step,
            color: self.color,
            width: STEP_RADII[self.width],
            points: vec![p],
            text: next.to_string(),
            fill: Fill::Solid,
            style: self.style,
        });
        self.rebuild_layer();
    }

    // --- OCR: copiar texto y ocultar datos -------------------------------------

    /// Muestra `text` un momento en lugar de la ayuda.
    fn notify_user(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some((text.into(), Instant::now()));
        cx.notify();
        // Pasado el aviso, vuelve la ayuda.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR + Duration::from_millis(50)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Lee el texto del recuadro y lo copia.
    fn grab_text(&mut self, shape: Shape, cx: &mut Context<Self>) {
        let Some((w, h, bgra)) = crop(&self.frozen.frame, shape.corners(), self.frozen.scale) else {
            self.notify_user(t("pill.board.boxTooSmall"), cx);
            return;
        };
        self.grabbing = Some(shape);
        self.notify_user(t("pill.board.reading"), cx);
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { crate::ocr::recognize(w, h, &bgra) }).await;
            let _ = this.update(cx, |view, cx| {
                view.grabbing = None;
                match read {
                    Ok(text) if !text.trim().is_empty() => {
                        let count = text.chars().count();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        view.notify_user(tf("pill.board.textCopied", &[("count", &count)]), cx);
                    }
                    Ok(_) => view.notify_user(t("pill.board.noText"), cx),
                    Err(error) => view.notify_user(tf("pill.board.readFailed", &[("error", &error)]), cx),
                }
            });
        })
        .detach();
    }

    /// Busca correos, teléfonos, RUT, claves… en toda la imagen y los pixela.
    fn hide_data(&mut self, cx: &mut Context<Self>) {
        if self.hiding {
            return;
        }
        self.end_text(cx);
        self.hiding = true;
        self.notify_user(t("pill.board.searching"), cx);
        let frame = &self.frozen.frame;
        let (w, h, bgra, scale) = (frame.width(), frame.height(), frame.bgra.clone(), self.frozen.scale);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    crate::ocr::recognize_lines(w, h, &bgra).map(|lines| crate::redact::sensitive_areas(&lines))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.hiding = false;
                match found {
                    Ok(areas) if areas.is_empty() => view.notify_user(t("pill.board.noData"), cx),
                    Ok(areas) => {
                        view.remember();
                        for area in &areas {
                            // Del OCR (píxeles de la foto) a la pizarra.
                            let (x0, y0) = (area.x / scale, area.y / scale);
                            let (x1, y1) = ((area.x + area.w) / scale, (area.y + area.h) / scale);
                            view.shapes.push(Shape {
                                tool: Tool::Pixelate,
                                color: 0,
                                width: WIDTHS[1],
                                points: vec![(x0, y0), (x1, y1)],
                                text: String::new(),
                                fill: Fill::Outline,
                                style: Style::default(),
                            });
                        }
                        view.rebuild_layer();
                        let n = areas.len();
                        let key = if n == 1 { "pill.board.hidOne" } else { "pill.board.hidMany" };
                        view.notify_user(crate::keymap::hint_owned(tf(key, &[("n", &n)])), cx);
                    }
                    Err(error) => view.notify_user(tf("pill.board.readFailed", &[("error", &error)]), cx),
                }
            });
        })
        .detach();
    }

    fn cycle_fill(&mut self, cx: &mut Context<Self>) {
        self.fill = self.fill.next();
        self.restyle_text(cx);
        cx.notify();
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        self.erasing = false;
        if let Some(drag) = self.dragging.take() {
            self.drop_shape(drag);
            cx.notify();
            return;
        }
        if let Some(shape) = self.current.take() {
            // El recorte no es una figura: un arrastre lo pone, un clic lo quita.
            if shape.tool == Tool::Crop {
                let (x0, y0, x1, y1) = shape.corners();
                if x1 - x0 >= 8.0 && y1 - y0 >= 8.0 {
                    self.crop = Some((x0, y0, x1, y1));
                    self.notify_user(t("pill.board.cropSet"), cx);
                } else if self.crop.take().is_some() {
                    self.notify_user(t("pill.board.cropRemoved"), cx);
                }
                self.sync_polish_area(cx);
                cx.notify();
                return;
            }
            let span = shape
                .points
                .last()
                .map(|last| distance(shape.points[0], *last))
                .unwrap_or_default();
            // El globo: se arrastró desde lo que señala hasta donde va el
            // texto; un clic solo es un texto como cualquiera.
            if shape.tool == Tool::Bubble {
                let end = *shape.points.last().unwrap_or(&shape.points[0]);
                let tail = (span >= 12.0).then_some(shape.points[0]);
                self.start_text(end, tail, cx);
                cx.notify();
                return;
            }
            // «Copiar texto» no deja nada: lee el recuadro y lo copia.
            if shape.tool == Tool::Grab {
                if span >= 3.0 {
                    self.grab_text(shape, cx);
                }
                cx.notify();
                return;
            }
            // Un clic con la flecha o el rectángulo no deja una forma vacía.
            let keep = matches!(shape.tool, Tool::Pen | Tool::Highlight) || span >= 3.0;
            if keep {
                self.remember();
                self.shapes.push(shape);
                self.rebuild_layer();
            }
        }
        cx.notify();
    }

    /// Un botón redondo de la barra, como los del dock de Flip: ícono
    /// apagado que se enciende con el cursor; `active`, con su fondo.
    fn button(
        &self,
        id: &'static str,
        icon: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let side = colors.button();
        let el = div()
            .id(id)
            .size(px(side))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(side / 2.0))
            .cursor_pointer()
            .when_some(button_tip(id), |el, label| el.tooltip(tip(label)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                // Deshacer, borrar todo o listo: primero queda el texto en curso.
                view.end_text(cx);
                on_click(view, cx)
            }));
        // M3: botón de ícono estándar; encendido (recortar, el panel abierto),
        // de alternar elegido.
        if let Some(s) = colors.scheme {
            let tone = if active { M3Tone::Selected } else { M3Tone::Standard };
            return el.fx_cx(SharedString::from(format!("{id}-fx")), move |el, h, window, cx| {
                let (el, fg) = crate::hover::m3_tool(el, h, tone, side, &s, window, cx);
                el.child(svg().path(icon).size(px(20.)).text_color(fg))
            });
        }
        el.fx(SharedString::from(format!("{id}-fx")), move |el, h| {
                let fg = if active { text } else { h.mix(text.opacity(0.62), text) };
                el.bg(if active { text.opacity(0.12) } else { h.mix(text.opacity(0.0), text.opacity(0.08 + 0.05 * h.press)) })
                    .child(svg().path(icon).size(px(17. - 1.5 * h.press)).text_color(fg))
            })
    }

    /// Un interruptor con nombre (Pill, En vivo): encendido se ve marcado. En
    /// M3, un botón del grupo conectado (`slot`: cuál de cuántos), con su ✓.
    #[allow(clippy::too_many_arguments)]
    fn toggle_button(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        help: &'static str,
        slot: (usize, usize),
        on_click: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let side = colors.button();
        let el = div()
            .id(id)
            .h(px(side))
            .px(px(12.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .rounded(px(side / 2.0))
            .cursor_pointer()
            .text_size(px(12.))
            .font_family(crate::fonts::UI)
            .tooltip(tip(help))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.end_text(cx);
                on_click(view, cx)
            }));
        if let Some(s) = colors.scheme {
            let chosen = on.then_some((s.secondary_container, s.on_secondary_container));
            return el.fx_cx(SharedString::from(format!("{id}-fx")), move |el, h, window, cx| {
                let (el, fg) = crate::hover::m3_connected(el, h, slot, chosen, side, &s, window, cx);
                el.font_weight(gpui::FontWeight::MEDIUM)
                    .when(on, |el| el.child(svg().path("icons/check.svg").flex_none().size(px(16.)).text_color(fg)))
                    .child(label)
            });
        }
        el.fx(SharedString::from(format!("{id}-fx")), move |el, h| {
                let fg = if on { text } else { h.mix(text.opacity(0.62), text) };
                el.bg(if on { text.opacity(0.14) } else { h.mix(text.opacity(0.0), text.opacity(0.08 + 0.05 * h.press)) })
                    .text_color(fg)
                    .child(label)
            })
    }

    /// El botón de un grupo: la última herramienta que se usó de él. Si no
    /// está elegida, la elige y abre el menú; si ya lo está, lo abre o cierra.
    fn group_button(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let group = &GROUPS[index];
        let active = group.tools.contains(&self.tool);
        let open = self.menu == Some(index);
        let icon = group.icon.unwrap_or_else(|| tool_icon(if active { self.tool } else { self.picks[index] }));
        let many = group.tools.len() > 1 || group.hide;
        // Los de una sola herramienta dicen su nombre y su tecla.
        let tip_text = match TOOLS.iter().find(|(t, ..)| *t == group.tools[0]) {
            Some((_, _, label)) if group.tip.is_empty() => t(*label),
            _ => t(group.tip),
        };
        let label = group.label;
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let side = colors.button();
        let button = div()
            .id(group.id)
            .relative()
            .h(px(side))
            .min_w(px(side))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .when(label.is_some(), |el| el.pl(px(10.)).pr(px(12.)))
            // M3: la flecha va al lado del ícono, como un botón de menú.
            .when(colors.scheme.is_some() && many && label.is_none(), |el| el.pl(px(10.)).pr(px(6.)).gap(px(2.)))
            .rounded(px(side / 2.0))
            .cursor_pointer()
            .text_size(px(12.))
            .font_family(crate::fonts::UI)
            .when(!open, |el| el.tooltip(tip(tip_text)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.end_text(cx);
                if !active {
                    view.set_tool(view.picks[index], cx);
                    view.menu = many.then_some(index);
                } else {
                    view.menu = if open || !many { None } else { Some(index) };
                }
                if view.menu.is_some() {
                    view.style_open = false;
                    view.export_open = false;
                }
                cx.notify();
            }))
            .child(crate::glide::mark(crate::glide::named("board-tools"), index as u64));
        // M3: la herramienta elegida es un botón de alternar elegido (se
        // cuadra con un resorte); con su menú abierto, tonal.
        if let Some(s) = colors.scheme {
            let tone = if active {
                M3Tone::Selected
            } else if open {
                M3Tone::Tonal
            } else {
                M3Tone::Standard
            };
            let button = button.fx_cx(SharedString::from(format!("{}-fx", group.id)), move |el, h, window, cx| {
                let (el, fg) = crate::hover::m3_tool(el, h, tone, side, &s, window, cx);
                el.font_weight(gpui::FontWeight::MEDIUM)
                    .child(svg().path(icon).flex_none().size(px(20.)).text_color(fg))
                    .when_some(label, |el, label| el.child(t(label)))
                    .when(many, |el| {
                        el.child(
                            svg()
                                .path(if open { "icons/chevron-up.svg" } else { "icons/chevron-down.svg" })
                                .flex_none()
                                .size(px(12.))
                                .text_color(fg),
                        )
                    })
            });
            let menu = open.then(|| self.group_menu(index, cx).into_any_element());
            return popover(button, menu, side);
        }
        let button = button
            .fx(SharedString::from(format!("{}-fx", group.id)), move |el, h| {
                let on = active || open;
                let fg = if on { text } else { h.mix(text.opacity(0.62), text) };
                // La activa la pinta la píldora de la barra.
                let bg = if active {
                    text.opacity(0.0)
                } else if open {
                    text.opacity(0.12)
                } else {
                    h.mix(text.opacity(0.0), text.opacity(0.08 + 0.05 * h.press))
                };
                el.bg(bg)
                    .text_color(fg)
                    .child(svg().path(icon).flex_none().size(px(17. - 1.5 * h.press)).text_color(fg))
                    .when_some(label, |el, label| el.child(t(label)))
                    // La esquinita dice que adentro hay más, sin ocupar lugar.
                    .when(many, |el| {
                        el.child(
                            svg()
                                .path("icons/chevron-down.svg")
                                .absolute()
                                .right(px(if label.is_some() { 2. } else { 1. }))
                                .bottom(px(1.))
                                .size(px(8.))
                                .text_color(fg.opacity(0.55)),
                        )
                    })
            });
        let menu = open.then(|| self.group_menu(index, cx).into_any_element());
        popover(button, menu, side)
    }

    /// El menú de un grupo, bajo su botón: cada herramienta con su nombre, su
    /// tecla y qué hace.
    fn group_menu(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let item = |id: SharedString,
                    icon: &'static str,
                    name: &'static str,
                    key: &'static str,
                    help: &'static str,
                    on: bool,
                    cx: &mut Context<Self>,
                    act: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            let row = div()
                .id(id.clone())
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .flex()
                .items_center()
                .gap(px(12.))
                // Concéntrica con el menú (16 menos su margen de 5).
                .rounded(px(11.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.menu = None;
                    act(view, cx);
                    cx.notify();
                }));
            // M3: un ítem de menú; el elegido en `secondary_container`.
            if let Some(s) = colors.scheme {
                let (base, fg) = if on {
                    (s.secondary_container, s.on_secondary_container)
                } else {
                    (s.on_surface.opacity(0.0), s.on_surface)
                };
                let sub = if on { s.on_secondary_container } else { s.on_surface_variant };
                return row
                    .child(svg().path(icon).flex_none().size(px(18.)).text_color(if on { fg } else { s.on_surface_variant }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::MEDIUM).text_color(fg).child(name))
                            .child(div().text_size(px(11.)).text_color(sub).child(help)),
                    )
                    .when(!key.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(gpui_m3::corner::XS)
                                .border_1()
                                .border_color(s.outline_variant)
                                .text_size(px(10.5))
                                .text_color(sub)
                                .child(key),
                        )
                    })
                    .fx(SharedString::from(format!("{id}-fx")), move |el, h| el.bg(crate::hover::m3_layer(base, fg, h)))
                    .into_any_element();
            }
            row
                .child(svg().path(icon).flex_none().size(px(17.)).text_color(if on { text } else { text.opacity(0.7) }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(div().text_size(px(12.5)).text_color(text).child(name))
                        .child(div().text_size(px(11.)).text_color(text.opacity(0.55)).child(help)),
                )
                .when(!key.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(text.opacity(0.14))
                            .text_size(px(10.5))
                            .text_color(text.opacity(0.55))
                            .child(key),
                    )
                })
                .hover_bg(
                    SharedString::from(format!("{id}-fx")),
                    text.opacity(if on { 0.12 } else { 0.0 }),
                    text.opacity(if on { 0.14 } else { 0.07 }),
                )
                .into_any_element()
        };
        let group = &GROUPS[index];
        let mut items: Vec<gpui::AnyElement> = Vec::new();
        for (i, &tool) in group.tools.iter().enumerate() {
            let (name, key) = tool_name(tool);
            items.push(item(
                SharedString::from(format!("{}-m{i}", group.id)),
                tool_icon(tool),
                name,
                key,
                tool_help(tool),
                self.tool == tool,
                cx,
                Box::new(move |view, cx| view.set_tool(tool, cx)),
            ));
        }
        // Detectar datos: lo mismo que pixelar, pero buscando solo qué tapar.
        if group.hide {
            items.push(item(
                SharedString::from(format!("{}-auto", group.id)),
                "icons/sparkles.svg",
                t("pill.board.detect"),
                crate::keymap::hint("Ctrl+H"),
                t("pill.board.detectHelp"),
                self.hiding,
                cx,
                Box::new(|view, cx| view.hide_data(cx)),
            ));
        }
        card("board-group-menu", colors).w(px(280.)).p(px(5.)).flex().flex_col().gap(px(1.)).children(items)
    }

    fn separator(colors: Colors) -> gpui::Div {
        match colors.scheme {
            Some(s) => crate::hover::m3_toolbar_divider(&s),
            None => div().flex_none().w(px(1.)).h(px(20.)).mx(px(4.)).bg(gpui::white().opacity(0.10)),
        }
    }

    /// M3: un botón de ícono de un grupo conectado (deshacer, rehacer y
    /// borrar), como los de `button`.
    fn connected_button(
        &self,
        id: &'static str,
        icon: &'static str,
        slot: (usize, usize),
        s: gpui_m3::Scheme,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let side = crate::hover::M3_TOOL;
        div()
            .id(id)
            .h(px(side))
            .w(px(side + 4.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when_some(button_tip(id), |el, label| el.tooltip(tip(label)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.end_text(cx);
                on_click(view, cx)
            }))
            .fx_cx(SharedString::from(format!("{id}-fx")), move |el, h, window, cx| {
                let (el, fg) = crate::hover::m3_connected(el, h, slot, None, side, &s, window, cx);
                el.child(svg().path(icon).size(px(20.)).text_color(fg))
            })
    }

    /// Las herramientas y acciones, en islas como el dock de Flip: cada isla
    /// junta lo que va junto. Sobre una captura van pegadas a ella, como en
    /// Flameshot; si no caben, saltan a otra fila.
    fn toolbar(&self, framed: bool, max_w: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let side = colors.button();
        // Cada isla es una barra flotante de M3 en Expressive.
        let bar_of = |id: &'static str| match colors.scheme {
            Some(s) => crate::hover::m3_toolbar(id, &s),
            None => island(id),
        };
        // Mover · dibujar, formas, escribir · ocultar, copiar texto · más, borrador.
        // La herramienta elegida es una píldora que se desliza de un botón a otro
        // (recortar está en otra isla: ahí se recoge).
        let current = GROUPS.iter().position(|group| group.tools.contains(&self.tool)).map(|i| i as u64);
        // En M3 no hay píldora: la elegida es un botón de alternar elegido.
        let mut tools = bar_of("board-tools").relative().when(colors.scheme.is_none(), |el| {
            el.child(crate::glide::indicator(
                crate::glide::named("board-tools"),
                current,
                crate::glide::Look { fill: text.opacity(0.12), radius: BUTTON / 2.0, edge: None },
            ))
        });
        for i in 0..GROUPS.len() {
            if matches!(i, 1 | 4 | 6) {
                tools = tools.child(Self::separator(colors));
            }
            let button = self.group_button(i, cx);
            // Ocultar datos tiene su propia marca en la guía.
            tools = tools.child(if GROUPS[i].hide { crate::coach::anchor("board.hide", button) } else { button });
        }
        // El color y el grosor en un punto: el panel tiene lo demás.
        let ink = hsla(self.color, 1.0);
        let dot = 8.0 + 3.0 * self.width as f32;
        let style_open = self.style_open;
        let style = div()
            .id("board-style")
            .size(px(side))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(side / 2.0))
            .cursor_pointer()
            .when(!style_open, |el| el.tooltip(tip(t("pill.board.styleTip"))))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.style_open = !view.style_open;
                view.export_open = false;
                view.menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(11.))
                    .border_2()
                    .border_color(ink)
                    .child(div().size(px(dot)).rounded(px(dot / 2.0)).bg(ink)),
            )
            .fx_cx("board-style-fx", move |el, h, window, cx| match colors.scheme {
                // M3: con su panel abierto, tonal.
                Some(s) => {
                    let tone = if style_open { M3Tone::Tonal } else { M3Tone::Standard };
                    crate::hover::m3_tool(el, h, tone, side, &s, window, cx).0
                }
                None => el.bg(if style_open { text.opacity(0.12) } else { h.mix(text.opacity(0.0), text.opacity(0.08 + 0.05 * h.press)) }),
            });
        let style = popover(style, style_open.then(|| self.style_panel(cx).into_any_element()), side);
        // M3: deshacer, rehacer y borrar son un grupo de botones conectado.
        let history = match colors.scheme {
            Some(s) => bar_of("board-history")
                .child(self.connected_button("board-undo", "icons/undo.svg", (0, 3), s, |view, cx| {
                    view.undo_step();
                    cx.notify();
                }, cx))
                .child(self.connected_button("board-redo", "icons/redo.svg", (1, 3), s, |view, cx| {
                    view.redo_step();
                    cx.notify();
                }, cx))
                .child(self.connected_button("board-clear", "icons/trash.svg", (2, 3), s, |view, cx| {
                    view.clear_all();
                    cx.notify();
                }, cx)),
            None => island("board-history")
                .child(self.button("board-undo", "icons/undo.svg", false, |view, cx| {
                    view.undo_step();
                    cx.notify();
                }, cx))
                .child(self.button("board-redo", "icons/redo.svg", false, |view, cx| {
                    view.redo_step();
                    cx.notify();
                }, cx))
                .child(self.button("board-clear", "icons/trash.svg", false, |view, cx| {
                    view.clear_all();
                    cx.notify();
                }, cx)),
        };
        let export = self.button("board-export", "icons/download.svg", self.export_open, |view, cx| {
            view.export_open = !view.export_open;
            view.style_open = false;
            view.menu = None;
            cx.notify();
        }, cx);
        let export = popover(export, self.export_open.then(|| self.export_panel(cx).into_any_element()), side);
        // «Listo» lleva su nombre: es lo que se busca al terminar.
        let done = div()
            .id("board-done")
            .h(px(side))
            .pl(px(if colors.scheme.is_some() { 14. } else { 10. }))
            .pr(px(if colors.scheme.is_some() { 18. } else { 13. }))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .rounded(px(side / 2.0))
            .cursor_pointer()
            .text_size(px(12.))
            .font_family(crate::fonts::UI)
            .tooltip(tip(t("pill.board.doneTip")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.end_text(cx);
                view.finish(cx)
            }))
            .fx_cx("board-done-fx", move |el, h, window, cx| match colors.scheme {
                // M3: la acción principal, llena en `primary`.
                Some(s) => {
                    let (el, fg) = crate::hover::m3_tool(el, h, M3Tone::Filled, side, &s, window, cx);
                    el.font_weight(gpui::FontWeight::MEDIUM)
                        .text_size(px(13.))
                        .child(svg().path("icons/check.svg").size(px(18.)).text_color(fg))
                        .child(t("pill.board.done"))
                }
                None => el
                    .bg(text.opacity(0.14 + 0.06 * h.t + 0.04 * h.press))
                    .text_color(text)
                    .child(svg().path("icons/check.svg").size(px(16.)).text_color(text))
                    .child(t("pill.board.done")),
            });
        // Editando una captura, exportar y terminar están en el panel de estilo
        // (Copiar y Guardar): aquí quedan recortar y cerrar.
        let polish = self.polish.is_some();
        let guide_id = if polish { PHOTO_GUIDE.id } else { GUIDE.id };
        let output = bar_of("board-output")
            // Recortar no dibuja: decide qué sale al exportar.
            .child(self.button(tool_id(Tool::Crop), "icons/crop.svg", self.tool == Tool::Crop, |view, cx| {
                view.menu = None;
                view.set_tool(Tool::Crop, cx)
            }, cx))
            .when(!polish, |el| {
                el.child(export)
                    .child(self.button("board-flip", "icons/flip.svg", false, |view, cx| view.finish_to(Some(SendTo::Flip), cx), cx))
                    .child(Self::separator(colors))
                    .child(done)
            })
            .child(self.button("board-close", "icons/x.svg", false, |_, cx| cx.emit(BoardEvent::Closed), cx));
        let view = self.can_snap.then(|| {
            bar_of("board-view")
                .when(colors.scheme.is_some(), |el| el.gap(px(2.)))
                .child(self.toggle_button(
                    "board-pill",
                    t("pill.board.pill"),
                    self.pill_shown && !self.live,
                    if self.live {
                        t("pill.board.showFrozenPill")
                    } else if self.pill_shown {
                        t("pill.board.hidePill")
                    } else {
                        t("pill.board.showPill")
                    },
                    (0, 2),
                    Self::toggle_pill,
                    cx,
                ))
                .child(self.toggle_button(
                    "board-live",
                    t("pill.board.liveBtn"),
                    self.live,
                    if self.live {
                        t("pill.board.freezeTip")
                    } else {
                        t("pill.board.liveTip")
                    },
                    (1, 2),
                    Self::toggle_live,
                    cx,
                ))
        });
        div()
            .id("board-bar")
            .max_w(px(max_w))
            .when(!framed, |el| el.pt(px(10.)))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(view)
            .child(crate::coach::anchor("board.tools", tools))
            .child(bar_of("board-ink").child(style))
            .child(history)
            .child(crate::coach::anchor("board.done", output))
            .child(bar_of("board-help-island").child(self.button("board-help", "icons/circle-help.svg", false, move |_, cx| crate::coach::replay(guide_id, cx), cx)))
    }

    /// Color, grosor y estilo, bajo su botón: una fila por cosa.
    fn style_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let option = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>, act: fn(&mut Self, &mut Context<Self>)| {
            let el = div()
                .id(id)
                .px(px(10.))
                .h(px(26.))
                .flex()
                .items_center()
                .rounded(px(13.))
                .text_size(px(12.))
                .cursor_pointer()
                .text_color(if on { text } else { text.opacity(0.62) })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| act(view, cx)))
                .child(label);
            option_look(el, id, on, colors)
        };
        // La paleta, el color propio (del cuentagotas) y los recientes.
        let custom = (!COLORS.contains(&self.color)).then_some(self.color);
        let swatches: Vec<u32> = COLORS
            .iter()
            .copied()
            .chain(custom)
            .chain(self.recent.iter().copied().filter(|c| !COLORS.contains(c) && Some(*c) != custom).take(3))
            .collect();
        let swatches = swatches.into_iter().enumerate().map(|(i, color)| {
            let active = self.color == color;
            let el = div()
                .id(("board-color", i))
                .size(px(if colors.scheme.is_some() { 28. } else { 24. }))
                .flex_none()
                .cursor_pointer()
                .when(i >= COLORS.len(), |el| el.tooltip(crate::hover::tool_tip_text(format!("#{color:06X}").into())))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.color = color;
                    if matches!(view.tool, Tool::Eraser | Tool::Picker) {
                        view.tool = if view.tool == Tool::Picker { view.prev_tool } else { Tool::Pen };
                    }
                    view.restyle_text(cx);
                    cx.notify();
                }));
            // M3: la elegida es una galleta (Cookie); las demás, círculos.
            if colors.scheme.is_some() {
                return el
                    .fx(("board-color-fx", i), move |el, h| {
                        el.child(crate::hover::m3_swatch(("board-color-shape", i), hsla(color, 1.0), active, 28.0, h))
                    })
                    .into_any_element();
            }
            // Anillo al elegir, como las muestras de Flip.
            el.rounded(px(12.))
                .p(px(2.))
                .border_2()
                .border_color(if active { text } else { text.opacity(0.0) })
                .child(div().size_full().rounded(px(10.)).bg(rgb(color)))
                .fx(("board-color-fx", i), move |el, h| {
                    if active { el } else { el.border_color(text.opacity(0.35 * h.t)) }
                })
                .into_any_element()
        })
        .collect::<Vec<_>>();
        let widths = WIDTHS.iter().enumerate().map(|(i, &width)| {
            let active = self.width == i;
            let el = div()
                .id(("board-width", i))
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(14.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.width = i;
                    view.restyle_text(cx);
                    cx.notify();
                }));
            if let Some(s) = colors.scheme {
                return el
                    .fx_cx(("board-width-fx", i), move |el, h, window, cx| {
                        let tone = if active { M3Tone::Selected } else { M3Tone::Standard };
                        let (el, fg) = crate::hover::m3_tool(el, h, tone, 28.0, &s, window, cx);
                        el.child(div().size(px(width + 2.0)).rounded(px(width)).bg(fg))
                    })
                    .into_any_element();
            }
            el.child(div().size(px(width + 2.0)).rounded(px(width)).bg(if active { text } else { text.opacity(0.55) }))
                .hover_bg(
                    ("board-width-fx", i),
                    text.opacity(if active { 0.14 } else { 0.0 }),
                    text.opacity(if active { 0.16 } else { 0.08 }),
                )
                .into_any_element()
        })
        .collect::<Vec<_>>();
        let (fill, style) = (self.fill, self.style);
        card("board-style-panel", colors)
            .w(px(330.))
            .p(px(if colors.scheme.is_some() { 12. } else { 10. }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().flex().flex_wrap().gap(px(4.)).pb(px(4.)).children(swatches))
            .child(row(t("pill.board.width"), widths, colors))
            .child(row(t("pill.board.fillRow"), vec![
                option("st-outline", t("pill.board.outline"), fill == Fill::Outline, cx, |v, cx| v.set_fill(Fill::Outline, cx)),
                option("st-solid", t("pill.board.solid"), fill == Fill::Solid, cx, |v, cx| v.set_fill(Fill::Solid, cx)),
                option("st-soft", t("pill.board.soft"), fill == Fill::Soft, cx, |v, cx| v.set_fill(Fill::Soft, cx)),
            ], colors))
            .child(row(t("pill.board.lineRow"), vec![
                option("st-solid-line", t("pill.board.continuous"), !style.dashed, cx, |v, cx| v.set_style(|s| s.dashed = false, cx)),
                option("st-dashed", t("pill.board.dashed"), style.dashed, cx, |v, cx| v.set_style(|s| s.dashed = true, cx)),
            ], colors))
            .child(row(t("pill.board.shadowRow"), vec![
                option("st-flat", t("pill.board.no"), !style.shadow, cx, |v, cx| v.set_style(|s| s.shadow = false, cx)),
                option("st-shadow", t("pill.board.yes"), style.shadow, cx, |v, cx| v.set_style(|s| s.shadow = true, cx)),
            ], colors))
            .child(row(t("pill.board.fontRow"), vec![
                option("st-sans", Font::Sans.label(), style.font == Font::Sans, cx, |v, cx| v.set_style(|s| s.font = Font::Sans, cx)),
                option("st-mono", Font::Mono.label(), style.font == Font::Mono, cx, |v, cx| v.set_style(|s| s.font = Font::Mono, cx)),
                option("st-hand", Font::Hand.label(), style.font == Font::Hand, cx, |v, cx| v.set_style(|s| s.font = Font::Hand, cx)),
            ], colors))
    }

    /// El panel de exportar, bajo su botón: vale para Listo, Flip y el agente.
    fn export_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text: Hsla = rgb(INK).into();
        let colors = Colors::current();
        let option = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>, act: fn(&mut Export)| {
            let el = div()
                .id(id)
                .px(px(10.))
                .h(px(26.))
                .flex()
                .items_center()
                .rounded(px(13.))
                .text_size(px(12.))
                .cursor_pointer()
                .text_color(if on { text } else { text.opacity(0.62) })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    act(&mut view.export);
                    view.export.save();
                    cx.notify();
                }))
                .child(label);
            option_look(el, id, on, colors)
        };
        let group = |name: &'static str, items: Vec<gpui::AnyElement>| row(name, items, colors);
        let e = self.export;
        card("board-export-panel", colors)
            .w(px(420.))
            .p(px(if colors.scheme.is_some() { 12. } else { 10. }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(group(t("pill.board.sizeRow"), vec![
                option("ex-50", EXPORT_SIZES[0].1, e.size == 0, cx, |x| x.size = 0),
                option("ex-100", EXPORT_SIZES[1].1, e.size == 1, cx, |x| x.size = 1),
                option("ex-200", EXPORT_SIZES[2].1, e.size == 2, cx, |x| x.size = 2),
            ]))
            .child(group(t("pill.board.fileRow"), vec![
                option("ex-png", "PNG", !e.jpeg, cx, |x| x.jpeg = false),
                option("ex-jpg", t("pill.board.jpg"), e.jpeg, cx, |x| x.jpeg = true),
            ]))
            .child(group(t("pill.board.bgRow"), vec![
                option("ex-photo", t("pill.board.withPhoto"), !e.transparent, cx, |x| x.transparent = false),
                option("ex-clear", t("pill.board.drawnOnly"), e.transparent, cx, |x| x.transparent = true),
            ]))
            .child(group(t("pill.board.watermarkRow"), vec![
                option("ex-nomark", t("pill.board.no"), !e.mark, cx, |x| x.mark = false),
                option("ex-mark", t("pill.board.yes"), e.mark, cx, |x| x.mark = true),
            ]))
            .child(group(t("pill.board.frameRow"), vec![
                option("ex-bg0", t("pill.board.none"), e.backdrop == 0, cx, |x| x.backdrop = 0),
                option("ex-bg1", t(BACKDROPS[0].0), e.backdrop == 1, cx, |x| x.backdrop = 1),
                option("ex-bg2", t(BACKDROPS[1].0), e.backdrop == 2, cx, |x| x.backdrop = 2),
                option("ex-bg3", t(BACKDROPS[2].0), e.backdrop == 3, cx, |x| x.backdrop = 3),
                option("ex-bg4", t(BACKDROPS[3].0), e.backdrop == 4, cx, |x| x.backdrop = 4),
            ]))
    }

    fn set_fill(&mut self, fill: Fill, cx: &mut Context<Self>) {
        self.fill = fill;
        self.restyle_text(cx);
        cx.notify();
    }
}

/// Una isla de la barra: una píldora flotante como el dock de Flip.
pub(crate) fn island(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(4.))
        .rounded(px(999.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(gpui::white().opacity(0.08))
        .shadow(vec![drop(8.0, 24.0, 0.32), drop(1.0, 2.0, 0.2)])
}

/// Un panel que flota bajo su botón. En M3, un menú de M3 (`m3_menu`).
fn card(id: &'static str, colors: Colors) -> gpui::Stateful<gpui::Div> {
    if let Some(s) = colors.scheme {
        return crate::hover::m3_menu(id, &s).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    }
    div()
        .id(id)
        .occlude()
        .rounded(px(16.))
        .bg(rgb(CARD))
        .border_1()
        .border_color(gpui::white().opacity(0.08))
        .shadow(vec![drop(10.0, 30.0, 0.4)])
        .font_family(crate::fonts::UI)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn drop(y: f32, blur: f32, alpha: f32) -> gpui::BoxShadow {
    gpui::BoxShadow {
        color: gpui::black().opacity(alpha),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// Una fila de un panel: su nombre a la izquierda y las opciones.
fn row(name: &'static str, items: Vec<gpui::AnyElement>, colors: Colors) -> gpui::Div {
    let text: Hsla = rgb(INK).into();
    let label = colors.scheme.map_or(text.opacity(0.5), |s| s.on_surface_variant);
    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(div().flex_none().w(px(84.)).text_size(px(11.)).text_color(label).child(name))
        .child(div().flex().flex_wrap().items_center().gap(px(2.)).children(items))
}

/// Una opción de un panel (Contorno, Lleno…): en M3, un botón que elegido va
/// en `secondary_container` con su forma más cuadrada; si no, el de siempre.
fn option_look(el: gpui::Stateful<gpui::Div>, id: &'static str, on: bool, colors: Colors) -> gpui::AnyElement {
    let text: Hsla = rgb(INK).into();
    match colors.scheme {
        Some(s) => el
            .fx_cx(SharedString::from(format!("{id}-fx")), move |el, h, window, cx| {
                let tone = if on { M3Tone::Selected } else { M3Tone::Standard };
                let (el, fg) = crate::hover::m3_tool(el, h, tone, 26.0, &s, window, cx);
                el.text_color(if on { fg } else { s.on_surface }).when(on, |el| el.font_weight(gpui::FontWeight::MEDIUM))
            })
            .into_any_element(),
        None => el
            .hover_bg(SharedString::from(format!("{id}-fx")), text.opacity(if on { 0.14 } else { 0.0 }), text.opacity(if on { 0.16 } else { 0.08 }))
            .into_any_element(),
    }
}

/// `button` (de alto `side`) con `panel` abierto debajo, encima de todo y
/// dentro de la pantalla.
fn popover(button: impl IntoElement, panel: Option<gpui::AnyElement>, side: f32) -> gpui::AnyElement {
    div()
        .relative()
        .flex_none()
        .child(button)
        .when_some(panel, |el, panel| {
            el.child(
                div().absolute().top(px(side + 12.)).left(px(-8.)).child(
                    gpui::deferred(gpui::anchored().snap_to_window_with_margin(px(8.)).child(panel)).with_priority(1),
                ),
            )
        })
        .into_any_element()
}

/// El identificador del botón de cada herramienta.
fn tool_id(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => "board-select",
        Tool::Crop => "board-crop",
        Tool::Pen => "board-pen",
        Tool::Highlight => "board-highlight",
        Tool::Line => "board-line",
        Tool::Arrow => "board-arrow",
        Tool::Curve => "board-curve",
        Tool::Rect => "board-rect",
        Tool::Ellipse => "board-ellipse",
        Tool::Step => "board-step",
        Tool::Text => "board-text",
        Tool::Bubble => "board-bubble",
        Tool::Emoji => "board-emoji",
        Tool::Pixelate => "board-pixelate",
        Tool::Focus => "board-focus",
        Tool::Magnify => "board-magnify",
        Tool::Ruler => "board-ruler",
        Tool::Grab => "board-grab",
        Tool::SelectText => "board-select-text",
        Tool::Picker => "board-picker",
        Tool::Eraser => "board-eraser",
    }
}

/// El nombre de cada botón de la barra, con su atajo.
fn button_tip(id: &str) -> Option<&'static str> {
    if let Some((_, _, label)) = TOOLS.iter().find(|(tool, ..)| tool_id(*tool) == id) {
        return Some(t(*label));
    }
    match id {
        "board-undo" => Some(crate::keymap::hint(t("pill.board.undo"))),
        "board-redo" => Some(crate::keymap::hint(t("pill.board.redo"))),
        "board-clear" => Some(t("pill.board.clearAll")),
        "board-export" => Some(t("pill.board.exportTip")),
        "board-flip" => Some(t("pill.board.flipTip")),
        "board-close" => Some(t("pill.board.closeTip")),
        "board-help" => Some(t("pill.coach.replay")),
        _ => None,
    }
}

/// El aviso bajo la barra. En M3, un tooltip rico (`m3_hint`).
fn chip(text: impl Into<SharedString>) -> gpui::Div {
    if let Some(s) = Colors::current().scheme {
        return crate::hover::m3_hint(&s, text);
    }
    div()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(10.))
        .bg(gpui::black().opacity(0.78))
        .text_color(gpui::white())
        .text_size(px(11.))
        .font_family(crate::fonts::UI)
        .child(text.into())
}

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.meter.frame(Instant::now());
        if std::mem::take(&mut self.focus_editor) {
            if let Some(typing) = &self.typing {
                window.focus(&typing.editor.focus_handle(cx), cx);
            }
        }
        if std::mem::take(&mut self.refocus) && self.typing.is_none() {
            window.focus(&self.focus, cx);
        }
        let viewport = window.viewport_size();
        self.viewport = (f32::from(viewport.width), f32::from(viewport.height));
        let (screen_w, screen_h) = (f32::from(viewport.width), f32::from(viewport.height));
        // Editando una captura: la foto y el panel se reacomodan con sus resortes.
        let now = Instant::now();
        self.step_polish(now, cx);
        if self.polish.as_ref().is_some_and(|polish| polish.motion.running(now)) {
            window.request_animation_frame();
        }
        let panel_shown = self.polish_panel_shown(now);
        let scale = self.frozen.scale;
        let (w, h) = (
            self.frozen.frame.width() as f32 / scale,
            self.frozen.frame.height() as f32 / scale,
        );
        // Lo que se está arrastrando y el recuadro que el OCR está leyendo.
        let shapes: Vec<Shape> = self.current.clone().into_iter().chain(self.grabbing.clone()).collect();
        let layer = self.layer.clone();
        // Mover: la figura arrastrada (aparte, corrida) y su recuadro.
        let delta = self.dragging.as_ref().map_or((0.0, 0.0), |drag| drag.delta);
        let drag_layer = self.drag_layer.clone();
        let selection = self.selected.and_then(|i| self.shapes.get(i)).map(|shape| {
            let (x0, y0, x1, y1) = shape.bounds();
            (x0 + delta.0 - 4.0, y0 + delta.1 - 4.0, x1 + delta.0 + 4.0, y1 + delta.1 + 4.0)
        });
        let mut crop = self.crop;
        // El pincel bajo el cursor: el tamaño real de lo que va a pintar.
        let brush = match self.tool {
            Tool::Pen => Some(WIDTHS[self.width]),
            Tool::Highlight => Some(WIDTHS[self.width] * HIGHLIGHT_WIDTH),
            Tool::Eraser => Some(14.0),
            _ => None,
        };
        let cursor = self.cursor;
        let offset = (
            self.frozen.offset.0 + self.origin.0,
            self.frozen.offset.1 + self.origin.1,
        );
        // Sobre una captura, lo de alrededor se oscurece: se dibuja en ella.
        let framed = self.origin != (0.0, 0.0);
        // Editando una captura: su fondo detrás (la vista previa del panel,
        // alrededor de lo que sale), las esquinas del estilo y, fuera de la
        // herramienta Recortar, solo lo recortado, como va a salir.
        let polish = self.polish.as_ref().map(|polish| {
            let panel = polish.panel.read(cx);
            let backdrop = panel.preview().map(|preview| {
                let (ax, ay, aw, ah) = preview.area;
                let layout = photo::layout((aw, ah), &preview.style);
                let left = offset.0 + (ax as f32 - layout.at.0 as f32) / scale;
                let top = offset.1 + (ay as f32 - layout.at.1 as f32) / scale;
                (preview.image.clone(), left, top, layout.canvas.0 as f32 / scale, layout.canvas.1 as f32 / scale)
            });
            let clip = if self.tool == Tool::Crop { None } else { self.crop };
            let (aw, ah) = clip.map_or((w * scale, h * scale), |(x0, y0, x1, y1)| ((x1 - x0) * scale, (y1 - y0) * scale));
            let radius = photo::layout((aw.round() as u32, ah.round() as u32), &panel.style()).radius / scale;
            (polish.panel.clone(), polish.monitor, backdrop, clip, radius)
        });
        let clip = polish.as_ref().and_then(|(_, _, _, clip, _)| *clip);
        // Recortada se ve solo lo que sale: el oscurecido de afuera sobraría.
        if clip.is_some() {
            crop = None;
        }
        // Las esquinas redondeadas en la foto y en lo dibujado (con recorte no
        // se puede: GPUI recorta en rectángulo).
        let corner = polish.as_ref().filter(|_| clip.is_none()).map_or(0.0, |(.., radius)| *radius);
        // Dónde van la foto y sus capas: en la pantalla, o dentro del recorte.
        let (base_x, base_y) = clip.map_or(offset, |(x0, y0, ..)| (-x0, -y0));
        let mut pictures: Vec<gpui::AnyElement> = Vec::new();
        if !self.live {
            pictures.push(img(self.frozen.image.clone()).absolute().left(px(base_x)).top(px(base_y)).w(px(w)).h(px(h)).rounded(px(corner)).into_any_element());
        }
        if let Some(layer) = layer {
            pictures.push(img(layer).absolute().left(px(base_x)).top(px(base_y)).w(px(w)).h(px(h)).rounded(px(corner)).into_any_element());
        }
        if let Some(layer) = drag_layer {
            pictures.push(img(layer).absolute().left(px(base_x + delta.0)).top(px(base_y + delta.1)).w(px(w)).h(px(h)).into_any_element());
        }
        let pictures: Vec<gpui::AnyElement> = match clip {
            Some((x0, y0, x1, y1)) => vec![div()
                .absolute()
                .left(px(offset.0 + x0))
                .top(px(offset.1 + y0))
                .w(px(x1 - x0))
                .h(px(y1 - y0))
                .overflow_hidden()
                .children(pictures)
                .into_any_element()],
            None => pictures,
        };
        let backdrop = polish.as_ref().and_then(|(_, _, backdrop, ..)| backdrop.clone()).map(|(image, left, top, bw, bh)| {
            img(image).absolute().left(px(left)).top(px(top)).w(px(bw)).h(px(bh))
        });
        let brush_color = if self.tool == Tool::Eraser {
            gpui::white()
        } else {
            hsla(self.color, 1.0)
        };
        let hint = if self
            .close_armed
            .is_some_and(|at| at.elapsed() < CLOSE_ARM)
        {
            Some(t("pill.board.hintDiscard").to_string())
        } else if let Some((text, _)) = self.notice.as_ref().filter(|(_, at)| at.elapsed() < NOTICE_FOR) {
            Some(text.clone())
        } else if self.typing.is_some() {
            Some(t("pill.board.hintTyping").to_string())
        } else if self.tool == Tool::SelectText {
            Some(self.text.as_ref().and_then(TextLayer::status).unwrap_or_else(|| {
                crate::keymap::hint_owned(tf("pill.board.hintSelectText", &[("primary", &crate::keymap::primary_label())]))
            }))
        } else if let Some(measure) = self.current.as_ref().filter(|s| s.tool == Tool::Ruler && !s.text.is_empty()) {
            Some(tf("pill.board.hintMeasure", &[("text", &measure.text)]))
        } else if self.tool == Tool::Ruler {
            Some(t("pill.board.hintRuler").to_string())
        } else if self.tool == Tool::Bubble {
            Some(t("pill.board.hintBubble").to_string())
        } else if self.tool == Tool::Magnify {
            Some(t("pill.board.hintMagnify").to_string())
        } else if self.tool == Tool::Select {
            Some(crate::keymap::hint(t("pill.board.hintSelect")).to_string())
        } else if self.tool == Tool::Crop {
            Some(t("pill.board.hintCrop").to_string())
        } else if self.tool == Tool::Emoji {
            Some(tf("pill.board.hintEmoji", &[("emoji", &self.emoji)]))
        } else if self.tool == Tool::Picker {
            Some(t("pill.board.hintPicker").to_string())
        } else if self.tool == Tool::Grab {
            Some(t("pill.board.hintGrab").to_string())
        } else if self.tool == Tool::Text {
            Some(t("pill.board.hintText").to_string())
        } else if self.tool == Tool::Step {
            Some(crate::keymap::hint(t("pill.board.hintStep")).to_string())
        } else if self.tool == Tool::Pixelate {
            Some(crate::keymap::hint(t("pill.board.hintPixelate")).to_string())
        } else if self.tool == Tool::Focus {
            Some(t("pill.board.hintFocus").to_string())
        } else if self.tool == Tool::Curve {
            Some(t("pill.board.hintCurve").to_string())
        } else if matches!(self.tool, Tool::Rect | Tool::Ellipse) {
            TOOLS.iter().find(|(tool, ..)| *tool == self.tool).map(|(_, _, label)| {
                crate::keymap::hint_owned(tf("pill.board.hintShape", &[("label", &t(*label))]))
            })
        } else {
            TOOLS
                .iter()
                .find(|(tool, ..)| *tool == self.tool)
                .map(|(_, _, label)| {
                    crate::keymap::hint_owned(tf("pill.board.hintStroke", &[("label", &t(*label))]))
                })
        };

        // «Seleccionar texto»: la capa sobre la foto y su barra de copiar.
        let now = Instant::now();
        let text_map = self.text_map();
        let (text_paint, text_bar, text_cursor) = match self.text.as_ref().filter(|_| self.tool == Tool::SelectText) {
            Some(layer) => {
                // Solo mientras algo se anima: quieta no pide cuadros.
                if layer.animating(now) {
                    window.request_animation_frame();
                }
                (Some(layer.paint(text_map, now)), layer.toolbar(text_map, cx), Some(layer.cursor_style()))
            }
            None => (None, None, None),
        };

        // El editor del texto en curso, justo donde va a quedar: misma letra,
        // tamaño y alto de línea que `draw_text`, para que al terminar no salte.
        let editor = self.typing.as_ref().map(|t| {
            let line_h = t.size * TEXT_LINE;
            let rows = wrap_lines(t.editor.read(cx).text(), t.wrap, |s| text_width_in(s, t.size, t.style.font)).len().max(1);
            let height = (rows as f32 * line_h).max(f32::from(t.editor.read(cx).content_height(1)));
            // El fondo como va a quedar: etiqueta llena, suave o nada.
            let bg = match t.fill {
                Fill::Solid => hsla(t.color, 1.0),
                Fill::Soft => hsla(SOFT_TEXT_BG.0, SOFT_TEXT_BG.1),
                Fill::Outline => gpui::black().opacity(0.12),
            };
            div()
                .absolute()
                .left(px(offset.0 + t.at.0 - 6.0))
                .top(px(offset.1 + t.at.1 - 3.0))
                .w(px(t.wrap + 12.0))
                .h(px(height + 6.0))
                .rounded(px(6.))
                .border_1()
                .border_color(gpui::white().opacity(0.45))
                .bg(bg)
                // Clics y arrastres dentro son del editor, no de la pizarra.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .top(px(3.))
                        .w(px(t.wrap))
                        .h(px(height))
                        // La misma letra que `draw_text`; la normal en seminegrita.
                        .font_family(t.style.font.family())
                        .when(t.style.font == Font::Sans, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                        .when(t.style.font == Font::Mono, |el| el.font_weight(gpui::FontWeight::BOLD))
                        .text_size(px(t.size))
                        .line_height(px(line_h))
                        .child(t.editor.clone()),
                )
        });
        let m3_scope = crate::theme::scope_m3(cx);
        let coach = crate::coach::overlay(if self.polish.is_some() { &PHOTO_GUIDE } else { &GUIDE }, window, cx);
        // M3: la barra entra con un resorte desde arriba (de la pill); el
        // recorte y la figura elegida van en `primary`.
        let colors = Colors::current();
        let bar_in = colors.scheme.map_or(1.0, |_| crate::hover::m3_bar_entrance("board-bar-in", window, cx));
        let edge = colors.scheme.map_or(gpui::white(), |s| s.primary);
        let bar_h = BAR_H + colors.button() - BUTTON;
        // Escribiendo en la pestaña Texto del panel: las letras son suyas, no atajos.
        let panel_typing = self.polish.as_ref().is_some_and(|polish| polish.panel.read(cx).has_text_focus(window, cx));

        div()
            .id("board")
            .track_focus(&self.focus)
            .key_context(if self.typing.is_some() || panel_typing { TYPING_CONTEXT } else { KEY_CONTEXT })
            .on_action(cx.listener(|v, _: &EndText, _, cx| {
                // Escribiendo en la pestaña Texto del panel, Esc vuelve a la Pizarra.
                if v.typing.is_none() {
                    v.refocus = true;
                    cx.notify();
                }
                v.end_text(cx)
            }))
            .on_action(cx.listener(|v, _: &PickText, _, cx| v.set_tool(Tool::Text, cx)))
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::done))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(|v, _: &PickPen, _, cx| v.set_tool(Tool::Pen, cx)))
            .on_action(cx.listener(|v, _: &PickHighlight, _, cx| v.set_tool(Tool::Highlight, cx)))
            .on_action(cx.listener(|v, _: &PickLine, _, cx| v.set_tool(Tool::Line, cx)))
            .on_action(cx.listener(|v, _: &PickArrow, _, cx| v.set_tool(Tool::Arrow, cx)))
            .on_action(cx.listener(|v, _: &PickCurve, _, cx| v.set_tool(Tool::Curve, cx)))
            .on_action(cx.listener(|v, _: &PickRect, _, cx| v.set_tool(Tool::Rect, cx)))
            .on_action(cx.listener(|v, _: &PickEllipse, _, cx| v.set_tool(Tool::Ellipse, cx)))
            .on_action(cx.listener(|v, _: &PickStep, _, cx| v.set_tool(Tool::Step, cx)))
            .on_action(cx.listener(|v, _: &PickPixelate, _, cx| v.set_tool(Tool::Pixelate, cx)))
            .on_action(cx.listener(|v, _: &PickFocus, _, cx| v.set_tool(Tool::Focus, cx)))
            .on_action(cx.listener(|v, _: &PickGrab, _, cx| v.set_tool(Tool::SelectText, cx)))
            .on_action(cx.listener(|v, _: &PickSelectText, _, cx| v.set_tool(Tool::SelectText, cx)))
            .on_action(cx.listener(|v, _: &SelectAllText, _, cx| {
                // Ctrl+A: todo el texto (con otra herramienta, pasa a elegir texto).
                if v.tool != Tool::SelectText {
                    v.set_tool(Tool::SelectText, cx);
                }
                if let Some(layer) = v.text.as_mut() {
                    layer.select_all();
                }
                cx.notify();
            }))
            .on_action(cx.listener(|v, _: &PickBubble, _, cx| v.set_tool(Tool::Bubble, cx)))
            .on_action(cx.listener(|v, _: &PickMagnify, _, cx| v.set_tool(Tool::Magnify, cx)))
            .on_action(cx.listener(|v, _: &PickRuler, _, cx| v.set_tool(Tool::Ruler, cx)))
            .on_action(cx.listener(|v, _: &PickPicker, _, cx| v.set_tool(Tool::Picker, cx)))
            .on_action(cx.listener(|v, _: &PickEmoji, _, cx| v.set_tool(Tool::Emoji, cx)))
            .on_action(cx.listener(|v, _: &PickSelect, _, cx| v.set_tool(Tool::Select, cx)))
            .on_action(cx.listener(|v, _: &PickCrop, _, cx| v.set_tool(Tool::Crop, cx)))
            .on_action(cx.listener(|v, _: &Duplicate, _, cx| v.duplicate_selected(cx)))
            .on_action(cx.listener(|v, _: &ZoomIn, _, cx| v.zoom_by(1.25, cx)))
            .on_action(cx.listener(|v, _: &ZoomOut, _, cx| v.zoom_by(1.0 / 1.25, cx)))
            .on_action(cx.listener(|v, _: &ZoomReset, _, cx| { let base = v.base_scale; v.zoom_to(base, cx) }))
            .on_scroll(cx.listener(|v, event: &gpui::ScrollEvent, _, cx| v.wheel(event, cx)))
            .on_action(cx.listener(|v, _: &NudgeLeft, w, cx| v.nudge(-1.0, 0.0, w, cx)))
            .on_action(cx.listener(|v, _: &NudgeRight, w, cx| v.nudge(1.0, 0.0, w, cx)))
            .on_action(cx.listener(|v, _: &NudgeUp, w, cx| v.nudge(0.0, -1.0, w, cx)))
            .on_action(cx.listener(|v, _: &NudgeDown, w, cx| v.nudge(0.0, 1.0, w, cx)))
            .on_action(cx.listener(|v, _: &ToggleDashed, _, cx| v.set_style(|s| s.dashed = !s.dashed, cx)))
            .on_action(cx.listener(|v, _: &ToggleShadow, _, cx| v.set_style(|s| s.shadow = !s.shadow, cx)))
            .on_action(cx.listener(|v, _: &HideData, _, cx| v.hide_data(cx)))
            .on_action(cx.listener(|v, _: &CycleFill, _, cx| v.cycle_fill(cx)))
            .on_action(cx.listener(|v, _: &PickEraser, _, cx| v.set_tool(Tool::Eraser, cx)))
            .size_full()
            .relative()
            .cursor(text_cursor.unwrap_or(if self.tool == Tool::Text { CursorStyle::IBeam } else { CursorStyle::Crosshair }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    // Un clic en la foto saca el foco de la pestaña Texto del panel.
                    if view.typing.is_none() && !view.focus.is_focused(window) {
                        window.focus(&view.focus, cx);
                    }
                    if view.tool == Tool::SelectText && view.typing.is_none() {
                        view.close_armed = None;
                        let map = view.text_map();
                        if let Some(layer) = view.text.as_mut() {
                            layer.press(map, event.position, event.click_count, event.modifiers.shift);
                        }
                        cx.notify();
                        return;
                    }
                    let p = view.local(event.position);
                    view.down(p, cx)
                }),
            )
            // Mantener Shift (la palabra) o Ctrl/⌘ (todo) eligiendo texto.
            .on_modifiers_changed(cx.listener(|view, event: &gpui::ModifiersChangedEvent, window, cx| {
                if view.tool == Tool::SelectText && view.typing.is_none() {
                    let map = view.text_map();
                    text_select::modifiers_changed(view, map, &event.modifiers, window, cx);
                }
            }))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                let p = view.local(event.position);
                if view.tool == Tool::SelectText {
                    view.cursor = p;
                    let map = view.text_map();
                    if let Some(layer) = view.text.as_mut() {
                        if layer.moved(map, event.position) {
                            cx.notify();
                        }
                    }
                    return;
                }
                view.moved(p, event.modifiers.shift, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, _, cx| {
                    if view.tool == Tool::SelectText {
                        if let Some(layer) = view.text.as_mut() {
                            layer.release();
                        }
                        cx.notify();
                        return;
                    }
                    view.up(cx)
                }),
            )
            .when(framed, |el| {
                el.child(div().absolute().size_full().bg(gpui::black().opacity(0.7)))
            })
            .children(backdrop)
            .children(pictures)
            // El recorte oscurece lo que no sale; la selección, su recuadro.
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        if let Some((x0, y0, x1, y1)) = crop {
                            let dim = gpui::black().opacity(0.55);
                            for (a, b, c, d) in [(0.0, 0.0, w, y0), (0.0, y1, w, h), (0.0, y0, x0, y1), (x1, y0, w, y1)] {
                                if c > a && d > b {
                                    let mut builder = PathBuilder::fill();
                                    let corners = [(a, b), (c, b), (c, d), (a, d)].map(|p| gpoint(p, offset));
                                    builder.add_polygon(&corners, true);
                                    if let Ok(path) = builder.build() {
                                        window.paint_path(path, dim);
                                    }
                                }
                            }
                            outline(window, (x0, y0, x1, y1), offset, edge.opacity(0.9));
                        }
                        if let Some(rect) = selection {
                            outline(window, rect, offset, edge);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(text_paint.map(|paint| {
                canvas(|_, _, _| {}, move |_, _, window, _| paint.paint(window))
                    .absolute()
                    .size_full()
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        let started = Instant::now();
                        let points: usize = shapes.iter().map(|shape| shape.points.len()).sum();
                        for shape in &shapes {
                            paint_shape(shape, offset, window);
                        }
                        if std::env::var_os("PILL_FPS").is_some() && started.elapsed().as_millis() > 8 {
                            eprintln!(
                                "pizarra: pintar {} trazos ({points} puntos) tomó {} ms",
                                shapes.len(),
                                started.elapsed().as_millis()
                            );
                        }
                        if let Some(size) = brush {
                            let ring = Shape {
                                tool: Tool::Ellipse,
                                color: 0,
                                width: 1.0,
                                points: vec![
                                    (cursor.0 - size / 2.0, cursor.1 - size / 2.0),
                                    (cursor.0 + size / 2.0, cursor.1 + size / 2.0),
                                ],
                                text: String::new(),
                                fill: Fill::Outline,
                                style: Style::default(),
                            };
                            for prim in ring.prims() {
                                if let Prim::Stroke { points, .. } = prim {
                                    let mut builder = PathBuilder::stroke(px(1.0));
                                    let gpoints: Vec<_> =
                                        points.into_iter().map(|p| gpoint(p, offset)).collect();
                                    builder.add_polygon(&gpoints, true);
                                    if let Ok(path) = builder.build() {
                                        window.paint_path(path, brush_color.opacity(0.9));
                                    }
                                }
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(editor)
            .children(text_bar)
            .child({
                // Sobre una captura, la barra va debajo de ella (o arriba si no
                // cabe), centrada y dentro de la pantalla.
                let bar = div()
                    .absolute()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .opacity((bar_in * 1.5).clamp(0.0, 1.0));
                // Lo que le falta por entrar, corrido hacia arriba.
                let rise = -16.0 * (1.0 - bar_in);
                // En una pantalla angosta la barra salta a dos filas.
                let bar_w = TOOLBAR_W.min(screen_w - 16.0);
                let emojis = (self.tool == Tool::Emoji).then(|| self.emoji_panel(cx));
                if let Some((_, monitor, ..)) = polish.as_ref() {
                    // Editando una captura: arriba, sobre lo que queda a la
                    // izquierda del panel de estilo.
                    let (panel_x, ..) = polish_panel_rect(*monitor, panel_shown.unwrap_or(photo_editor::PANEL_W));
                    let bar_w = (panel_x - 16.0).max(120.0);
                    // Se mide la barra: si cambia de alto (salta a dos filas), la foto se reacomoda.
                    let board = cx.entity().downgrade();
                    let measure = canvas(
                        move |bounds, _, cx| {
                            let h = f32::from(bounds.size.height);
                            let _ = board.update(cx, |board, cx| {
                                if (board.polish_bar_h - h).abs() > 0.5 {
                                    // La primera medida (al abrir) no se anima.
                                    let animate = board.polish_bar_h > 0.0;
                                    board.polish_bar_h = h;
                                    board.fit_polish(animate, cx);
                                    cx.notify();
                                }
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full();
                    bar.left(px(self.frozen.offset.0 + 8.0))
                        .top(px(self.frozen.offset.1 + POLISH_INSET + rise))
                        .w(px(bar_w))
                        .child(div().relative().child(self.toolbar(true, bar_w.min(TOOLBAR_W), cx)).child(measure))
                        .children(emojis)
                        .children(hint.map(chip))
                } else if framed {
                    let left = (offset.0 + w / 2.0 - bar_w / 2.0)
                        .clamp(8.0, (screen_w - bar_w - 8.0).max(8.0));
                    let below = offset.1 + h + 10.0;
                    let top = if below + bar_h + 40.0 < screen_h {
                        below
                    } else {
                        (offset.1 - bar_h - 40.0).max(8.0 + self.top_inset)
                    };
                    bar.left(px(left))
                        .top(px(top + rise))
                        .w(px(bar_w))
                        .child(self.toolbar(true, bar_w, cx))
                        .children(emojis)
                        .children(hint.map(chip))
                } else {
                    bar.top(px(self.top_inset + rise))
                        .w_full()
                        .child(self.toolbar(false, bar_w, cx))
                        .children(emojis)
                        .children(hint.map(chip))
                }
            })
            // El panel de estilo, a la derecha y de alto entero.
            .children(polish.map(|(panel, monitor, ..)| {
                let (x, y, pw, ph) = polish_panel_rect(monitor, panel_shown.unwrap_or(photo_editor::PANEL_W));
                div()
                    .absolute()
                    .left(px(self.frozen.offset.0 + x))
                    .top(px(self.frozen.offset.1 + y))
                    .w(px(pw))
                    .h(px(ph))
                    .child(panel)
            }))
            .children(coach)
            .children(m3_scope)
    }
}

// --- Emojis -----------------------------------------------------------------------

/// Los emojis a mano en el panel de sellos, después de los recientes.
pub(crate) const EMOJIS: [&str; 40] = [
    "✅", "❌", "⚠️", "❗", "❓", "💡", "⭐", "🔥", "👉", "👈", "👆", "👇", "👍", "👎", "👀", "🎯",
    "🚀", "🎉", "❤️", "😀", "😂", "😅", "🤔", "😍", "😎", "🙌", "👏", "🐛", "🔒", "🔑", "📌", "📎",
    "✏️", "🗑️", "⏰", "📅", "💬", "🔗", "1️⃣", "2️⃣",
];
/// El tamaño de un sello según el grosor elegido.
const EMOJI_SIZES: [f32; 3] = [28.0, 44.0, 72.0];

/// Las fuentes para los emojis: Segoe UI Emoji (a color) y Segoe UI de
/// respaldo. Se cargan una vez.
fn emoji_fonts() -> Option<std::sync::Arc<usvg::fontdb::Database>> {
    static DB: OnceLock<Option<std::sync::Arc<usvg::fontdb::Database>>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        for path in crate::fonts::files(crate::fonts::Kind::Emoji) {
            let _ = db.load_font_file(path);
        }
        (db.len() > 0).then(|| std::sync::Arc::new(db))
    })
    .clone()
}

/// El emoji pintado a color en un cuadrado de `side` píxeles.
fn emoji_pixmap(emoji: &str, side: u32) -> Option<tiny_skia::Pixmap> {
    let side = side.clamp(8, 1024);
    // Lo que se dibujó con ese emoji y tamaño ya está pintado.
    static CACHE: std::sync::Mutex<Vec<(String, u32, tiny_skia::Pixmap)>> = std::sync::Mutex::new(Vec::new());
    if let Ok(cache) = CACHE.lock() {
        if let Some((_, _, pixmap)) = cache.iter().find(|(e, s, _)| e == emoji && *s == side) {
            return Some(pixmap.clone());
        }
    }
    let size = side as f32 * 0.82;
    let escaped = emoji.replace('&', "&amp;").replace('<', "&lt;");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}"><text x="{x}" y="{y}" font-family="{family}" font-size="{size}" text-anchor="middle">{escaped}</text></svg>"#,
        x = side as f32 / 2.0,
        y = side as f32 * 0.82,
        family = crate::fonts::EMOJI,
    );
    let options = usvg::Options { fontdb: emoji_fonts()?, ..usvg::Options::default() };
    let tree = usvg::Tree::from_str(&svg, &options).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() > 64 {
            cache.remove(0);
        }
        cache.push((emoji.to_string(), side, pixmap.clone()));
    }
    Some(pixmap)
}

/// Un sello de emoji centrado en su punto, a resolución física.
fn draw_emoji(pixmap: &mut tiny_skia::Pixmap, shape: &Shape, scale: f32) {
    let Some(&center) = shape.points.first() else {
        return;
    };
    let side = (shape.width * scale).round() as u32;
    let Some(stamp) = emoji_pixmap(&shape.text, side) else {
        return;
    };
    let (x, y) = (center.0 * scale - side as f32 / 2.0, center.1 * scale - side as f32 / 2.0);
    pixmap.draw_pixmap(
        x.round() as i32,
        y.round() as i32,
        stamp.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );
}

/// Los emojis usados hace poco, primero el último.
fn recent_emojis() -> Vec<String> {
    crate::paths::file("pizarra-emojis.txt")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.lines().map(str::to_string).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

fn remember_emoji(emoji: &str) {
    let mut recent = recent_emojis();
    recent.retain(|e| e != emoji);
    recent.insert(0, emoji.to_string());
    recent.truncate(8);
    if let Some(path) = crate::paths::file("pizarra-emojis.txt") {
        let _ = std::fs::write(path, recent.join("\n"));
    }
}

// --- Exportar -------------------------------------------------------------------

/// Cómo sale lo dibujado al terminar: tamaño, formato del archivo, con la
/// foto o solo lo dibujado, y con marca de agua. El portapapeles siempre
/// recibe la imagen (PNG); el formato es el del archivo guardado.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Export {
    /// 0: 50 %, 1: 100 %, 2: 200 %.
    pub size: usize,
    pub jpeg: bool,
    /// Solo lo dibujado, sobre fondo transparente.
    pub transparent: bool,
    pub mark: bool,
    /// El marco: 0 ninguno; si no, el degradado de `BACKDROPS` (uno menos).
    pub backdrop: usize,
}

impl Default for Export {
    fn default() -> Self {
        Self { size: 1, jpeg: false, transparent: false, mark: false, backdrop: 0 }
    }
}

const EXPORT_SIZES: [(f32, &str); 3] = [(0.5, "50 %"), (1.0, "100 %"), (2.0, "200 %")];
/// Los marcos: un degradado en diagonal detrás de la captura.
const BACKDROPS: [(&str, u32, u32); 4] = [
    ("pill.board.backdrop.sunset", 0xFF7E5F, 0xFEB47B),
    ("pill.board.backdrop.ocean", 0x2193B0, 0x6DD5ED),
    ("pill.board.backdrop.mint", 0x43CEA2, 0x185A9D),
    ("pill.board.backdrop.graphite", 0x232526, 0x5A5F63),
];

/// La captura sobre un marco: degradado alrededor, esquinas redondeadas y
/// una sombra suave debajo.
fn frame_backdrop(image: &tiny_skia::Pixmap, backdrop: usize) -> Option<tiny_skia::Pixmap> {
    use tiny_skia::{Color, FillRule, GradientStop, LinearGradient, Mask, Paint, PixmapPaint, Point, SpreadMode, Transform};
    let (_, from, to) = *BACKDROPS.get(backdrop.checked_sub(1)?)?;
    let (w, h) = (image.width() as f32, image.height() as f32);
    let pad = (w.max(h) * 0.06).max(24.0).round();
    let radius = (w.min(h) * 0.02 + 8.0).min(28.0);
    let (bw, bh) = ((w + pad * 2.0) as u32, (h + pad * 2.0) as u32);
    let mut out = tiny_skia::Pixmap::new(bw, bh)?;
    let color = |c: u32| {
        let [_, r, g, b] = c.to_be_bytes();
        Color::from_rgba8(r, g, b, 255)
    };
    let shader = LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(bw as f32, bh as f32),
        vec![GradientStop::new(0.0, color(from)), GradientStop::new(1.0, color(to))],
        SpreadMode::Pad,
        Transform::identity(),
    )?;
    let full = tiny_skia::Rect::from_xywh(0.0, 0.0, bw as f32, bh as f32)?;
    out.fill_rect(full, &Paint { shader, anti_alias: true, ..Paint::default() }, Transform::identity(), None);
    let rounded = |x: f32, y: f32, w: f32, h: f32, r: f32| polyline(&rounded_rect(x, y, x + w, y + h, r), true);
    // La sombra: unas capas cada vez más anchas y más tenues.
    for i in (1..=6).rev() {
        let grow = i as f32 * pad * 0.05;
        let mut shade = Paint::default();
        shade.set_color_rgba8(0, 0, 0, 14);
        shade.anti_alias = true;
        if let Some(path) = rounded(pad - grow, pad - grow + pad * 0.12, w + grow * 2.0, h + grow * 2.0, radius + grow) {
            out.fill_path(&path, &shade, FillRule::Winding, Transform::identity(), None);
        }
    }
    // La captura, recortada con las esquinas redondeadas.
    let mut mask = Mask::new(bw, bh)?;
    if let Some(path) = rounded(pad, pad, w, h, radius) {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    }
    out.draw_pixmap(pad as i32, pad as i32, image.as_ref(), &PixmapPaint::default(), Transform::identity(), Some(&mask));
    Some(out)
}
const JPEG_QUALITY: u8 = 88;

impl Export {
    fn file() -> Option<std::path::PathBuf> {
        crate::paths::file("pizarra-exportar.txt")
    }

    /// `100 png photo nomark`, como lo guarda `save`.
    fn parse(text: &str) -> Self {
        let mut export = Self::default();
        for word in text.split_whitespace() {
            match word {
                "50" => export.size = 0,
                "100" => export.size = 1,
                "200" => export.size = 2,
                "jpg" => export.jpeg = true,
                "png" => export.jpeg = false,
                "transparent" => export.transparent = true,
                "photo" => export.transparent = false,
                "mark" => export.mark = true,
                "nomark" => export.mark = false,
                bg if bg.starts_with("bg") => {
                    export.backdrop = bg[2..].parse::<usize>().unwrap_or(0).min(BACKDROPS.len());
                }
                _ => {}
            }
        }
        export
    }

    fn text(&self) -> String {
        format!(
            "{} {} {} {} bg{}",
            ["50", "100", "200"][self.size.min(2)],
            if self.jpeg { "jpg" } else { "png" },
            if self.transparent { "transparent" } else { "photo" },
            if self.mark { "mark" } else { "nomark" },
            self.backdrop,
        )
    }

    pub fn load() -> Self {
        Self::file().and_then(|path| std::fs::read_to_string(path).ok()).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::file() {
            let _ = std::fs::write(path, self.text());
        }
    }
}

/// El texto de la marca de agua: `pizarra-marca.txt` si existe; si no, el
/// usuario de Windows.
fn mark_text() -> String {
    crate::paths::file("pizarra-marca.txt")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| "Atic".to_string())
}

/// La marca de agua abajo a la derecha: blanca, con un borde oscuro que la
/// deja leer sobre cualquier foto.
fn draw_watermark(pixmap: &mut tiny_skia::Pixmap, text: &str) {
    let Some(face) = font() else {
        return;
    };
    let size = (pixmap.height() as f32 * 0.028).clamp(12.0, 44.0);
    let (ascent, descent) = metrics(face, size);
    let pad = size * 0.7;
    let x = pixmap.width() as f32 - pad - text_width(text, size);
    let baseline = pixmap.height() as f32 - pad - descent;
    let _ = ascent;
    let mut path = tiny_skia::PathBuilder::new();
    glyph_line(&mut path, face, text, x, baseline, size);
    let Some(path) = path.finish() else {
        return;
    };
    let mut edge = tiny_skia::Paint::default();
    edge.set_color_rgba8(0, 0, 0, 150);
    edge.anti_alias = true;
    let stroke = tiny_skia::Stroke { width: (size * 0.12).max(1.5), line_join: tiny_skia::LineJoin::Round, ..tiny_skia::Stroke::default() };
    pixmap.stroke_path(&path, &edge, &stroke, tiny_skia::Transform::identity(), None);
    let mut ink = tiny_skia::Paint::default();
    ink.set_color_rgba8(255, 255, 255, 220);
    ink.anti_alias = true;
    pixmap.fill_path(&path, &ink, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
}

/// La imagen final según `opts`, en BGRA con alfa directo.
pub fn export_frame(
    photo: &Frame,
    shapes: &[Shape],
    scale: f32,
    opts: Export,
    crop: Option<(f32, f32, f32, f32)>,
) -> Result<Frame, String> {
    let (w, h) = (photo.width(), photo.height());
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("tamaño inválido")?;
    if !opts.transparent {
        for (dst, src) in pixmap.data_mut().chunks_exact_mut(4).zip(photo.bgra.chunks_exact(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
    }
    draw_shapes(&mut pixmap, shapes, scale, photo);
    // El recorte, antes de la marca y del marco (que van alrededor de él).
    if let Some((x0, y0, x1, y1)) = crop {
        let clamp = |v: f32, max: u32| (v * scale).round().clamp(0.0, max as f32) as i32;
        let (x0, y0, x1, y1) = (clamp(x0, w), clamp(y0, h), clamp(x1, w), clamp(y1, h));
        if x1 - x0 >= 2 && y1 - y0 >= 2 {
            let mut cut = tiny_skia::Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32).ok_or("recorte inválido")?;
            cut.draw_pixmap(-x0, -y0, pixmap.as_ref(), &tiny_skia::PixmapPaint::default(), tiny_skia::Transform::identity(), None);
            pixmap = cut;
        }
    }
    if opts.mark {
        draw_watermark(&mut pixmap, &mark_text());
    }
    // El marco va alrededor, así que agranda la imagen.
    if let Some(framed) = frame_backdrop(&pixmap, opts.backdrop) {
        pixmap = framed;
    }
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    let factor = EXPORT_SIZES[opts.size.min(2)].0;
    let (rgba, w, h) = if (factor - 1.0).abs() > f32::EPSILON {
        let image = image::RgbaImage::from_raw(w, h, rgba).ok_or("imagen inválida")?;
        let (nw, nh) = (((w as f32 * factor).round() as u32).max(1), ((h as f32 * factor).round() as u32).max(1));
        let resized = image::imageops::resize(&image, nw, nh, image::imageops::FilterType::Lanczos3);
        (resized.into_raw(), nw, nh)
    } else {
        (rgba, w, h)
    };
    let mut bgra = rgba;
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let bounds = atic_capture::Rect { x: photo.bounds.x, y: photo.bounds.y, width: w, height: h };
    Ok(Frame::new(bounds, bgra))
}

/// Guarda la imagen exportada (PNG o JPG) en las capturas y la deja en el
/// portapapeles. Corre en un hilo de fondo.
pub fn save_export(frame: &Frame, opts: Export) -> Result<Saved, String> {
    let png = frame.to_png().map_err(|e| e.to_string())?;
    let dir = crate::paths::captures_dir().ok_or("sin carpeta de capturas")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut name = atic_capture::naming::unique_capture_filename(&dir);
    let bytes = if opts.jpeg {
        name = std::path::Path::new(&name).with_extension("jpg").to_string_lossy().into_owned();
        frame.to_jpeg(JPEG_QUALITY).map_err(|e| e.to_string())?
    } else {
        png.clone()
    };
    let path = dir.join(name);
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    crate::clip_image::write(frame.width(), frame.height(), &frame.bgra, &png)?;
    Ok(Saved { path, png, width: frame.width(), height: frame.height(), frame: frame.clone() })
}

// --- Seguir editando después ----------------------------------------------------
//
// Al terminar, junto a la captura quedan la foto sin marcas y las figuras
// (`pizarra-ediciones/<captura>/`). Si esa captura se vuelve a abrir en la
// pizarra, vuelve limpia y con las figuras editables: se pueden borrar,
// cambiar o agregar, y al terminar sale una captura nueva.

/// Todo lo que cambia de tamaño con el zoom de la pizarra, por `factor`:
/// puntos y grosor. Las figuras se guardan en píxeles de la foto.
fn scale_shapes(shapes: &[Shape], factor: f32) -> Vec<Shape> {
    shapes
        .iter()
        .map(|shape| Shape {
            points: shape.points.iter().map(|&(x, y)| (x * factor, y * factor)).collect(),
            width: shape.width * factor,
            ..shape.clone()
        })
        .collect()
}

fn edits_dir() -> Option<std::path::PathBuf> {
    crate::paths::file("pizarra-ediciones")
}

fn edit_dir(capture: &std::path::Path) -> Option<std::path::PathBuf> {
    Some(edits_dir()?.join(capture.file_name()?))
}

/// Guarda la foto sin marcas y las figuras de la captura `capture`. De paso
/// borra las ediciones de capturas que ya no están.
pub fn save_edit(capture: &std::path::Path, photo: &Frame, shapes: &[Shape], scale: f32) -> Result<(), String> {
    if shapes.is_empty() {
        return Ok(());
    }
    let dir = edit_dir(capture).ok_or("sin carpeta de datos")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let png = photo.to_png().map_err(|e| e.to_string())?;
    std::fs::write(dir.join("foto.png"), png).map_err(|e| e.to_string())?;
    let json = serde_json::to_string(&scale_shapes(shapes, scale)).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("figuras.json"), json).map_err(|e| e.to_string())?;
    if let (Some(edits), Some(captures)) = (edits_dir(), capture.parent()) {
        for entry in std::fs::read_dir(edits).into_iter().flatten().flatten() {
            if !captures.join(entry.file_name()).exists() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}

/// La foto sin marcas y las figuras (en píxeles de la foto) de `capture`, si
/// se dibujó en la pizarra.
pub fn load_edit(capture: &std::path::Path) -> Option<(Frame, Vec<Shape>)> {
    let dir = edit_dir(capture)?;
    let shapes: Vec<Shape> = serde_json::from_str(&std::fs::read_to_string(dir.join("figuras.json")).ok()?).ok()?;
    let image = image::open(dir.join("foto.png")).ok()?;
    let mut bgra = image.to_rgba8().into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let bounds = atic_capture::Rect { x: 0, y: 0, width: image.width(), height: image.height() };
    Some((Frame::new(bounds, bgra), shapes))
}

/// Las figuras para la próxima pizarra que se abra (en píxeles de la foto):
/// `open_board` las toma y las lleva a su zoom.
static PENDING: std::sync::Mutex<Option<Vec<Shape>>> = std::sync::Mutex::new(None);

impl BoardView {
    /// Carga figuras guardadas (en píxeles de la foto) a esta pizarra.
    fn restore(&mut self, shapes: Vec<Shape>, cx: &mut Context<Self>) {
        self.shapes = scale_shapes(&shapes, 1.0 / self.frozen.scale);
        self.rebuild_layer();
        self.notify_user(t("pill.board.restored"), cx);
    }
}

// --- En la pill ------------------------------------------------------------

impl crate::Pill {
    pub(crate) fn start_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Esperando una foto, el atajo la cancela en vez de quedar ignorado.
        if self.capture_pending {
            self.abandon_pending(false, cx);
            return;
        }
        // Abierta, el mismo atajo la cierra (como su ✕): si se perdió el foco
        // y Esc no le llega, esta es la salida (la ventana toma todos los clics).
        if let Some(view) = self.board.clone() {
            view.update(cx, |_, cx| cx.emit(BoardEvent::Closed));
            return;
        }
        if self.capture.is_some() {
            return;
        }
        let gen = self.begin_pending();
        // La foto sale con la pill recogida; el botón Pill de la barra la
        // quita.
        let settle = self.collapse_for_photo(cx);
        let previous = crate::paste::foreground_target();
        let scale = self.scale_factor;
        let Some(area) = self.pill_area() else {
            self.abandon_pending(false, cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            if settle {
                cx.background_executor().timer(capture::PHOTO_SETTLE).await;
            }
            let Some(frozen) = capture::freeze_in_time(cx.background_executor().clone(), scale, area).await else {
                let _ = this.update(cx, |pill, cx| {
                    if pill.pending_is(gen) {
                        pill.abandon_pending(true, cx);
                    }
                });
                return;
            };
            let _ = this.update_in(cx, |pill, window, cx| {
                if !pill.pending_is(gen) {
                    return;
                }
                pill.capture_pending = false;
                let mut frozen = match frozen {
                    Ok(frozen) => frozen,
                    Err(error) => {
                        tracing::warn!(%error, "pizarra: no se pudo congelar");
                        return;
                    }
                };
                frozen.offset = (pill.monitor.x, pill.monitor.y);
                println!("pizarra: congelada en {} ms", frozen.took.as_millis());
                pill.open_board(frozen, (0.0, 0.0), previous, window, cx);
            });
        })
        .detach();
    }

    /// La foto que pide la pizarra: la pantalla sin la ventana de la pill
    /// (ni la pizarra encima). macOS tarda en sacarla de las capturas.
    fn board_snap(&mut self, view: Entity<BoardView>, snap: Snap, window: &mut Window, cx: &mut Context<Self>) {
        let area = view.read(cx).frozen.area;
        // La foto sale sin la ventana de la pill; grabando con ella en el
        // video, la ventana no se excluye para no sacarla del stream.
        self.set_capture_excluded(true);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(capture::EXCLUDE_SETTLE).await;
            // Con plazo: sin la foto la pizarra quedaba esperando sin responder.
            // Si no llega, avisa y sigue abierta con lo dibujado.
            let photo = cx.background_spawn(async move {
                // `PILL_SLOW_REFREEZE=<ms>` (solo desarrollo): una foto lenta,
                // para probar el plazo.
                #[cfg(debug_assertions)]
                if let Some(ms) = std::env::var("PILL_SLOW_REFREEZE").ok().and_then(|v| v.parse::<u64>().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                atic_capture::engine::capture_rect(area, capture::include_cursor()).map_err(|error| error.to_string())
            });
            let deadline = cx.background_executor().timer(capture::FREEZE_DEADLINE);
            let frame = match futures::future::select(photo, deadline).await {
                futures::future::Either::Left((frame, _)) => frame,
                futures::future::Either::Right(_) => Err(crate::i18n::t("pill.capture.slowTitle").to_string()),
            };
            let _ = this.update(cx, |pill, cx| {
                pill.set_capture_excluded(false);
                view.update(cx, |board, cx| board.snapped(snap, frame, cx));
            });
        })
        .detach();
    }

    /// Abre la pizarra sobre una imagen ya tomada, puesta en `origin`
    /// (lógico, dentro del monitor): «Dibujar» del estante.
    pub(crate) fn open_board(
        &mut self,
        frozen: Frozen,
        origin: (f32, f32),
        previous: Option<crate::paste::Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self
            .cursor
            .map(|(x, y)| (x - frozen.offset.0 - origin.0, y - frozen.offset.1 - origin.1))
            .unwrap_or_default();
        let prefs = Prefs::load();
        let pending = PENDING.lock().ok().and_then(|mut slot| slot.take());
        // El notch (físico o el de `PILL_FAKE_NOTCH`) tapa el borde de arriba de la pantalla.
        let top_inset = self
            .overlay
            .as_ref()
            .and_then(|overlay| overlay.screen())
            .and_then(|screen| screen.notch)
            .map_or(0.0, |notch| (notch.bottom - notch.top) as f32);
        // En Windows el `RECT` viene en píxeles físicos; en macOS, en puntos.
        #[cfg(windows)]
        let top_inset = top_inset / window.scale_factor();
        let view = cx.new(|cx| {
            let mut view = BoardView::new(frozen, origin, cursor, previous, prefs, cx);
            view.top_inset = top_inset;
            if let Some(shapes) = pending {
                view.restore(shapes, cx);
            }
            view
        });
        self.board_events = Some(cx.subscribe_in(&view, window, |pill, view, event: &BoardEvent, window, cx| {
            match event {
                BoardEvent::Snap(snap) => pill.board_snap(view.clone(), *snap, window, cx),
                _ => pill.end_board(event, window, cx),
            }
        }));
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_passthrough(false);
            overlay.set_focusable(true);
        }
        window.focus(&view.focus_handle(cx), cx);
        self.board = Some(view);
        cx.notify();
    }

    /// Una imagen guardada (la última captura, desde el vistazo de la Pizarra).
    pub(crate) fn draw_file(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.is_some() || self.capture.is_some() {
            return;
        }
        if self.reopen_edit(path, window, cx) {
            return;
        }
        self.draw_image(image::open(path).map_err(|error| error.to_string()), window, cx);
    }

    /// «Editar» del estante: la pizarra sobre `capture` con el panel de
    /// estilo (`photo_editor/`), para anotarla y darle estilo en la misma
    /// pantalla. Si salió de la pizarra, vuelve limpia y con sus figuras
    /// editables. `png` son sus bytes (el estante los tiene). `false` si no se
    /// abrió (ya había una pizarra o una mira, o no se pudo leer).
    pub(crate) fn edit_capture(&mut self, capture: &std::path::Path, png: &[u8], window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.board.is_some() || self.capture.is_some() {
            return false;
        }
        if !self.reopen_edit(capture, window, cx) {
            match Frame::from_png(0, 0, png) {
                Ok(frame) => {
                    let previous = crate::paste::foreground_target();
                    self.close_panel(false, cx);
                    self.open_board_centered(frame, previous, window, cx);
                }
                Err(error) => {
                    tracing::warn!(%error, "pizarra: no se pudo abrir la captura para editarla");
                    return false;
                }
            }
        }
        let Some(board) = self.board.clone() else {
            return false;
        };
        let monitor = self.board_monitor();
        let scale = self.scale_factor;
        let capture = capture.to_path_buf();
        board.update(cx, |board, cx| board.start_polish(capture, (monitor.w, monitor.h), scale, cx));
        true
    }

    /// El monitor de la pill en la ventana de ahora (lógico): tras la mira
    /// puede seguir estirada a todas las pantallas.
    fn board_monitor(&self) -> crate::geometry::Rect {
        match (self.overlay.as_ref(), self.screen.as_ref()) {
            (Some(overlay), Some((screen, _, _))) => overlay.to_logical(&screen.monitor, self.scale_factor).unwrap_or(self.monitor),
            _ => self.monitor,
        }
    }

    /// Si `capture` salió de la pizarra, la abre limpia y con sus figuras
    /// editables. `false` si no tiene edición guardada.
    pub(crate) fn reopen_edit(&mut self, capture: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((photo, shapes)) = load_edit(capture) else {
            return false;
        };
        if let Ok(mut slot) = PENDING.lock() {
            *slot = Some(shapes);
        }
        let previous = crate::paste::foreground_target();
        self.close_panel(false, cx);
        self.open_board_centered(photo, previous, window, cx);
        // Si no llegó a abrirse, que no queden para la próxima.
        if let Ok(mut slot) = PENDING.lock() {
            slot.take();
        }
        true
    }

    fn draw_image(
        &mut self,
        decoded: Result<image::DynamicImage, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let image = match decoded {
            Ok(image) => image,
            Err(error) => {
                tracing::warn!(%error, "pizarra: no se pudo abrir la imagen");
                return;
            }
        };
        let mut bgra = image.to_rgba8().into_raw();
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let bounds = atic_capture::Rect {
            x: 0,
            y: 0,
            width: image.width(),
            height: image.height(),
        };
        let frame = atic_capture::Frame::new(bounds, bgra);
        let previous = crate::paste::foreground_target();
        self.close_panel(false, cx);
        self.open_board_centered(frame, previous, window, cx);
    }

    /// Dibujar sobre una imagen suelta (una captura, una del estante o del
    /// portapapeles): centrada en el monitor de la pill sobre fondo oscuro, y
    /// agrandada o achicada para que se dibuje cómodo. El zoom es solo de la
    /// vista: lo dibujado se compone a la resolución de la imagen.
    pub(crate) fn open_board_centered(
        &mut self,
        frame: atic_capture::Frame,
        previous: Option<crate::paste::Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        /// Lo que puede ocupar del monitor, y cuánto se agranda una chica.
        const FILL: f32 = 0.8;
        const MAX_ZOOM: f32 = 3.0;
        let scale = self.scale_factor;
        let monitor = self.board_monitor();
        let (w, h) = (frame.width() as f32 / scale, frame.height() as f32 / scale);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let zoom = (monitor.w * FILL / w).min(monitor.h * FILL / h).min(MAX_ZOOM);
        // La pizarra muestra la imagen a `frame / view_scale` px lógicos.
        let view_scale = scale / zoom;
        let (shown_w, shown_h) = (w * zoom, h * zoom);
        // Nunca (0, 0): ese origen es el de la pantalla entera, sin fondo oscuro.
        let origin = (
            ((monitor.w - shown_w) / 2.0).max(1.0),
            ((monitor.h - shown_h) / 2.0).max(1.0),
        );
        let Some(frozen) = frozen_for(frame, view_scale, (monitor.x, monitor.y)) else {
            return;
        };
        self.open_board(frozen, origin, previous, window, cx);
        cx.notify();
    }

    fn end_board(&mut self, event: &BoardEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.board.take() else {
            return;
        };
        crate::coach::close(GUIDE.id);
        crate::coach::close(PHOTO_GUIDE.id);
        self.board_events = None;
        // Si venía de la mira con todas las pantallas, la ventana vuelve.
        self.end_span();
        let previous = view.read(cx).previous;
        // La próxima pizarra empieza con la herramienta y el color de esta.
        view.read(cx).prefs().save();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_focusable(false);
        }
        if let Some(target) = previous {
            crate::paste::force_foreground(target);
        }
        if let BoardEvent::Done {
            frame,
            shapes,
            scale,
            send,
            crop,
        } = event
        {
            let send = *send;
            let crop = *crop;
            let export = view.read(cx).export;
            export.save();
            // El resultado vuela al estante desde donde estaba la imagen.
            let board = view.read(cx);
            let from = crate::geometry::Rect::new(
                board.frozen.offset.0 + board.origin.0,
                board.frozen.offset.1 + board.origin.1,
                frame.width() as f32 / scale,
                frame.height() as f32 / scale,
            );
            let (frame, shapes, scale) = (frame.clone(), shapes.clone(), *scale);
            cx.spawn_in(window, async move |this, cx| {
                let started = Instant::now();
                let saved: Result<Saved, String> = cx
                    .background_spawn(async move {
                        let exported = export_frame(&frame, &shapes, scale, export, crop)?;
                        let saved = save_export(&exported, export)?;
                        // Para seguir editando después.
                        if let Err(error) = save_edit(&saved.path, &frame, &shapes, scale) {
                            tracing::warn!(%error, "pizarra: no se guardó la edición");
                        }
                        Ok(saved)
                    })
                    .await;
                let sent = saved.as_ref().ok().map(|s| s.png.clone());
                let _ = this.update_in(cx, |pill, window, cx| {
                    pill.capture_saved(saved, started, from, cx);
                    let Some(png) = sent else {
                        return;
                    };
                    match send {
                        // A Flip solo con Flip cerrado: abierto, lo suyo en memoria
                        // pisaría la página nueva al guardar.
                        Some(SendTo::Flip) if pill.flip.is_none() => match crate::flip_board::append_image_page(&png) {
                            Some(page) => {
                                crate::flip_board::OPEN_PAGE.store(page, std::sync::atomic::Ordering::Relaxed);
                                pill.start_flip(window, cx);
                            }
                            None => tracing::warn!("pizarra: no se pudo poner en Flip"),
                        },
                        Some(SendTo::Flip) => eprintln!("pizarra: Flip está abierto; la captura quedó copiada"),
                        None => {}
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editando_una_captura_la_foto_no_pisa_el_panel_ni_la_barra() {
        for monitor in [(1280.0, 800.0), (1512.0, 982.0), (2560.0, 1440.0)] {
            for wanted in [photo_editor::PANEL_W, photo_editor::TEXT_PANEL_W] {
                let bar_h = BAR_H;
                let panel_w = polish_panel_w(monitor, wanted);
                assert!(panel_w <= monitor.0 * 0.5 && panel_w >= photo_editor::PANEL_W);
                let (px_, py, pw, ph) = polish_panel_rect(monitor, panel_w);
                let stage = polish_stage(monitor, bar_h, panel_w);
                let (sx, sy, sw, sh) = stage;
                assert!(sx + sw + POLISH_INSET <= px_, "{monitor:?}: el espacio de la foto llega al panel");
                assert!(sy >= POLISH_INSET + bar_h, "{monitor:?}: la foto queda bajo la barra");
                assert!(sy + sh <= monitor.1 && px_ + pw <= monitor.0 && py + ph <= monitor.1);
                // Una pantalla entera de Retina: cabe con aire a los lados.
                let (scale, corner) = polish_fit((monitor.0 * 2.0, monitor.1 * 2.0), stage, 2.0);
                let (w, h) = (monitor.0 * 2.0 / scale, monitor.1 * 2.0 / scale);
                assert!(corner.0 >= sx + POLISH_AIR_MIN - 0.5 && corner.0 + w <= sx + sw - POLISH_AIR_MIN + 0.5, "{monitor:?}: sin aire a los lados");
                assert!(corner.1 >= sy - 0.5 && corner.1 + h <= sy + sh + 0.5, "{monitor:?}: se sale arriba o abajo");
            }
        }
    }

    #[test]
    fn una_captura_chica_no_se_agranda_mas_que_1_a_1_y_queda_centrada() {
        let stage = (12.0, 100.0, 1000.0, 700.0);
        // 300 × 200 px de una pantalla Retina: 150 × 100 puntos, como se veía.
        let (scale, corner) = polish_fit((300.0, 200.0), stage, 2.0);
        assert_eq!(scale, 2.0);
        assert_eq!(corner, (12.0 + (1000.0 - 150.0) / 2.0, 100.0 + (700.0 - 100.0) / 2.0));
        // Una grande se achica: deja el aire (8 % del lado corto, entre 40 y 96).
        let (scale, _) = polish_fit((4000.0, 1000.0), stage, 2.0);
        let air = 700.0 * POLISH_AIR;
        assert!((4000.0 / scale - (1000.0 - 2.0 * air)).abs() < 0.01);
    }

    #[test]
    fn suavizar_conserva_los_extremos() {
        let points = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)];
        let smoothed = smooth(&points);
        assert_eq!(smoothed.first(), Some(&(0.0, 0.0)));
        assert_eq!(smoothed.last(), Some(&(10.0, 10.0)));
        assert!(smoothed.len() > points.len());
        // La esquina queda redondeada: ningún punto cae justo en ella.
        assert!(!smoothed.contains(&(10.0, 0.0)));
    }

    #[test]
    fn shift_endereza() {
        let (x, y) = constrain(Tool::Arrow, (0.0, 0.0), (10.0, 9.0));
        assert!((x - y).abs() < 0.01, "45°: {x}, {y}");
        assert_eq!(constrain(Tool::Rect, (0.0, 0.0), (10.0, -4.0)), (10.0, -10.0));
    }

    #[test]
    fn la_pizarra_no_abre_moviendo_ni_recortando() {
        assert!(draws(Tool::Pen) && draws(Tool::Arrow) && draws(Tool::Text));
        assert!(!draws(Tool::Select) && !draws(Tool::Crop) && !draws(Tool::Eraser));
    }

    #[test]
    fn el_borrador_toca_el_trazo() {
        let line = Shape {
            tool: Tool::Pen,
            color: 0,
            width: 4.0,
            points: vec![(0.0, 0.0), (100.0, 0.0)],
            text: String::new(),
            fill: Fill::Outline,
            style: Style::default(),
        };
        assert!(line.hit((50.0, 3.0), 2.0));
        assert!(!line.hit((50.0, 20.0), 2.0));
    }

    #[test]
    fn exporta_los_trazos_sobre_la_foto() {
        let frame = Frame::new(atic_capture::Rect::new(0, 0, 20, 20), vec![255; 20 * 20 * 4]);
        let shapes = vec![Shape {
            tool: Tool::Rect,
            color: 0xFF0000,
            width: 2.0,
            points: vec![(2.0, 2.0), (8.0, 8.0)],
            text: String::new(),
            fill: Fill::Outline,
            style: Style::default(),
        }];
        // Al 200 %: el borde del rectángulo cae en (4, 4) físico.
        let out = compose(&frame, &shapes, 2.0).unwrap();
        let px = out.pixel_rgba(4, 10).unwrap();
        assert!(px[0] > 200 && px[1] < 80 && px[2] < 80, "rojo: {px:?}");
        // Lo que no se tocó sigue blanco.
        assert_eq!(out.pixel_rgba(10, 10).unwrap(), [255, 255, 255, 255]);
    }

    /// Cada letra mide 10: así el ajuste no depende de la fuente instalada.
    fn tens(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn el_texto_salta_de_linea_en_los_espacios() {
        assert_eq!(wrap_lines("hola mundo", 100.0, tens), vec!["hola mundo"]);
        assert_eq!(wrap_lines("hola mundo", 60.0, tens), vec!["hola", "mundo"]);
        // Los saltos escritos se respetan, también los vacíos.
        assert_eq!(wrap_lines("a\n\nb", 100.0, tens), vec!["a", "", "b"]);
    }

    #[test]
    fn una_palabra_larga_se_corta() {
        assert_eq!(wrap_lines("abcdefgh", 30.0, tens), vec!["abc", "def", "gh"]);
        // También si viene después de otra.
        assert_eq!(wrap_lines("ab abcdefgh", 30.0, tens), vec!["ab", "abc", "def", "gh"]);
    }

    #[test]
    fn la_pizarra_recuerda_herramienta_color_y_grosor() {
        // «Copiar texto» con recuadro (Grab) ya no está en la barra: abre con el lápiz.
        for (tool, _) in TOOL_NAMES.iter().filter(|(tool, _)| !matches!(tool, Tool::Eraser | Tool::Picker | Tool::SelectText | Tool::Grab)) {
            let prefs = Prefs { tool: *tool, color: 0x3E8BFF, width: 2, fill: Fill::Soft, style: Style::default() };
            assert_eq!(Prefs::parse(&prefs.text()), Some(prefs));
        }
        // El estilo también se recuerda.
        let styled = Prefs {
            tool: Tool::Text,
            color: 0xE5484D,
            width: 0,
            fill: Fill::Solid,
            style: Style { dashed: true, shadow: true, font: Font::Hand },
        };
        assert_eq!(Prefs::parse(&styled.text()), Some(styled));
        // El borrador no se recuerda: se vuelve al lápiz.
        let eraser = Prefs { tool: Tool::Eraser, color: 0x3E8BFF, width: 2, fill: Fill::Solid, style: Style::default() };
        assert_eq!(Prefs::parse(&eraser.text()).map(|p| p.tool), Some(Tool::Pen));
        // Lo que guardaba la versión anterior, sin relleno, sigue sirviendo.
        assert_eq!(Prefs::parse("text e5484d 1").map(|p| p.fill), Some(Fill::Outline));
        assert_eq!(Prefs::parse("basura"), None);
    }

    fn shape(tool: Tool, points: Vec<(f32, f32)>, fill: Fill) -> Shape {
        Shape { tool, color: 0xE5484D, width: 4.0, points, text: String::new(), fill, style: Style::default() }
    }

    #[test]
    fn la_flecha_curva_pasa_por_donde_se_arrastro() {
        let drag = vec![(0.0, 0.0), (50.0, -40.0), (100.0, 0.0)];
        let curve = shape(Tool::Curve, drag, Fill::Outline);
        let Prim::Stroke { points, .. } = &curve.prims()[0] else {
            panic!("el asta es un trazo");
        };
        // A mitad de camino pasa por el punto más alejado del arrastre.
        assert!(points.iter().any(|p| distance(*p, (50.0, -40.0)) < 2.0));
        // Arrastre recto: se dobla igual, para que se vea curva.
        let straight = shape(Tool::Curve, vec![(0.0, 0.0), (50.0, 0.0), (100.0, 0.0)], Fill::Outline);
        assert!(segment_distance(curve_through(&straight.points), (0.0, 0.0), (100.0, 0.0)) > 10.0);
    }

    #[test]
    fn rellenos_de_las_figuras() {
        let corners = vec![(0.0, 0.0), (40.0, 30.0)];
        assert!(matches!(shape(Tool::Rect, corners.clone(), Fill::Outline).prims()[..], [Prim::Stroke { .. }]));
        assert!(matches!(shape(Tool::Rect, corners.clone(), Fill::Solid).prims()[..], [Prim::Fill(_, a)] if a == 1.0));
        assert!(matches!(
            shape(Tool::Ellipse, corners.clone(), Fill::Soft).prims()[..],
            [Prim::Fill(_, a), Prim::Stroke { .. }] if a == SOFT_ALPHA
        ));
        // Relleno, el borrador lo toca por dentro; solo borde, no.
        assert!(shape(Tool::Rect, corners.clone(), Fill::Solid).hit((20.0, 15.0), 2.0));
        assert!(!shape(Tool::Rect, corners, Fill::Outline).hit((20.0, 15.0), 2.0));
    }

    /// Una foto de 40×40: mitad izquierda negra, mitad derecha blanca.
    fn half_photo() -> Frame {
        let mut bgra = Vec::with_capacity(40 * 40 * 4);
        for _ in 0..40 {
            for x in 0..40 {
                let v = if x < 20 { 0 } else { 255 };
                bgra.extend_from_slice(&[v, v, v, 255]);
            }
        }
        Frame::new(atic_capture::Rect::new(0, 0, 40, 40), bgra)
    }

    #[test]
    fn las_figuras_se_guardan_y_vuelven_con_otro_zoom() {
        let shapes = vec![
            shape(Tool::Curve, vec![(10.0, 10.0), (30.0, 5.0), (50.0, 10.0)], Fill::Outline),
            Shape { tool: Tool::Text, color: 0x3E8BFF, width: 26.0, points: vec![(5.0, 40.0), (200.0, 40.0)], text: "Hola".into(), fill: Fill::Solid, style: Style::default() },
            Shape { tool: Tool::Step, color: 0xFFD60A, width: 14.0, points: vec![(80.0, 80.0)], text: "3".into(), fill: Fill::Solid, style: Style::default() },
        ];
        // Se dibujó al 150 %: se guarda en píxeles de la foto.
        let json = serde_json::to_string(&scale_shapes(&shapes, 1.5)).unwrap();
        let saved: Vec<Shape> = serde_json::from_str(&json).unwrap();
        assert_eq!(saved[1].points[0], (7.5, 60.0));
        assert_eq!(saved[1].width, 39.0);
        // Se reabre al 150 % y queda igual que antes.
        assert_eq!(scale_shapes(&saved, 1.0 / 1.5), shapes);
    }

    #[test]
    fn la_lupa_agranda_lo_de_abajo() {
        // Foto: una franja negra vertical de 2 px en x = 20..22, el resto blanco.
        let mut bgra = Vec::with_capacity(40 * 40 * 4);
        for _ in 0..40 {
            for x in 0..40 {
                let v = if (20..22).contains(&x) { 0 } else { 255 };
                bgra.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let photo = Frame::new(atic_capture::Rect::new(0, 0, 40, 40), bgra);
        let lens = shape(Tool::Magnify, vec![(21.0, 20.0), (35.0, 20.0)], Fill::Outline);
        let out = compose(&photo, &[lens.clone()], 1.0).unwrap();
        // Al doble, la franja (20 y 21) se ensancha: del 19 al 21 queda negro, y
        // el 24, que sin lupa no tocaría, sigue blanco.
        let black = (17..=25).filter(|&x| out.pixel_rgba(x, 20).unwrap()[0] < 60).count();
        assert!(black >= 3, "franja agrandada: {black} px");
        assert!(out.pixel_rgba(19, 20).unwrap()[0] < 60);
        assert!(out.pixel_rgba(24, 20).unwrap()[0] > 200);
        // Fuera de la lupa sigue blanco.
        assert_eq!(out.pixel_rgba(19, 39).unwrap(), [255, 255, 255, 255]);
        assert!(lens.hit((25.0, 20.0), 0.0));
    }

    #[test]
    fn medir_da_el_largo_en_pixeles_de_la_foto() {
        assert_eq!(ruler_label((0.0, 0.0), (30.0, 40.0), 1.0), "50 px");
        // Al 150 %, lo que se ve como 50 son 75 de la foto.
        assert_eq!(ruler_label((0.0, 0.0), (30.0, 40.0), 1.5), "75 px");
    }

    #[test]
    fn el_globo_tiene_colita_hacia_lo_que_senala() {
        let bubble = Shape {
            tool: Tool::Text,
            color: 0x3E8BFF,
            width: 20.0,
            points: vec![(100.0, 100.0), (300.0, 100.0), (20.0, 20.0)],
            text: "Aquí".into(),
            fill: Fill::Solid,
            style: Style::default(),
        };
        let tail = bubble_tail(&bubble).expect("colita");
        assert_eq!(tail[1], (20.0, 20.0));
        // Sin tercer punto no hay colita.
        let plain = Shape { points: vec![(100.0, 100.0), (300.0, 100.0)], ..bubble };
        assert!(bubble_tail(&plain).is_none());
    }

    #[test]
    fn punteado_deja_huecos_y_la_sombra_se_ve() {
        let photo = Frame::new(atic_capture::Rect::new(0, 0, 100, 20), vec![255; 100 * 20 * 4]);
        let mut line = shape(Tool::Line, vec![(5.0, 10.0), (95.0, 10.0)], Fill::Outline);
        line.style.dashed = true;
        let out = compose(&photo, &[line.clone()], 1.0).unwrap();
        let white = (5..95).filter(|&x| out.pixel_rgba(x, 10).unwrap()[1] > 200).count();
        assert!(white > 10, "huecos del punteado: {white}");
        // Con sombra: debajo de la línea (corrida 3 px) queda gris.
        line.style = Style { shadow: true, ..Style::default() };
        let out = compose(&photo, &[line], 1.0).unwrap();
        let under = out.pixel_rgba(50, 14).unwrap();
        assert!(under[1] < 230, "sombra: {under:?}");
    }

    #[test]
    fn las_letras_tienen_su_fuente_o_la_normal() {
        if font().is_none() {
            return;
        }
        for kind in Font::ALL {
            assert!(font_of(kind).is_some(), "{kind:?}");
        }
        // Mono: todas las letras miden lo mismo.
        assert!((text_width_in("iii", 20.0, Font::Mono) - text_width_in("mmm", 20.0, Font::Mono)).abs() < 0.5);
    }

    #[test]
    fn el_emoji_sale_a_color() {
        if emoji_fonts().is_none() {
            return;
        }
        let stamp = emoji_pixmap("🔥", 64).expect("emoji pintado");
        // Tiene píxeles visibles y de color (no solo gris).
        let colored = stamp
            .pixels()
            .iter()
            .filter(|p| p.alpha() > 200 && (p.red() as i32 - p.blue() as i32).abs() > 60)
            .count();
        assert!(colored > 100, "píxeles de color: {colored}");
    }

    #[test]
    fn exportar_cambia_tamano_fondo_y_marca() {
        let photo = Frame::new(atic_capture::Rect::new(0, 0, 200, 100), vec![200; 200 * 100 * 4]);
        let line = vec![shape(Tool::Line, vec![(10.0, 50.0), (190.0, 50.0)], Fill::Outline)];
        // Al 50 %: la mitad de cada lado.
        let half = export_frame(&photo, &line, 1.0, Export { size: 0, ..Export::default() }, None).unwrap();
        assert_eq!((half.width(), half.height()), (100, 50));
        // Solo lo dibujado: la foto queda transparente y la línea no.
        let clear = export_frame(&photo, &line, 1.0, Export { transparent: true, ..Export::default() }, None).unwrap();
        assert_eq!(clear.pixel_rgba(100, 10).unwrap()[3], 0);
        assert_eq!(clear.pixel_rgba(100, 50).unwrap()[3], 255);
        // La marca de agua deja algo abajo a la derecha.
        if font().is_some() {
            let plain = export_frame(&photo, &[], 1.0, Export::default(), None).unwrap();
            let marked = export_frame(&photo, &[], 1.0, Export { mark: true, ..Export::default() }, None).unwrap();
            let changed = (100..200)
                .flat_map(|x| (70..100).map(move |y| (x, y)))
                .filter(|&(x, y)| plain.pixel_rgba(x, y) != marked.pixel_rgba(x, y))
                .count();
            assert!(changed > 20, "marca: {changed} píxeles");
        }
    }

    #[test]
    fn mover_corre_la_figura_y_su_recuadro() {
        let rect = shape(Tool::Rect, vec![(10.0, 10.0), (50.0, 40.0)], Fill::Outline);
        let (x0, y0, x1, y1) = rect.bounds();
        // El recuadro abarca el rectángulo y la mitad del trazo.
        assert!(x0 <= 8.0 && y0 <= 8.0 && x1 >= 52.0 && y1 >= 42.0);
        let moved = rect.moved(5.0, -3.0);
        assert_eq!(moved.points, vec![(15.0, 7.0), (55.0, 37.0)]);
        let (mx0, my0, ..) = moved.bounds();
        assert!((mx0 - (x0 + 5.0)).abs() < 0.01 && (my0 - (y0 - 3.0)).abs() < 0.01);
        // Un emoji: su cuadro, centrado.
        let mut stamp = shape(Tool::Emoji, vec![(100.0, 100.0)], Fill::Outline);
        stamp.width = 40.0;
        assert_eq!(stamp.bounds(), (80.0, 80.0, 120.0, 120.0));
    }

    #[test]
    fn el_zoom_deja_quieto_lo_del_cursor() {
        let (origin, focus) = ((100.0, 50.0), (40.0, 30.0));
        // El punto se ve en origen + punto, antes y después del zoom al doble.
        let before = (origin.0 + focus.0, origin.1 + focus.1);
        let next = zoom_origin(origin, focus, 2.0);
        let after = (next.0 + focus.0 * 2.0, next.1 + focus.1 * 2.0);
        assert_eq!(before, after);
        // Nunca cae en (0, 0), que es la pantalla entera.
        assert_ne!(zoom_origin((10.0, 10.0), (10.0, 10.0), 2.0), (0.0, 0.0));
    }

    #[test]
    fn el_recorte_deja_solo_esa_parte() {
        let photo = half_photo();
        // Del negro de la izquierda al blanco de la derecha: 10..30 × 5..15.
        let cut = export_frame(&photo, &[], 1.0, Export::default(), Some((10.0, 5.0, 30.0, 15.0))).unwrap();
        assert_eq!((cut.width(), cut.height()), (20, 10));
        assert_eq!(cut.pixel_rgba(2, 2).unwrap(), [0, 0, 0, 255]);
        assert_eq!(cut.pixel_rgba(18, 2).unwrap(), [255, 255, 255, 255]);
        // Al 150 %: el recorte se mide en la pizarra y se corta en la foto.
        let cut = export_frame(&photo, &[], 1.5, Export::default(), Some((0.0, 0.0, 10.0, 10.0))).unwrap();
        assert_eq!((cut.width(), cut.height()), (15, 15));
    }

    #[test]
    fn el_marco_agranda_y_redondea() {
        let photo = Frame::new(atic_capture::Rect::new(0, 0, 400, 200), vec![255; 400 * 200 * 4]);
        let framed = export_frame(&photo, &[], 1.0, Export { backdrop: 2, ..Export::default() }, None).unwrap();
        // 6 % del lado mayor a cada lado: 24 px.
        assert_eq!((framed.width(), framed.height()), (448, 248));
        // La esquina es degradado (Océano, azul), no la foto blanca.
        let corner = framed.pixel_rgba(1, 1).unwrap();
        assert!(corner[2] > corner[0] + 60, "degradado: {corner:?}");
        // El centro sigue siendo la foto.
        assert_eq!(framed.pixel_rgba(224, 124).unwrap(), [255, 255, 255, 255]);
        // La esquina de la foto queda redondeada: ahí se ve el marco.
        let rounded = framed.pixel_rgba(24, 24).unwrap();
        assert!(rounded != [255, 255, 255, 255], "esquina redondeada: {rounded:?}");
    }

    #[test]
    fn exportar_recuerda_sus_opciones() {
        for export in [
            Export::default(),
            Export { size: 0, jpeg: true, transparent: true, mark: true, backdrop: 0 },
            Export { size: 2, jpeg: false, transparent: false, mark: true, backdrop: 3 },
        ] {
            assert_eq!(Export::parse(&export.text()), export);
        }
        assert_eq!(Export::parse(""), Export::default());
    }

    #[test]
    fn pixelar_promedia_por_bloques() {
        let photo = half_photo();
        // Un bloque de 12 que cruza el borde negro/blanco queda gris.
        let pixelate = shape(Tool::Pixelate, vec![(14.0, 0.0), (26.0, 12.0)], Fill::Outline);
        let out = compose(&photo, &[pixelate], 1.0).unwrap();
        let px = out.pixel_rgba(20, 5).unwrap();
        assert!(px[0] > 100 && px[0] < 160, "gris: {px:?}");
        // Fuera del recuadro la foto no se toca.
        assert_eq!(out.pixel_rgba(5, 30).unwrap(), [0, 0, 0, 255]);
        assert_eq!(out.pixel_rgba(35, 30).unwrap(), [255, 255, 255, 255]);
    }

    #[test]
    fn el_foco_oscurece_lo_de_afuera() {
        let photo = half_photo();
        let focus = shape(Tool::Focus, vec![(22.0, 2.0), (38.0, 38.0)], Fill::Outline);
        let out = compose(&photo, &[focus.clone()], 1.0).unwrap();
        // Dentro del foco, blanco como estaba; fuera, blanco oscurecido.
        assert_eq!(out.pixel_rgba(30, 20).unwrap(), [255, 255, 255, 255]);
        let dim = out.pixel_rgba(30, 0).unwrap();
        assert!(dim[0] < 140, "oscurecido: {dim:?}");
        // El borrador lo toma por dentro.
        assert!(focus.hit((30.0, 20.0), 0.0));
    }

    #[test]
    fn el_relleno_da_la_vuelta() {
        assert_eq!(Fill::Outline.next(), Fill::Solid);
        assert_eq!(Fill::Solid.next(), Fill::Soft);
        assert_eq!(Fill::Soft.next(), Fill::Outline);
    }

    #[test]
    fn sobre_colores_claros_la_letra_va_negra() {
        assert_eq!(contrast(0xFFD60A), 0x111111);
        assert_eq!(contrast(0xFFFFFF), 0x111111);
        assert_eq!(contrast(0xE5484D), 0xFFFFFF);
        assert_eq!(contrast(0x111111), 0xFFFFFF);
    }

    #[test]
    fn el_paso_lleva_su_numero_en_contraste() {
        if font().is_none() {
            return;
        }
        let frame = Frame::new(atic_capture::Rect::new(0, 0, 60, 60), vec![0; 60 * 60 * 4]);
        let step = Shape {
            tool: Tool::Step,
            color: 0xE5484D,
            width: 20.0,
            points: vec![(30.0, 30.0)],
            text: "8".into(),
            fill: Fill::Solid,
            style: Style::default(),
        };
        let out = compose(&frame, &[step], 1.0).unwrap();
        // El círculo rojo, y adentro el 8 en blanco.
        let red = out.pixel_rgba(30, 14).unwrap();
        assert!(red[0] > 200 && red[1] < 100, "círculo: {red:?}");
        let white = (20..40)
            .flat_map(|y| (24..36).map(move |x| (x, y)))
            .filter(|&(x, y)| out.pixel_rgba(x, y).unwrap()[1] > 200)
            .count();
        assert!(white > 15, "el número se ve: {white} píxeles blancos");
    }

    #[test]
    fn el_texto_lleno_lleva_etiqueta() {
        if font().is_none() {
            return;
        }
        let frame = Frame::new(atic_capture::Rect::new(0, 0, 120, 60), vec![255; 120 * 60 * 4]);
        let label = Shape {
            tool: Tool::Text,
            color: 0x3E8BFF,
            width: 24.0,
            points: vec![(16.0, 14.0), (110.0, 14.0)],
            text: "Hola".into(),
            fill: Fill::Solid,
            style: Style::default(),
        };
        let out = compose(&frame, &[label], 1.0).unwrap();
        // Justo a la izquierda de la primera letra, dentro del margen: azul.
        let pad = out.pixel_rgba(12, 28).unwrap();
        assert!(pad[2] > 200 && pad[0] < 120, "etiqueta: {pad:?}");
    }

    #[test]
    fn el_texto_se_pinta_en_la_exportacion() {
        if font().is_none() {
            return; // Sin Segoe UI ni Arial (fuera de Windows) no hay letras.
        }
        let frame = Frame::new(atic_capture::Rect::new(0, 0, 120, 60), vec![255; 120 * 60 * 4]);
        let text = Shape {
            tool: Tool::Text,
            color: 0x000000,
            width: 30.0,
            points: vec![(4.0, 4.0), (116.0, 4.0)],
            text: "HH".into(),
            fill: Fill::Outline,
            style: Style::default(),
        };
        let out = compose(&frame, &[text.clone()], 1.0).unwrap();
        let dark = (0..60)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .filter(|&(x, y)| out.pixel_rgba(x, y).unwrap()[0] < 100)
            .count();
        assert!(dark > 100, "las letras dejan tinta: {dark} píxeles");
        // Y el borrador lo encuentra en su caja.
        assert!(text.hit((10.0, 20.0), 0.0));
        assert!(!text.hit((110.0, 55.0), 0.0));
    }
}

