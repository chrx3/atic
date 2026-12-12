//! Tiras de cuadros: la geometría de la pill dibujada cuadro a cuadro y sin ventana.
//!
//! Un agente que cambia una transición (la tira grande, el inicio, la cara a la derecha)
//! no puede mirarla en la pantalla del usuario. Aquí se monta una vista de prueba en
//! `HeadlessAppContext` (Metal sin ventana, sin NSWindow), se avanza el tiempo en
//! pasos de 16 ms con el mismo resorte de la pill (`Anim`) y se guarda cada cuadro en
//! PNG, más una sola imagen «tira» con los cuadros lado a lado.
//!
//! Qué es y qué no es: usa las mismas funciones de forma que la pill (`geometry::tab_outline`,
//! `liquid::Silhouette`, `big_cell`/`big_row_cells`/`strip_k_of` y las constantes) y los
//! mismos resortes, pero NO monta `Pill`: su `new` arranca hilos de audio, atajos
//! globales y el celular, y `render` lee `Instant::now()`. Es la silueta, las fichas y la
//! cara; sin íconos ni textos. Si cambias la geometría de verdad en `main.rs`, replica aquí
//! el cambio en `Rig`.
//!
//! Se corre con `scripts/pill-frames.sh <escena>` (ver AGENTS.md).

use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

use gpui::{canvas, div, hsla, point, prelude::*, px, size, Bounds, Corners, Hsla, HeadlessAppContext, Window};
use image::{imageops, RgbaImage};

use crate::anim::{ease_island, lerp, Anim, SpringKind, Tween};
use crate::geometry::{self, Edge, Rect};
use crate::liquid::Silhouette;
use crate::{
    big_cell, big_row_cells, notch_shoulder, strip_k_of, BIG_BAND, BIG_GAP, BIG_PAD, BIG_RADIUS, BIG_TILE_H, BIG_TILE_W,
    MARK_SIZE, TAB_LENGTH, TAB_RADIUS, TAB_THICK,
};

/// Un cuadro cada tanto: lo que dura el paso del reloj de las capturas.
const STEP_MS: u64 = 16;
/// Fichas de la tira grande del ejemplo (7 + 6, como con 13 herramientas).
const TOOLS: usize = 13;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Scene {
    /// Abrir la tira grande y cerrarla (cara a la izquierda, tab suelto).
    TiraGrande,
    /// Clic en la cara: el inicio nace del tab y se recoge.
    Inicio,
    /// Fundida con el notch, la cara en el ala derecha, abrir y cerrar la tira grande.
    CaraDerecha,
}

impl Scene {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "tira-grande" => Some(Self::TiraGrande),
            "inicio" => Some(Self::Inicio),
            "cara-derecha" => Some(Self::CaraDerecha),
            _ => None,
        }
    }

    /// Alto y ancho del lienzo, en px lógicos.
    fn canvas(self) -> (f32, f32) {
        match self {
            Self::Inicio => (520., 330.),
            _ => (660., 170.),
        }
    }

    /// Cuánto dura la escena y cuándo se abre y se cierra (ms).
    fn script(self) -> (u64, u64, u64) {
        match self {
            Self::Inicio => (1900, 120, 1100),
            _ => (1700, 120, 900),
        }
    }
}

/// Lo que se dibuja en un cuadro.
#[derive(Default, Clone)]
struct Drawing {
    outline: Vec<(f32, f32)>,
    notch: Option<Rect>,
    tiles: Vec<(Rect, f32)>,
    face: Option<(f32, f32)>,
    rows: Vec<(Rect, f32)>,
}

/// El estado animado de una escena: el mismo resorte de la tira y del notch.
struct Rig {
    scene: Scene,
    open: Anim,
    base: Instant,
    opened: bool,
    closed: bool,
}

impl Rig {
    fn new(scene: Scene) -> Self {
        let base = Instant::now();
        let mut open = Anim::of(Tween::new(0.0, Duration::from_millis(240), ease_island), SpringKind::Spatial);
        // Expressive: el resorte, no la curva de Atic (`Anim::restyle`).
        open.restyle(true, base);
        Self { scene, open, base, opened: false, closed: false }
    }

