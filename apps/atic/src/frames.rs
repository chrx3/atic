//! Tiras de cuadros: la pill dibujada cuadro a cuadro y sin ventana.
//!
//! Un agente que cambia una transición (la tira grande, el inicio, la cara a la derecha) no puede
//! mirarla en la pantalla del usuario. Aquí se monta una vista de prueba en `HeadlessAppContext`
//! (Metal sin ventana, sin NSWindow), se avanza el tiempo en pasos de 16 ms con el mismo resorte
//! de la pill (`Anim`) y se guarda cada cuadro en PNG, más una sola imagen «tira» con los
//! cuadros lado a lado.
//!
//! Qué es: la geometría de la pill de verdad. La piel, las fichas y la cara salen de
//! `strip_geometry::shoot`, que compone las mismas funciones que `Pill::shape`, `mark_center`,
//! `strip_first` y `strip_tile` (una sola fuente), y los íconos y nombres son los del catálogo
//! (`pill_tools`). Qué no es: no monta `Pill` (su `new` arranca hilos de audio, atajos
//! globales y el celular, y su `render` lee `Instant::now()`), así que no hay vistazos, paneles
//! ni estado del usuario; el cambio de paso va parejo, sin el deslizamiento.
//!
//! Se corre con `scripts/pill-frames.sh <escena>` (ver AGENTS.md).

use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

use gpui::{canvas, div, hsla, point, prelude::*, px, size, Bounds, Corners, HeadlessAppContext, Hsla, TransformationMatrix, Window};
use image::{imageops, RgbaImage};

use crate::anim::{ease_island, Anim, SpringKind, Tween};
use crate::geometry::{self, Edge, Rect};
use crate::liquid::Silhouette;
use crate::pill_tools::{self, Page, StripId};
use crate::strip_geometry::{self as geo, Moment, Strip};
use crate::{grow_outward, icons, notch_shoulder, Assets, BIG_ICON, BIG_LABEL_H, BIG_LABEL_SIZE, BIG_RADIUS, MARK_SIZE, PAGE_SWITCH_MS, TAB_RADIUS};

/// Un cuadro cada tanto: lo que dura el paso del reloj de las capturas.
const STEP_MS: u64 = 16;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Scene {
    /// Abrir la tira grande y cerrarla (cara a la izquierda, tab suelto).
    TiraGrande,
    /// Clic en la cara: el inicio nace del tab y se recoge.
    Inicio,
    /// Fundida con el notch, la cara en el ala derecha, abrir y cerrar la tira grande.
    CaraDerecha,
    /// La tira grande en el costado derecho, abrir y cerrar.
    Costado,
    /// Arriba: pasar a la página «Más» y volver.
    Mas,
    /// En el costado: pasar a la página «Más» y volver.
    MasCostado,
}

impl Scene {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "tira-grande" => Self::TiraGrande,
            "inicio" => Self::Inicio,
            "cara-derecha" => Self::CaraDerecha,
            "costado" => Self::Costado,
            "mas" => Self::Mas,
            "mas-costado" => Self::MasCostado,
            _ => return None,
        })
    }

    /// Ancho y alto del lienzo, en px lógicos.
    fn canvas(self) -> (f32, f32) {
        match self {
            Self::Inicio => (520., 330.),
            Self::Costado | Self::MasCostado => (300., 560.),
            _ => (660., 170.),
        }
    }

    /// Cuánto dura la escena (ms) y cuándo se abre y se cierra la tira.
    fn script(self) -> (u64, u64, u64) {
        match self {
            Self::Inicio => (1900, 120, 1100),
            Self::Mas | Self::MasCostado => (3000, 120, 2700),
            _ => (1700, 120, 900),
        }
    }

    /// Cuándo se pasa a «Más» y cuándo se vuelve (solo `Mas`).
    fn switches(self) -> &'static [(u64, bool)] {
        match self {
            Self::Mas | Self::MasCostado => &[(800, true), (1700, false)],
            _ => &[],
        }
    }

    fn edge(self) -> Edge {
        match self {
            Self::Costado | Self::MasCostado => Edge::Right,
            _ => Edge::Top,
        }
    }

    fn face_right(self) -> bool {
        self == Self::CaraDerecha
    }
}

/// Las herramientas de la tira: las del catálogo, 12 a la vista y dos detrás de «Más».
fn tool_layout() -> pill_tools::Layout {
    let ring: Vec<usize> = (0..12).collect();
    pill_tools::layout(&ring, &[12, 13])
}

/// Una ficha dibujada.
#[derive(Clone)]
struct TileDraw {
    rect: Rect,
    alpha: f32,
    icon: (f32, f32),
    icon_size: f32,
    icon_path: &'static str,
    label: &'static str,
    label_at: (f32, f32),
    label_w: f32,
}

/// Lo que se dibuja en un cuadro.
#[derive(Default, Clone)]
struct Drawing {
    skin: Vec<(f32, f32)>,
    skin_top_tab: Option<(Rect, f32)>,
    tiles: Vec<TileDraw>,
    face: Option<(f32, f32)>,
    face_col: Option<Rect>,
    rows: Vec<(Rect, f32)>,
}

/// El estado animado de una escena: el mismo resorte de la tira y del notch.
struct Rig {
    scene: Scene,
    open: Anim,
    base: Instant,
    opened: bool,
    closed: bool,
    /// Cuántos cambios de paso ya empezaron y el último: (cuándo empezó, hacia «Más»).
    switches_done: usize,
    switch: Option<(u64, bool)>,
    more: bool,
    layout: pill_tools::Layout,
}

impl Rig {
    fn new(scene: Scene) -> Self {
        let base = Instant::now();
        let mut open = Anim::of(Tween::new(0.0, Duration::from_millis(240), ease_island), SpringKind::Spatial);
        // Expressive: el resorte, no la curva de Atic (`Anim::restyle`).
        open.restyle(true, base);
        Self { scene, open, base, opened: false, closed: false, switches_done: 0, switch: None, more: false, layout: tool_layout() }
    }

    fn strip(&self) -> Strip {
        let pages = [Page::Ring, Page::More].map(|page| pill_tools::strip_page(&self.layout, page, false).len()).into_iter().max().unwrap_or(0);
        Strip { large: true, edge: Some(self.scene.edge()), pages, face_right: self.scene.face_right() }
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
        while let Some(&(at, to_more)) = self.scene.switches().get(self.switches_done) {
            if ms < at {
                break;
            }
            self.switch = Some((at, to_more));
            self.more = to_more;
            self.switches_done += 1;
        }
        let open = self.open.value(now);
        let (w, h) = self.scene.canvas();
        let work = Rect::new(0., 0., w, h);
        if self.scene == Scene::Inicio {
            return home(&work, open);
        }
        let edge = self.scene.edge();
        let strip = self.strip();
        let notch = (self.scene == Scene::CaraDerecha).then(|| Rect::new(w / 2. - 95., 0., 190., 32.));
        let home_along = if edge.is_vertical() { h / 2. } else { w / 2. };
        let progress = self.switch.map(|(at, _)| ((ms - at) as f32 / PAGE_SWITCH_MS).clamp(0., 1.)).filter(|p| *p < 1.);
        let (from_page, to_page) = match (self.switch, progress) {
            (Some((_, to_more)), Some(_)) => (if to_more { Page::Ring } else { Page::More }, if to_more { Page::More } else { Page::Ring }),
            _ => (if self.more { Page::More } else { Page::Ring }, if self.more { Page::More } else { Page::Ring }),
        };
        let slots_of = |page| pill_tools::strip_page(&self.layout, page, false);
        let (from_slots, to_slots) = (slots_of(from_page), slots_of(to_page));
        let to_count = to_slots.len();
        // Durante el cambio de paso, primero salen las fichas viejas y después entran las nuevas.
        let leaving = progress.is_some_and(|p| p < crate::PAGE_OUT_END + 0.0001 && from_page != to_page);
        let (slots, fade): (&Vec<StripId>, Box<dyn Fn(usize) -> f32>) = match progress {
            Some(p) if leaving => (&from_slots, Box::new(move |_| 1.0 - geo::page_out(p))),
            Some(p) => (&to_slots, Box::new(move |index| geo::page_in(Some(p), index, to_count))),
            None => (&to_slots, Box::new(|_| 1.0)),
        };
        let shot = geo::shoot(&Moment {
            strip,
            work,
            notch,
            home_along,
            open,
            count: slots.len(),
            switch: progress.map(|p| (p, strip.open_target())),
        });
        let mut drawing = skin(&work, edge, &shot.rect, notch.as_ref());
        drawing.face = Some(shot.face);
        let reveal = open.clamp(0., 1.);
        if reveal > 0.02 {
            drawing.face_col = shot.face_col;
            for (index, (slot, tile)) in slots.iter().zip(&shot.tiles).enumerate() {
                let alpha = reveal * fade(index);
                let scale = (0.4 + 0.6 * open.max(0.)) * (0.8 + 0.2 * fade(index));
                drawing.tiles.push(TileDraw {
                    rect: tile.rect(),
                    alpha,
                    icon: tile.icon,
                    icon_size: BIG_ICON * scale,
                    icon_path: icons::styled(slot.icon(), true, false),
                    label: slot.label(),
                    label_at: tile.label,
                    label_w: strip.cross(index, slots.len()).1 - 4.,
                });
            }
        }
        drawing
    }
}