    fn at(&mut self, ms: u64) -> Drawing {
        let now = self.base + Duration::from_millis(ms);
        let (_, open_at, close_at) = self.scene.script();
        if !self.opened && ms >= open_at {
            self.open.set(1.0, now);
            self.opened = true;
        }
        if !self.closed && ms >= close_at {
            self.open.set(0.0, now);
            self.closed = true;
        }
        let a = self.open.value(now);
        let (w, h) = self.scene.canvas();
        let work = Rect::new(0., 0., w, h);
        match self.scene {
            Scene::TiraGrande => strip(&work, a, None, false),
            Scene::CaraDerecha => strip(&work, a, Some(Rect::new(w / 2. - 95., 0., 190., 32.)), true),
            Scene::Inicio => home(&work, a),
        }
    }
}

/// La tira grande abierta en `a` (0 cerrada, 1 abierta), como `Pill::strip_tile`: cada ficha se
/// reparte en el grosor que hay (`strip_k_of`), así la piel las contiene mientras crece.
fn strip(work: &Rect, a: f32, notch: Option<Rect>, face_right: bool) -> Drawing {
    let top = notch.map_or(0., |n| n.h);
    let (closed_len, closed_thick) = match &notch {
        Some(n) => (geometry::fused_length(n, geometry::NOTCH_WING), n.h + 8.),
        None => (TAB_LENGTH, TAB_THICK),
    };
    let cols = TOOLS.div_ceil(2);
    let open_len = BIG_PAD * 2. + cols as f32 * BIG_TILE_W + (cols as f32 - 1.) * BIG_GAP;
    let length = lerp(closed_len, closed_len.max(open_len), a);
    let thick = closed_thick + (BIG_BAND - TAB_THICK) * a;
    let along = work.w / 2.;
    let rect = Edge::Top.tab_rect(work, along, length, thick);
    let radius = TAB_RADIUS.min(rect.w.min(rect.h) / 2.);
    let outline = if notch.is_some() {
        geometry::tab_outline(Edge::Top, work, &rect, radius, notch_shoulder())
    } else {
        geometry::tab_outline(Edge::Top, work, &rect, radius, 0.)
    };
    let k = strip_k_of(thick - top, BIG_BAND);
    let count = TOOLS;
    let first_row = count.div_ceil(2);
    let mut tiles = Vec::new();
    if a > 0.02 {
        let total = cols as f32 * BIG_TILE_W + (cols as f32 - 1.) * BIG_GAP;
        for index in 0..count {
            let (row, col) = big_cell(index, count);
            let n = if row == 0 { first_row } else { count - first_row };
            let (start, width) = big_row_cells(n, cols.max(n), BIG_TILE_W, BIG_GAP)[col];
            let cross = BIG_PAD + row as f32 * (BIG_TILE_H + BIG_GAP);
            let cx = along + (start + width / 2. - total / 2.) * a;
            let cy = work.y + top + k * (cross + BIG_TILE_H / 2.);
            tiles.push((Rect::centered((cx, cy), width * a, BIG_TILE_H * k), a));
        }
    }
    // La cara descansa en el ala (fundida) o al principio del tab, y con la tira abierta
    // se queda en su esquina de arriba.
    let face_y = if notch.is_some() { top / 2. } else { closed_thick / 2. };
    let (closed_x, open_x) = match (&notch, face_right) {
        (Some(n), true) => (n.right() + (closed_len - n.w) / 4., rect.right() - BIG_PAD - MARK_SIZE / 2.),
        (Some(n), false) => (n.x - (closed_len - n.w) / 4., rect.x + BIG_PAD + MARK_SIZE / 2.),
        (None, true) => (rect.right() - 6. - MARK_SIZE / 2., rect.right() - BIG_PAD - MARK_SIZE / 2.),
        (None, false) => (rect.x + 6. + MARK_SIZE / 2., rect.x + BIG_PAD + MARK_SIZE / 2.),
    };
    let face_x = lerp(closed_x, open_x, a);
    Drawing { outline, notch, tiles, face: Some((face_x, face_y)), rows: Vec::new() }
}