/// La piel del tab como la pinta `Frame::paint_base` (arriba: `top_tab` desde la orilla, o hasta el notch; en
/// un costado, `tab_outline`).
fn skin(work: &Rect, edge: Edge, rect: &Rect, notch: Option<&Rect>) -> Drawing {
    if edge != Edge::Top {
        return Drawing { skin: geometry::tab_outline(edge, work, rect, TAB_RADIUS, notch_shoulder()), ..Default::default() };
    }
    let rect = match notch {
        Some(notch) => geometry::under_notch(rect, notch),
        None => grow_outward(rect, edge, 1.0),
    };
    Drawing { skin_top_tab: Some((rect, TAB_RADIUS.min(rect.w.min(rect.h) / 2.))), ..Default::default() }
}

/// El inicio: un clic en la cara hace nacer el panel del tab (el contorno solo crece).
fn home(work: &Rect, a: f32) -> Drawing {
    let panel_w = crate::clipboard::PANEL_W;
    let panel_h = 250.;
    let length = crate::anim::lerp(crate::TAB_LENGTH, panel_w, a);
    let thick = crate::anim::lerp(crate::TAB_THICK, crate::TAB_THICK + panel_h, a);
    let rect = Edge::Top.tab_rect(work, work.w / 2., length, thick);
    let mut drawing = skin(work, Edge::Top, &rect, None);
    if let Some((top, radius)) = &mut drawing.skin_top_tab {
        *radius = crate::anim::lerp(TAB_RADIUS, 26., a.clamp(0., 1.)).min(top.w.min(top.h) / 2.);
    }
    if a > 0.05 {
        for row in 0..4 {
            let y = crate::TAB_THICK + 12. + row as f32 * 54.;
            drawing.rows.push((Rect::new(rect.x + 14., y, rect.w - 28., 46. * a.clamp(0., 1.)), a.clamp(0., 1.)));
        }
    }
    drawing.face = Some((rect.x + 6. + MARK_SIZE / 2., crate::TAB_THICK / 2.));
    drawing
}

/// La vista de prueba: pinta el `Drawing` actual con la silueta de la pill.
struct SceneView {
    drawing: Drawing,
    fused: bool,
}

fn gray(l: f32, a: f32) -> Hsla {
    hsla(0., 0., l, a)
}