/// El inicio: un clic en la cara hace nacer el panel del tab (el contorno solo crece).
fn home(work: &Rect, a: f32) -> Drawing {
    let panel_w = crate::clipboard::PANEL_W;
    let panel_h = 250.;
    let length = lerp(TAB_LENGTH, panel_w, a);
    let thick = lerp(TAB_THICK, TAB_THICK + panel_h, a);
    let rect = Edge::Top.tab_rect(work, work.w / 2., length, thick);
    let radius = lerp(TAB_RADIUS, 26., a.clamp(0., 1.)).min(rect.w.min(rect.h) / 2.);
    let outline = geometry::tab_outline(Edge::Top, work, &rect, radius, 0.);
    let mut rows = Vec::new();
    if a > 0.05 {
        for row in 0..4 {
            let y = TAB_THICK + 12. + row as f32 * 54.;
            rows.push((Rect::new(rect.x + 14., y, rect.w - 28., 46. * a.clamp(0., 1.)), a.clamp(0., 1.)));
        }
    }
    Drawing { outline, notch: None, tiles: Vec::new(), face: Some((rect.x + 6. + MARK_SIZE / 2., TAB_THICK / 2.)), rows }
}

/// La vista de prueba: pinta el `Drawing` actual con la silueta de la pill.
struct SceneView {
    drawing: Drawing,
}

fn gray(l: f32, a: f32) -> Hsla {
    hsla(0., 0., l, a)
}

fn paint(drawing: &Drawing, window: &mut Window) {
    let mut skin = Silhouette::new();
    skin.polygon(&drawing.outline);
    if let Some(path) = skin.build() {
        window.paint_path(path, gray(0.1, 1.));
    }
    if let Some(n) = &drawing.notch {
        window.paint_quad(gpui::fill(bounds(n), gray(0., 1.)).corner_radii(Corners { top_left: px(0.), top_right: px(0.), bottom_left: px(12.), bottom_right: px(12.) }));
    }
    for (tile, alpha) in &drawing.tiles {
        window.paint_quad(gpui::fill(bounds(tile), gray(1., 0.12 * alpha)).corner_radii(Corners::all(px(BIG_RADIUS.min(tile.h / 2.).min(tile.w / 2.)))));
        let icon = Rect::centered((tile.center().0, tile.y + tile.h * 0.36), 22. * alpha, 22. * alpha);
        window.paint_quad(gpui::fill(bounds(&icon), gray(1., 0.7 * alpha)).corner_radii(Corners::all(px(6.))));
    }
    for (row, alpha) in &drawing.rows {
        window.paint_quad(gpui::fill(bounds(row), gray(1., 0.1 * alpha)).corner_radii(Corners::all(px(12.))));
    }
    if let Some((x, y)) = drawing.face {
        let face = Rect::centered((x, y), MARK_SIZE, MARK_SIZE);
        window.paint_quad(gpui::fill(bounds(&face), hsla(0.12, 0.9, 0.62, 1.)).corner_radii(Corners::all(px(MARK_SIZE / 2.))));
        for dx in [-5., 5.] {
            let eye = Rect::centered((x + dx, y - 2.), 4., 6.);
            window.paint_quad(gpui::fill(bounds(&eye), gray(0.1, 1.)).corner_radii(Corners::all(px(2.))));
        }
    }
}

fn bounds(rect: &Rect) -> Bounds<gpui::Pixels> {
    Bounds::new(point(px(rect.x), px(rect.y)), size(px(rect.w), px(rect.h)))
}

impl Render for SceneView {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let drawing = self.drawing.clone();
        // El escritorio de fondo: claro, para que se lea la piel oscura.
        div().size_full().bg(hsla(0.58, 0.12, 0.86, 1.)).child(canvas(|_, _, _| {}, move |_, _, window, _| paint(&drawing, window)).size_full())
    }
}

/// Las capturas de `scene` cada 16 ms; devuelve los cuadros.
fn capture(scene: Scene) -> anyhow::Result<Vec<RgbaImage>> {
    // Sin textos: el sistema de texto de verdad pide el hilo principal (`MacPlatform::new`) y
    // las pruebas corren en otro.
    let text_system = Arc::new(gpui::NoopTextSystem::new());
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), gpui_platform::current_headless_renderer);
    let (w, h) = scene.canvas();
    let window = cx.open_window(size(px(w), px(h)), |_, cx| cx.new(|_| SceneView { drawing: Drawing::default() }))?;
    let mut rig = Rig::new(scene);
    let (total, ..) = scene.script();
    let mut frames = Vec::new();
    let mut ms = 0;
    while ms <= total {
        let drawing = rig.at(ms);
        cx.update_window(window.into(), |view, window, cx| {
            let view = view.downcast::<SceneView>().expect("la vista de la escena");
            view.update(cx, |view, cx| {
                view.drawing = drawing;
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
        })?;
        frames.push(cx.capture_screenshot(window.into())?);
        ms += STEP_MS;
    }
    Ok(frames)
}

/// Los cuadros lado a lado: uno de cada `every` (de izquierda a derecha y de arriba abajo).
fn sheet(frames: &[RgbaImage], every: usize, columns: u32) -> RgbaImage {
    let picked: Vec<&RgbaImage> = frames.iter().step_by(every.max(1)).collect();
    let (w, h) = (frames[0].width(), frames[0].height());
    let rows = (picked.len() as u32).div_ceil(columns);
    let gap = 4;
    let mut out = RgbaImage::from_pixel(columns * (w + gap) + gap, rows * (h + gap) + gap, image::Rgba([255, 255, 255, 255]));
    for (i, frame) in picked.iter().enumerate() {
        let (col, row) = (i as u32 % columns, i as u32 / columns);
        imageops::overlay(&mut out, *frame, (gap + col * (w + gap)) as i64, (gap + row * (h + gap)) as i64);
    }
    out
}

/// `PILL_FRAMES_SCENE=tira-grande cargo test … frames -- --ignored` (lo hace `scripts/pill-frames.sh`).
#[test]
#[ignore = "genera PNG: lo corre scripts/pill-frames.sh"]
fn guarda_los_cuadros_de_la_escena() {
    let name = std::env::var("PILL_FRAMES_SCENE").expect("PILL_FRAMES_SCENE=<tira-grande|inicio|cara-derecha>");
    let scene = Scene::parse(&name).unwrap_or_else(|| panic!("escena desconocida: {name}"));
    let out = PathBuf::from(std::env::var("PILL_FRAMES_OUT").expect("PILL_FRAMES_OUT=<carpeta>"));
    std::fs::create_dir_all(&out).unwrap();
    let every: usize = std::env::var("PILL_FRAMES_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let frames = capture(scene).expect("capturar la escena");
    for (i, frame) in frames.iter().enumerate() {
        frame.save(out.join(format!("{name}-{:04}ms.png", i as u64 * STEP_MS))).unwrap();
    }
    sheet(&frames, every, 4).save(out.join(format!("{name}-tira.png"))).unwrap();
    println!("cuadros: {} en {}", frames.len(), out.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_escenas_se_arman_sin_gpui() {
        for scene in [Scene::TiraGrande, Scene::CaraDerecha, Scene::Inicio] {
            let mut rig = Rig::new(scene);
            let (total, ..) = scene.script();
            assert!(rig.at(0).tiles.is_empty(), "{scene:?} cerrada no lleva fichas grandes");
            let mut seen_open = false;
            let mut ms = 0;
            while ms <= total {
                let drawing = rig.at(ms);
                assert!(drawing.outline.len() > 4, "{scene:?} a {ms} ms");
                seen_open |= !drawing.tiles.is_empty() || !drawing.rows.is_empty();
                ms += STEP_MS;
            }
            assert!(seen_open, "{scene:?} debe abrirse");
        }
    }
}