fn paint(view: &SceneView, window: &mut Window, cx: &mut gpui::App) {
    let drawing = &view.drawing;
    let mut skin = Silhouette::new();
    if let Some((rect, radius)) = &drawing.skin_top_tab {
        skin.top_tab(rect, *radius, notch_shoulder());
    } else {
        skin.polygon(&drawing.skin);
    }
    if let Some(path) = skin.build() {
        window.paint_path(path, if view.fused { gray(0., 1.) } else { gray(0.1, 1.) });
    }
    for tile in &drawing.tiles {
        let fit = tile.rect.w.min(tile.rect.h) / 2.;
        window.paint_quad(gpui::fill(bounds(&tile.rect), gray(1., 0.12 * tile.alpha)).corner_radii(Corners::all(px(BIG_RADIUS.min(fit)))));
        let _ = window.paint_svg(
            bounds(&Rect::centered(tile.icon, tile.icon_size, tile.icon_size)),
            tile.icon_path.into(),
            None,
            TransformationMatrix::unit(),
            gray(1., 0.9 * tile.alpha),
            cx,
        );
    }
    if let Some(col) = &drawing.face_col {
        let fit = col.w.min(col.h) / 2.;
        window.paint_quad(gpui::fill(bounds(col), gray(1., 0.12)).corner_radii(Corners::all(px(BIG_RADIUS.min(fit)))));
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
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let _ = cx;
        let snapshot = SceneView { drawing: self.drawing.clone(), fused: self.fused };
        let mut root = div().size_full().relative().bg(hsla(0.58, 0.12, 0.86, 1.));
        root = root.child(canvas(|_, _, _| {}, move |_, _, window, cx| paint(&snapshot, window, cx)).size_full());
        // Los nombres, como elementos: el texto lo arma el sistema de texto.
        for tile in &self.drawing.tiles {
            root = root.child(
                div()
                    .absolute()
                    .left(px(tile.label_at.0 - tile.label_w / 2.))
                    .top(px(tile.label_at.1 - BIG_LABEL_H / 2.))
                    .w(px(tile.label_w))
                    .h(px(BIG_LABEL_H))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_center()
                    .text_size(px(BIG_LABEL_SIZE))
                    .text_color(gray(1., 0.8 * tile.alpha))
                    .child(tile.label),
            );
        }
        root
    }
}

/// Las capturas de `scene` cada 16 ms; devuelve los cuadros.
fn capture(scene: Scene) -> anyhow::Result<Vec<RgbaImage>> {
    // El sistema de texto de verdad no pide el hilo principal (`MacPlatform::new` sí).
    let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(Assets), gpui_platform::current_headless_renderer);
    let (w, h) = scene.canvas();
    let fused = scene == Scene::CaraDerecha;
    let window = cx.open_window(size(px(w), px(h)), |_, cx| cx.new(|_| SceneView { drawing: Drawing::default(), fused }))?;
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
    let name = std::env::var("PILL_FRAMES_SCENE").expect("PILL_FRAMES_SCENE=<escena>");
    let scene = Scene::parse(&name).unwrap_or_else(|| panic!("escena desconocida: {name}"));
    let out = PathBuf::from(std::env::var("PILL_FRAMES_OUT").expect("PILL_FRAMES_OUT=<carpeta>"));
    std::fs::create_dir_all(&out).unwrap();
    let every: usize = std::env::var("PILL_FRAMES_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let frames = capture(scene).expect("capturar la escena");
    for (i, frame) in frames.iter().enumerate() {
        frame.save(out.join(format!("{name}-{:04}ms.png", i as u64 * STEP_MS))).unwrap();
    }
    let columns = if scene.canvas().1 > 300. { 6 } else { 4 };
    sheet(&frames, every, columns).save(out.join(format!("{name}-tira.png"))).unwrap();
    println!("cuadros: {} en {}", frames.len(), out.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_escenas_se_arman_sin_gpui() {
        for scene in [Scene::TiraGrande, Scene::CaraDerecha, Scene::Inicio, Scene::Costado, Scene::Mas, Scene::MasCostado] {
            let mut rig = Rig::new(scene);
            let (total, ..) = scene.script();
            assert!(rig.at(0).tiles.is_empty(), "{scene:?} cerrada no lleva fichas grandes");
            let mut seen_open = false;
            let mut ms = 0;
            while ms <= total {
                let drawing = rig.at(ms);
                assert!(drawing.skin_top_tab.is_some() || drawing.skin.len() > 4, "{scene:?} a {ms} ms");
                seen_open |= !drawing.tiles.is_empty() || !drawing.rows.is_empty();
                ms += STEP_MS;
            }
            assert!(seen_open, "{scene:?} debe abrirse");
        }
    }
}
