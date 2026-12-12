//! La geometría de la tira y de la cara de la pill, pura: sin GPUI de ventana ni el estado de
//! `Pill`. Es la única fuente: `main.rs` (`strip_cell`, `strip_tile`, `strip_first`,
//! `mark_center`, `shape`…) llama aquí con lo que sabe en cada instante, y `frames.rs` dibuja
//! con las mismas funciones las tiras de cuadros (`scripts/pill-frames.sh`).
//!
//! `Strip` es lo que no cambia de un cuadro a otro (opción de tira grande, borde, fichas de la
//! página más larga, de qué lado va la cara); lo que cambia (progreso `open`, largo, grosor)
//! entra como argumento.

use crate::anim::{lerp, segment};
use crate::geometry::{self, Edge, Rect};
use crate::{
    ease_page, BIG_BAND, BIG_GAP, BIG_PAD, BIG_SIDE_BAND, BIG_TILE_H, BIG_TILE_W, BIG_ICON_Y, BIG_LABEL_H, BIG_LABEL_Y,
    MARK_GAP, MARK_SIZE, PAGE_IN_SPAN, PAGE_IN_STAGGER, PAGE_IN_START, PAGE_LENGTH_SPAN, PAGE_LENGTH_START, PAGE_OUT_END, TAB_LENGTH, TAB_THICK, TOOL_GAP, TOOL_W,
};

/// La fila y la columna de la ficha `index` de `count` en la tira grande: dos filas lo más
/// parejas posible, la primera con la que sobra (13 → 7 + 6), en orden de lectura.
pub(crate) fn big_cell(index: usize, count: usize) -> (usize, usize) {
    let first_row = count.div_ceil(2);
    if index < first_row { (0, index) } else { (1, index - first_row) }
}

/// Dónde empieza y cuánto mide cada una de las `n` fichas de una fila de la tira grande, en un
/// largo de `cols` celdas de `cell` con `gap` entre ellas. La fila llena el largo entero: con
/// `cols` fichas cada una es una celda; si falta una sola celda, la última ocupa dos; si faltan
/// más, todas se ensanchan por igual.
pub(crate) fn big_row_cells(n: usize, cols: usize, cell: f32, gap: f32) -> Vec<(f32, f32)> {
    if n == 0 {
        return Vec::new();
    }
    let length = cols as f32 * (cell + gap) - gap;
    if n + 1 == cols {
        return (0..n)
            .map(|i| (i as f32 * (cell + gap), if i + 1 == n { 2.0 * cell + gap } else { cell }))
            .collect();
    }
    let width = (length - (n as f32 - 1.0) * gap) / n as f32;
    (0..n).map(|i| (i as f32 * (width + gap), width)).collect()
}

/// Cuánto de la franja grande se ve con una de `thick` (0..1), de `band` abierta del todo.
pub(crate) fn strip_k_of(thick: f32, band: f32) -> f32 {
    (thick.min(band) / band).clamp(0.0, 1.0)
}

/// Una ficha de la tira grande en pantalla (`Strip::tile`).
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct StripTile {
    pub center: (f32, f32),
    pub icon: (f32, f32),
    pub label: (f32, f32),
    pub size: (f32, f32),
}

impl StripTile {
    pub(crate) fn rect(&self) -> Rect {
        Rect::centered(self.center, self.size.0, self.size.1)
    }
}

/// Dónde empieza y cuánto mide cada una de las `n` filas de la tira grande en un costado, en un
/// largo de `cols` celdas de `cell` con `gap` entre ellas: se reparte todo el largo por igual
/// (sin la regla de la ficha doble de arriba: aquí las dos columnas ya son el doble). Con
/// `n = cols`, una celda cada una.
pub(crate) fn big_even_cells(n: usize, cols: usize, cell: f32, gap: f32) -> Vec<(f32, f32)> {
    if n == 0 {
        return Vec::new();
    }
    let length = cols as f32 * (cell + gap) - gap;
    let size = (length - (n as f32 - 1.0) * gap) / n as f32;
    (0..n).map(|i| (i as f32 * (size + gap), size)).collect()
}

/// El ancho (a lo largo de la tira) de la columna de la cara con la tira grande: la cara y su aire.
pub(crate) const FACE_COL_W: f32 = MARK_SIZE + 2.0 * BIG_PAD;

/// Lo fijo de la tira: se arma una vez por cuadro con lo que sabe `Pill`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Strip {
    /// La opción de tira grande (`pill_strip_large`).
    pub large: bool,
    /// El borde donde está acoplada; `None` si flota.
    pub edge: Option<Edge>,
    /// Cuántas fichas mide de largo: las de la página más larga (`Pill::strip_pages`).
    pub pages: usize,
    /// La cara descansa a la derecha.
    pub face_right: bool,
}

impl Strip {
    /// ¿Va la tira grande? Con la opción encendida y la pill acoplada arriba o a un costado (en un
    /// costado, dos columnas); abajo, la compacta de siempre.
    pub(crate) fn big(&self) -> bool {
        self.large && matches!(self.edge, Some(edge) if edge != Edge::Bottom)
    }

    pub(crate) fn vertical(&self) -> bool {
        matches!(self.edge, Some(edge) if edge.is_vertical())
    }

    /// Lo que mide una ficha a lo largo de la tira (en un costado, su alto).
    pub(crate) fn tile_w(&self) -> f32 {
        match (self.big(), self.vertical()) {
            (false, _) => TOOL_W,
            (true, false) => BIG_TILE_W,
            (true, true) => BIG_TILE_H,
        }
    }

    /// El hueco entre dos fichas.
    pub(crate) fn gap(&self) -> f32 {
        if self.big() { BIG_GAP } else { TOOL_GAP }
    }

    /// El grosor de la franja con la tira grande abierta del todo.
    pub(crate) fn band_full(&self) -> f32 {
        if self.vertical() { BIG_SIDE_BAND } else { BIG_BAND }
    }

    /// Cuántas fichas mide de largo: las de la página más larga, o la mitad (redondeada hacia
    /// arriba) en dos filas o dos columnas.
    pub(crate) fn cols(&self) -> usize {
        if self.big() { self.pages.div_ceil(2) } else { self.pages }
    }

    /// El aire entre el borde del tab y la cara, y entre la cara y la primera ficha.
    pub(crate) fn pad(&self) -> f32 {
        if self.big() { BIG_PAD } else { 6.0 }
    }

    /// Lo que ocupan la marca y las fichas con la tira abierta, sin el largo mínimo del tab.
    pub(crate) fn block(&self) -> f32 {
        let tiles = self.cols() as f32 * (self.tile_w() + self.gap());
        if self.big() {
            // Margen, columna de la cara, hueco, fichas, margen (sin el hueco de más tras la última).
            return BIG_PAD * 2.0 + FACE_COL_W + tiles;
        }
        MARK_SIZE + 12.0 + tiles
    }

    /// El largo del tab con la tira abierta del todo.
    pub(crate) fn open_target(&self) -> f32 {
        TAB_LENGTH.max(self.block())
    }

    /// Dónde cae la ficha `index` de `count`: dónde empieza a lo largo (sin ensanche), cuánto mide
    /// a lo largo y en qué fila. Arriba, la primera fila lleva las que sobran y se lee de
    /// izquierda a derecha y de arriba abajo; en un costado van de a dos, de arriba abajo.
    pub(crate) fn cell(&self, index: usize, count: usize) -> (f32, f32, usize) {
        if !self.big() {
            return (index as f32 * (TOOL_W + TOOL_GAP), TOOL_W, 0);
        }
        if self.vertical() {
            // Las filas llenan el largo de la tira: con menos filas que la página más larga, se
            // estiran en alto por igual.
            let row = index / 2;
            let rows = count.div_ceil(2);
            let (start, height) = big_even_cells(rows, self.cols().max(rows), BIG_TILE_H, BIG_GAP)[row];
            return (start, height, row);
        }
        let (row, col) = big_cell(index, count);
        let first_row = count.div_ceil(2);
        let n = if row == 0 { first_row } else { count - first_row };
        let (start, width) = big_row_cells(n, self.cols().max(n), BIG_TILE_W, BIG_GAP)[col];
        (start, width, row)
    }

    /// Dónde cae la ficha a lo ancho de la franja (desde el borde hacia adentro), abierta del
    /// todo: dónde empieza y cuánto mide.
    pub(crate) fn cross(&self, index: usize, count: usize) -> (f32, f32) {
        let Some(edge) = self.edge else {
            return (0.0, 0.0);
        };
        if !edge.is_vertical() {
            return (Self::row_top(self.cell(index, count).2), BIG_TILE_H);
        }
        if index + 1 == count && count % 2 == 1 {
            return (BIG_PAD, BIG_TILE_W * 2.0 + BIG_GAP);
        }
        // Se lee de izquierda a derecha: en el borde derecho la primera columna es la de adentro.
        let col = if edge == Edge::Right { 1 - index % 2 } else { index % 2 };
        (BIG_PAD + col as f32 * (BIG_TILE_W + BIG_GAP), BIG_TILE_W)
    }

    /// Lo alto de la ficha de la fila `row`, abierta del todo.
    pub(crate) fn row_top(row: usize) -> f32 {
        BIG_PAD + row as f32 * (BIG_TILE_H + BIG_GAP)
    }

    /// Cuánto crece la franja con la tira grande abierta (`open`, de 0 a lo que le falta a
    /// `TAB_THICK` para dos filas o columnas). Con un panel abriéndose desde la tira se queda en
    /// lo que tenía (`notch_from_extra`): el contorno solo crece (regla 6).
    pub(crate) fn extra(&self, open: f32, panel_open: bool, notch_from_extra: f32) -> f32 {
        if !self.big() {
            return 0.0;
        }
        let grown = (self.band_full() - TAB_THICK) * open.clamp(0.0, 1.0);
        if panel_open { grown.max(notch_from_extra) } else { grown }
    }

    /// Cuánto de la franja grande se ve (0..1) con la franja de `thick` de grosor.
    pub(crate) fn k(&self, thick: f32) -> f32 {
        strip_k_of(thick, self.band_full())
    }

    /// La ficha `index` de `count` de la tira grande a lo largo en `u` (su centro, ya con la
    /// apertura) y con la franja de `thick`: su centro en pantalla, su tamaño y dónde van el ícono
    /// y el nombre. Todo se reparte en el grosor que hay (`k`), así la piel contiene siempre las
    /// fichas.
    pub(crate) fn tile(&self, work: &Rect, index: usize, count: usize, thick: f32, u: f32, open: f32) -> StripTile {
        let Some(edge) = self.edge else {
            return StripTile::default();
        };
        let k = self.k(thick);
        let (_, width, _) = self.cell(index, count);
        let (cross, cross_w) = self.cross(index, count);
        let center = edge.point(work, u, k * (cross + cross_w / 2.0));
        let (along_ext, cross_ext) = (width * open.max(0.0), cross_w * k);
        StripTile {
            center,
            // Dentro de la ficha, de arriba abajo en pantalla: ícono, nombre.
            icon: (center.0, center.1 - (BIG_TILE_H / 2.0 - BIG_ICON_Y) * k),
            label: (center.0, center.1 + (BIG_LABEL_Y + BIG_LABEL_H / 2.0 - BIG_TILE_H / 2.0) * k),
            size: if edge.is_vertical() { (cross_ext, along_ext) } else { (along_ext, cross_ext) },
        }
    }

    /// A lo largo, dónde queda la marca con la tira abierta del todo, en un tab de `length` que
    /// empieza en `start`: el margen del principio, o del final si la cara está a la derecha.
    pub(crate) fn mark_slot(&self, start: f32, length: f32) -> f32 {
        // Con la tira grande la cara va centrada en su columna (`face_column`).
        let half = if self.big() { FACE_COL_W / 2.0 } else { MARK_SIZE / 2.0 };
        if self.face_right {
            start + length - self.pad() - half
        } else {
            start + self.pad() + half
        }
    }

    /// La columna de la cara con la tira grande abierta en `open`, centrada en la cara
    /// (`center`): de alto completo (las dos filas o columnas, con el mismo margen que las fichas)
    /// y de ancho `FACE_COL_W`. Es el botón de la cara. `None` si la tira no es grande.
    pub(crate) fn face_column(&self, center: (f32, f32), thick: f32, open: f32) -> Option<Rect> {
        if !self.big() {
            return None;
        }
        let across = (self.band_full() - 2.0 * BIG_PAD) * self.k(thick);
        let along = FACE_COL_W * open.max(0.0);
        let (w, h) = if self.vertical() { (across, along) } else { (along, across) };
        Some(Rect::centered(center, w, h))
    }

    /// Donde empiezan las fichas con la cara a la derecha: al principio del tab (su bloque,
    /// alineado al final, que termina en `end`) y la marca queda tras la última. La tira grande
    /// deja su margen antes de la primera.
    pub(crate) fn first_from_end(&self, end: f32) -> f32 {
        end - self.block() + if self.big() { BIG_PAD } else { 0.0 }
    }

    /// Donde empieza la tira con la cara a la izquierda: justo después de la marca (en
    /// `mark_along`).
    pub(crate) fn first_after_mark(&self, mark_along: f32) -> f32 {
        if self.big() {
            // Tras la columna de la cara, con el hueco de las fichas.
            return mark_along + FACE_COL_W / 2.0 + BIG_GAP;
        }
        mark_along + MARK_SIZE / 2.0 + self.pad()
    }

    /// El centro de la ficha que empieza en `start` y mide `width` (en la tira abierta del todo),
    /// a lo largo, con la tira abierta en `open` y sus fichas desde `first`. Con la cara a la
    /// derecha la tira crece desde ella hacia la izquierda (espejo): así sigue dentro de la piel
    /// mientras el tab se abre; abierta del todo cae en el mismo lugar.
    pub(crate) fn tool_along(&self, first: f32, start: f32, width: f32, open: f32) -> f32 {
        let open = open.max(0.0);
        if self.face_right {
            // Hasta donde llegan las fichas abiertas del todo (la tira grande no cuenta el hueco
            // de más tras la última).
            let span = self.cols() as f32 * (self.tile_w() + self.gap()) - if self.big() { BIG_GAP } else { 0.0 };
            return first + span - (span - (start + width / 2.0)) * open;
        }
        first + (start + width / 2.0) * open
    }

    /// La profundidad de la marca: la de siempre, o con la tira grande, al centro del bloque de
    /// filas (o columnas): centrada en su columna.
    pub(crate) fn mark_depth(&self, depth: f32, thick: f32, open: f32) -> f32 {
        if self.big() { lerp(depth, self.k(thick) * self.band_full() / 2.0, open) } else { depth }
    }
}

/// El largo del tab: el de reposo hacia el de la tira abierta según `strip`, sin bajar del de
/// reposo con lo que muestra (`rest_length`).
pub(crate) fn tab_length(rest: f32, open: f32, strip: f32, rest_length: f32) -> f32 {
    lerp(rest, open, strip).max(rest_length)
}

/// El largo del tab abierto mientras se cambia de paso: del que tenía al empezar al del paso
/// nuevo, con el progreso `progress` (0..1) del cambio.
pub(crate) fn switch_length(from_length: f32, target: f32, progress: f32) -> f32 {
    let t = segment(progress, PAGE_LENGTH_START, PAGE_LENGTH_SPAN);
    lerp(from_length, target, ease_page(t))
}

/// Cuánto entró la ficha `index` de `count` de un paso nuevo (0..1) con el cambio de paso en
/// `progress`; 1 si no se está cambiando de paso. Entran en cascada, tras salir las viejas.
pub(crate) fn page_in(progress: Option<f32>, index: usize, count: usize) -> f32 {
    let Some(p) = progress else {
        return 1.0;
    };
    let room = (1.0 - PAGE_IN_START - PAGE_IN_SPAN) / count.saturating_sub(1).max(1) as f32;
    let start = PAGE_IN_START + index as f32 * PAGE_IN_STAGGER.min(room);
    ease_page(segment(p, start, PAGE_IN_SPAN))
}

/// Cuánto salieron las fichas del paso que se deja (0..1) con el cambio en `progress`.
pub(crate) fn page_out(progress: f32) -> f32 {
    ease_page(segment(progress, 0.0, PAGE_OUT_END))
}

/// El grosor de la franja de un tab arriba, sin vistazos ni panel (`peek`: 0): la de reposo con el
/// aplastón de acoplado (`rest`), fundida con el notch (`fused`: lo que cuelga bajo él y cuánto
/// está en reposo) y con lo que crece la tira (`extra`).
pub(crate) fn horizontal_band(rest: f32, peek: f32, fused: Option<(f32, f32)>, extra: f32) -> f32 {
    let mut band = lerp(rest, TAB_THICK, peek);
    if let Some((below, fused_rest)) = fused {
        band = lerp(band, below, fused_rest);
    }
    band + extra
}

/// Dónde cae el centro del tab de `length` (`Pill::place_along`): dentro del área, sin tapar la
/// cámara; fundido con ella, centrado y crece pareja hacia los dos lados.
pub(crate) fn place_along(edge: Edge, area: &Rect, along: f32, length: f32, fused: bool, notch: Option<&Rect>) -> f32 {
    let along = geometry::clamp_along(edge, area, along, length);
    if fused {
        return along;
    }
    let along = geometry::clear_of_notch(edge, along, length, notch);
    geometry::clamp_along(edge, area, along, length)
}

/// Lo que necesita `mark_point`.
pub(crate) struct MarkIn {
    pub strip: Strip,
    pub edge: Edge,
    pub work: Rect,
    /// El rectángulo y el centro a lo largo del tab, tal como se ven.
    pub rect: Rect,
    pub along: f32,
    pub thick: f32,
    /// Dónde empieza el tab de largo `length` (sin lo que lo ensancha: vistazos, bandeja, uso).
    pub start: f32,
    pub length: f32,
    /// En reposo, donde le toca a la cara en el orden elegido del notch cerrado.
    pub rest_along: Option<f32>,
    /// La tira (0..1), hasta dónde llega la franja para el cursor y el notch abierto (0..1).
    pub open: f32,
    pub band_reach: f32,
    pub morph: f32,
    /// Fundida con el notch: el lugar de la cara en su ala y cuánto está en reposo.
    pub fused: Option<((f32, f32), f32)>,
}

/// El centro de la cara (`Pill::mark_center` sobre un tab): en reposo, al medio del tab o donde le
/// toca; con la tira abierta, al principio (a la altura de la primera fila con la tira grande);
/// con el notch abierto, a la izquierda de la franja del panel, y fundida y en reposo, en su ala.
pub(crate) fn mark_point(m: &MarkIn) -> (f32, f32) {
    let along = m.rest_along.unwrap_or(m.along);
    let along = lerp(along, m.strip.mark_slot(m.start, m.length), m.open);
    let depth = m.strip.mark_depth(m.thick.min(m.band_reach) / 2.0, m.thick, m.open);
    let resting = m.edge.point(&m.work, along, depth);
    let band = band_point(m);
    let morph = m.morph.clamp(0.0, 1.0);
    let mark = (lerp(resting.0, band.0, morph), lerp(resting.1, band.1, morph));
    match m.fused {
        Some((wing, rest)) => (lerp(mark.0, wing.0, rest), lerp(mark.1, wing.1, rest)),
        None => mark,
    }
}

/// Con el notch abierto la cara va a la izquierda de la franja de arriba del panel (el hueco
/// `MARK_GAP`), o a la derecha si descansa ahí.
fn band_point(m: &MarkIn) -> (f32, f32) {
    let band_x = if m.strip.face_right { m.rect.right() - MARK_GAP / 2.0 } else { m.rect.x + MARK_GAP / 2.0 };
    (band_x, m.rect.y + m.rect.h.min(TAB_THICK) / 2.0)
}

/// A lo largo, dónde queda la cara con la tira abierta del todo: al principio de la tira o, con el
/// notch abierto, en la franja del panel (`Pill::mark_slot_along`: `mark_point` sin el reposo).
pub(crate) fn mark_slot_along(m: &MarkIn) -> f32 {
    let slot = m.edge.point(&m.work, m.strip.mark_slot(m.start, m.length), m.thick.min(m.band_reach) / 2.0);
    let morph = m.morph.clamp(0.0, 1.0);
    let band = band_point(m);
    m.edge.along_of((lerp(slot.0, band.0, morph), lerp(slot.1, band.1, morph)))
}

/// Lo que cambia en el instante que se quiere ver (`frames.rs`): una tira sola, sin vistazos,
/// paneles ni nada colgando.
#[cfg(test)]
pub(crate) struct Moment {
    pub strip: Strip,
    pub work: Rect,
    /// El área de trabajo del monitor y el notch de la cámara si la pill va fundida con él.
    pub notch: Option<Rect>,
    /// Dónde está acoplada a lo largo del borde.
    pub home_along: f32,
    /// El progreso de la tira (0 cerrada, 1 abierta).
    pub open: f32,
    /// Las fichas que se ven y, si se está cambiando de paso, `(progreso, largo al empezar)`.
    pub count: usize,
    pub switch: Option<(f32, f32)>,
}

/// La pill en ese instante.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct Shot {
    /// El rectángulo del tab (como `PillShape::Tab`) y de la piel (fundida, hasta la orilla).
    pub rect: Rect,
    pub skin: Rect,
    pub along: f32,
    pub length: f32,
    pub thick: f32,
    pub face: (f32, f32),
    pub face_col: Option<Rect>,
    pub first: f32,
    pub tiles: Vec<StripTile>,
}

/// Compone la pill con las mismas funciones que `Pill::shape`, `mark_center`, `strip_first` y
/// `strip_tile`. Solo la tira grande y sin lo que ensancha el tab.
#[cfg(test)]
pub(crate) fn shoot(i: &Moment) -> Shot {
    let strip = i.strip;
    let edge = strip.edge.expect("la tira va acoplada");
    // Fundida con el notch, el área de la pill empieza bajo él (`Pill::sync_work`).
    let work = match &i.notch {
        Some(notch) => geometry::below_notch(&i.work, notch),
        None => i.work,
    };
    // El tab en reposo (`rest_dims`, `rest_length`): el de siempre; fundido, la cámara y un ala a
    // cada lado.
    let rest_length = match &i.notch {
        Some(notch) => geometry::fused_length(notch, TAB_LENGTH / 2.0),
        None => TAB_LENGTH,
    };
    let open_length = match i.switch {
        Some((progress, from)) => switch_length(from, strip.open_target(), progress),
        None => strip.open_target(),
    };
    let length = tab_length(TAB_LENGTH, open_length, i.open, rest_length);
    let fused_rest = 1.0 - i.open.clamp(0.0, 1.0);
    let extra = strip.extra(i.open, false, 0.0);
    let thick = if edge.is_vertical() {
        TAB_THICK + extra
    } else {
        horizontal_band(TAB_THICK, 0.0, i.notch.map(|_| (0.0, fused_rest)), extra)
    };
    let along = place_along(edge, &work, i.home_along, length, i.notch.is_some(), None);
    let rect = edge.tab_rect(&work, along, length, thick);
    let skin = match &i.notch {
        Some(notch) => geometry::under_notch(&rect, notch),
        None => rect,
    };
    let start = along - length / 2.0;
    let wing = i.notch.map(|notch| {
        let right = geometry::right_wing(&notch, notch.h, MARK_SIZE);
        let at = if strip.face_right { right } else { (2.0 * notch.center().0 - right.0, right.1) };
        (at, fused_rest)
    });
    let mark = MarkIn {
        strip,
        edge,
        work,
        rect,
        along,
        thick,
        start,
        length,
        rest_along: None,
        open: i.open.clamp(0.0, 1.0),
        band_reach: TAB_THICK + extra,
        morph: 0.0,
        fused: wing,
    };
    let face = mark_point(&mark);
    let first = if strip.face_right {
        strip.first_from_end(start + length)
    } else {
        strip.first_after_mark(mark_slot_along(&mark))
    };
    let tiles = (0..i.count)
        .map(|index| {
            let (cell_start, width, _) = strip.cell(index, i.count);
            let u = strip.tool_along(first, cell_start, width, i.open);
            strip.tile(&work, index, i.count, thick, u, i.open)
        })
        .collect();
    let face_col = strip.face_column(face, thick, i.open);
    Shot { rect, skin, along, length, thick, face, face_col, first, tiles }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TAB_RADIUS;
    use crate::BIG_RADIUS;

    #[test]
    fn rows_are_as_even_as_possible_and_keep_the_order() {
        let cells: Vec<(usize, usize)> = (0..13).map(|index| big_cell(index, 13)).collect();
        assert_eq!(cells.iter().filter(|(row, _)| *row == 0).count(), 7);
        assert_eq!(cells.iter().filter(|(row, _)| *row == 1).count(), 6);
        assert_eq!(cells[0], (0, 0));
        assert_eq!(cells[6], (0, 6));
        assert_eq!(cells[7], (1, 0));
        assert_eq!(cells[12], (1, 5));
        // Par: mitad y mitad; una sola ficha: una fila.
        assert_eq!((big_cell(3, 6), big_cell(2, 6)), ((1, 0), (0, 2)));
        assert_eq!(big_cell(0, 1), (0, 0));
    }

    fn cells(n: usize, cols: usize) -> Vec<(f32, f32)> {
        big_row_cells(n, cols, BIG_TILE_W, BIG_GAP)
    }

    /// Cada fila termina justo donde termina el largo de la tira.
    fn assert_fills(row: &[(f32, f32)], cols: usize) {
        let length = cols as f32 * (BIG_TILE_W + BIG_GAP) - BIG_GAP;
        let (start, width) = row[row.len() - 1];
        assert!((start + width - length).abs() < 0.01, "{start} + {width} != {length}");
        assert_eq!(row[0].0, 0.0);
        for pair in row.windows(2) {
            assert!((pair[1].0 - (pair[0].0 + pair[0].1 + BIG_GAP)).abs() < 0.01);
        }
    }

    #[test]
    fn a_full_row_keeps_one_cell_per_tile() {
        // 12 → 6 + 6 en 6 columnas: nada cambia.
        let row = cells(6, 6);
        assert!(row.iter().all(|&(_, width)| width == BIG_TILE_W));
        assert_eq!(row[2].0, 2.0 * (BIG_TILE_W + BIG_GAP));
        assert_fills(&row, 6);
    }

    #[test]
    fn with_one_cell_missing_the_last_tile_takes_two() {
        // 13 → 7 + 6 en 7 columnas: la segunda fila termina con «Más» doble.
        assert_eq!(cells(7, 7).iter().filter(|(_, w)| *w != BIG_TILE_W).count(), 0);
        let row = cells(6, 7);
        assert!(row[..5].iter().all(|&(_, width)| width == BIG_TILE_W));
        assert_eq!(row[5].1, 2.0 * BIG_TILE_W + BIG_GAP);
        assert_fills(&row, 7);
    }

    #[test]
    fn a_short_page_spreads_its_tiles_over_the_whole_length() {
        // 6 en un largo de 7 columnas (3 + 3): cada ficha ~7/3 de celda.
        let row = cells(3, 7);
        let width = row[0].1;
        assert!(row.iter().all(|&(_, w)| (w - width).abs() < 0.01));
        assert!((width / (BIG_TILE_W + BIG_GAP) - 7.0 / 3.0).abs() < 0.05, "{width}");
        assert_fills(&row, 7);
        // Una sola ficha llena todo.
        assert_fills(&cells(1, 7), 7);
        assert!(cells(0, 7).is_empty());
    }

    #[test]
    fn side_rows_share_the_whole_length_evenly() {
        // Una página llena: una celda por fila.
        let full = big_even_cells(7, 7, BIG_TILE_H, BIG_GAP);
        assert!(full.iter().all(|&(_, h)| (h - BIG_TILE_H).abs() < 0.01));
        // 3 filas (6 fichas) en un largo de 7: cada una ~7/3 de celda de alto.
        let rows = big_even_cells(3, 7, BIG_TILE_H, BIG_GAP);
        let length = 7.0 * (BIG_TILE_H + BIG_GAP) - BIG_GAP;
        assert!(rows.iter().all(|&(_, h)| (h - rows[0].1).abs() < 0.01));
        assert!(((rows[0].1 + BIG_GAP) / (BIG_TILE_H + BIG_GAP) - 7.0 / 3.0).abs() < 0.01, "{}", rows[0].1);
        let (start, height) = rows[2];
        assert!((start + height - length).abs() < 0.01);
        assert_eq!(rows[0].0, 0.0);
        for pair in rows.windows(2) {
            assert!((pair[1].0 - (pair[0].0 + pair[0].1 + BIG_GAP)).abs() < 0.01);
        }
        assert!(big_even_cells(0, 7, BIG_TILE_H, BIG_GAP).is_empty());
    }

    #[test]
    fn the_band_holds_both_rows_and_the_longest_name_fits() {
        assert_eq!(BIG_BAND, 140.0);
        // La piel y la ficha son concéntricas: 22 = 14 + 8.
        assert_eq!(TAB_RADIUS, BIG_RADIUS + BIG_PAD);
        assert!(BIG_BAND > TAB_THICK);
        // Una ficha entra entera en su fila y el nombre y el ícono caben en ella.
        assert!(BIG_BAND >= Strip::row_top(1) + BIG_TILE_H + BIG_PAD);
        assert!(BIG_LABEL_Y + BIG_LABEL_H <= BIG_TILE_H);
        // «Portapapeles» a 11 px medium mide 70,9 px (CoreText); la ficha le
        // deja 74.
        assert!(BIG_TILE_W - 4.0 > 70.9);
        // La piel nunca queda más alta que la franja: las fichas se reparten en
        // lo que hay.
        assert_eq!(strip_k_of(40.0, BIG_BAND), 40.0 / BIG_BAND);
        assert_eq!(strip_k_of(500.0, BIG_BAND), 1.0);
        // En un costado: dos columnas de 78 con su margen.
        assert_eq!(BIG_SIDE_BAND, 176.0);
        assert_eq!(strip_k_of(40.0, BIG_SIDE_BAND), 40.0 / BIG_SIDE_BAND);
    }
}

/// Invariantes de la tira recorriendo la apertura, con la cara a cada lado, arriba (suelta y
/// fundida con el notch) y en los dos costados. Son los que habrían atrapado la cara en la
/// esquina, la tira fuera de la piel y el tab que se achica al abrirse.
#[cfg(test)]
mod invariants {
    use super::*;

    /// (nombre, borde, fundida)
    const SITES: [(&str, Edge, bool); 4] = [
        ("arriba suelta", Edge::Top, false),
        ("arriba fundida", Edge::Top, true),
        ("izquierda", Edge::Left, false),
        ("derecha", Edge::Right, false),
    ];

    fn work(edge: Edge) -> Rect {
        if edge.is_vertical() { Rect::new(0., 0., 300., 560.) } else { Rect::new(0., 0., 660., 170.) }
    }

    fn moment(edge: Edge, fused: bool, face_right: bool, count: usize, open: f32) -> Moment {
        let work = work(edge);
        Moment {
            strip: Strip { large: true, edge: Some(edge), pages: 13, face_right },
            work,
            notch: fused.then(|| Rect::new(work.w / 2. - 95., 0., 190., 32.)),
            home_along: if edge.is_vertical() { work.h / 2. } else { work.w / 2. },
            open,
            count,
            switch: None,
        }
    }

    /// La apertura de 0 a 1 en pasos de 0,05.
    fn opens() -> impl Iterator<Item = f32> {
        (0..=20).map(|i| i as f32 / 20.0)
    }

    fn inside(inner: &Rect, outer: &Rect, margin: f32) -> bool {
        const EPS: f32 = 0.01;
        inner.x >= outer.x + margin - EPS
            && inner.y >= outer.y + margin - EPS
            && inner.right() <= outer.right() - margin + EPS
            && inner.bottom() <= outer.bottom() - margin + EPS
    }

    fn cases() -> Vec<(String, Moment)> {
        let mut out = Vec::new();
        for (name, edge, fused) in SITES {
            for face_right in [false, true] {
                for count in [13, 12, 4] {
                    for open in opens() {
                        out.push((format!("{name}, cara a la {}, {count} fichas, open {open:.2}", if face_right { "derecha" } else { "izquierda" }), moment(edge, fused, face_right, count, open)));
                    }
                }
            }
        }
        out
    }

    /// Fichas dentro de la piel durante toda la apertura y, abierta del todo, con el margen entero.
    /// La tira parte del lugar final de la marca en el tab de este cuadro (`Pill::strip_first`),
    /// no de la cara mientras viaja: así las fichas crecen desde su sitio dentro de la piel.
    #[test]
    fn toda_ficha_visible_queda_dentro_de_la_piel() {
        for (name, m) in cases() {
            if m.open < 0.1 {
                continue;
            }
            let shot = shoot(&m);
            // La piel fundida sube hasta la orilla: las fichas están bajo el notch.
            for (index, tile) in shot.tiles.iter().enumerate() {
                assert!(inside(&tile.rect(), &shot.skin, 0.0), "{name}: la ficha {index} {:?} se sale de la piel {:?}", tile.rect(), shot.skin);
            }
            let col = shot.face_col.expect("tira grande");
            assert!(inside(&col, &shot.skin, 0.0), "{name}: la columna de la cara {col:?} se sale de la piel {:?}", shot.skin);
            if m.open >= 1.0 {
                for (index, tile) in shot.tiles.iter().enumerate() {
                    assert!(inside(&tile.rect(), &shot.skin, BIG_PAD), "{name}: la ficha {index} {:?} deja menos de {BIG_PAD} px a la piel {:?}", tile.rect(), shot.skin);
                }
            }
        }
    }

    #[test]
    fn las_ultimas_fichas_no_se_salen_de_la_piel_al_abrirse() {
        // Todas las aperturas, desde el primer cuadro visible, en los cuatro sitios y con la cara a cada lado.
        // Con el rebote del resorte la apertura pasa de 1 (hasta ~1,05).
        let overshoot = SITES.iter().flat_map(|&(name, edge, fused)| [false, true].map(move |face_right| (name, moment(edge, fused, face_right, 13, 1.05))));
        for (name, m) in cases().into_iter().chain(overshoot.map(|(name, m)| (format!("{name} con rebote"), m))) {
            if m.open <= 0.0 {
                continue;
            }
            let shot = shoot(&m);
            for (index, tile) in shot.tiles.iter().enumerate() {
                assert!(inside(&tile.rect(), &shot.skin, 0.0), "{name}: la ficha {index} {:?} se sale de la piel {:?}", tile.rect(), shot.skin);
            }
        }
    }

    #[test]
    fn el_largo_y_el_grosor_de_la_piel_no_bajan_al_abrirse() {
        for (name, edge, fused) in SITES {
            for face_right in [false, true] {
                let mut last: Option<(f32, f32, f32)> = None;
                for open in opens() {
                    let shot = shoot(&moment(edge, fused, face_right, 13, open));
                    // La profundidad hasta el borde de la pantalla: crece sin bajar nunca.
                    let depth = if edge.is_vertical() { shot.skin.w } else { shot.skin.bottom() };
                    if let Some((length, thick, depth_before)) = last {
                        assert!(shot.length >= length - 0.01, "{name} (cara derecha: {face_right}): el largo baja a {} desde {length} en open {open}", shot.length);
                        assert!(shot.thick >= thick - 0.01, "{name} (cara derecha: {face_right}): el grosor baja a {} desde {thick} en open {open}", shot.thick);
                        assert!(depth >= depth_before - 0.01, "{name} (cara derecha: {face_right}): la piel baja a {depth} desde {depth_before} en open {open}");
                    }
                    last = Some((shot.length, shot.thick, depth));
                }
            }
        }
    }

    #[test]
    fn la_cara_no_cambia_de_lado_al_abrirse() {
        for (name, edge, fused) in SITES {
            for face_right in [false, true] {
                // A lo largo del tab: la cara a la izquierda (o arriba) del centro, o a la derecha (o abajo).
                let mut side: Option<f32> = None;
                for open in opens() {
                    let shot = shoot(&moment(edge, fused, face_right, 13, open));
                    let offset = edge.along_of(shot.face) - shot.along;
                    if offset.abs() < 1.0 {
                        continue;
                    }
                    match side {
                        None => side = Some(offset.signum()),
                        Some(first) => assert_eq!(first, offset.signum(), "{name} (cara derecha: {face_right}): la cara cruza el centro en open {open} (offset {offset})"),
                    }
                }
                // Y el lado es el que se pidió (en un costado, la cara arriba o abajo del tab).
                if !edge.is_vertical() {
                    let expected = if face_right { 1.0 } else { -1.0 };
                    assert_eq!(side, Some(expected), "{name}: la cara no está del lado pedido");
                }
            }
        }
    }

    #[test]
    fn las_fichas_de_una_fila_llenan_el_ancho_entre_el_borde_y_la_columna_de_la_cara() {
        for (name, edge, fused) in SITES {
            for face_right in [false, true] {
                let shot = shoot(&moment(edge, fused, face_right, 13, 1.0));
                let along = |r: &Rect| if edge.is_vertical() { (r.y, r.bottom()) } else { (r.x, r.right()) };
                let (skin_lo, skin_hi) = along(&shot.skin);
                let col = along(&shot.face_col.expect("tira grande"));
                let (low, high) = shot.tiles.iter().map(|t| along(&t.rect())).fold((f32::MAX, f32::MIN), |(lo, hi), (a, b)| (lo.min(a), hi.max(b)));
                let (want_low, want_high) = if face_right { (skin_lo + BIG_PAD, col.0 - BIG_GAP) } else { (col.1 + BIG_GAP, skin_hi - BIG_PAD) };
                assert!((low - want_low).abs() < 0.6, "{name} (cara derecha: {face_right}): las fichas empiezan en {low}, no en {want_low}");
                assert!((high - want_high).abs() < 0.6, "{name} (cara derecha: {face_right}): las fichas terminan en {high}, no en {want_high}");
            }
        }
    }

    #[test]
    fn la_cara_queda_centrada_en_su_columna_de_alto_completo() {
        for (name, edge, fused) in SITES {
            for face_right in [false, true] {
                let shot = shoot(&moment(edge, fused, face_right, 13, 1.0));
                let col = shot.face_col.expect("tira grande");
                // El centro de la cara es el de la columna.
                assert!((shot.face.0 - col.center().0).abs() < 0.01 && (shot.face.1 - col.center().1).abs() < 0.01, "{name}: la cara {:?} no está al centro de su columna {col:?}", shot.face);
                // El bloque de filas (o columnas): de la primera ficha a la última, a lo ancho de la franja.
                let (mut top, mut bottom, mut left, mut right) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
                for t in &shot.tiles {
                    let r = t.rect();
                    (top, bottom, left, right) = (top.min(r.y), bottom.max(r.bottom()), left.min(r.x), right.max(r.right()));
                }
                if edge.is_vertical() {
                    // En un costado la columna ocupa el ancho de las dos columnas, con cara centrada.
                    assert!((col.x - left).abs() < 0.6 && (col.right() - right).abs() < 0.6, "{name}: la fila de la cara {col:?} no ocupa el ancho de las dos columnas ({left}..{right})");
                    assert!((shot.face.0 - (left + right) / 2.0).abs() < 0.6, "{name}: la cara no está centrada en el ancho");
                } else {
                    // Arriba la columna tiene el alto de las dos filas y la cara está al centro vertical.
                    assert!((col.y - top).abs() < 0.6 && (col.bottom() - bottom).abs() < 0.6, "{name}: la columna {col:?} no ocupa el alto de las dos filas ({top}..{bottom})");
                    assert!((shot.face.1 - (top + bottom) / 2.0).abs() < 0.6, "{name}: la cara {} no está al centro vertical {}", shot.face.1, (top + bottom) / 2.0);
                }
                // Cabe en la piel con el margen de 8.
                assert!(inside(&col, &shot.skin, BIG_PAD), "{name}: la columna {col:?} deja menos de {BIG_PAD} px a la piel {:?}", shot.skin);
            }
        }
    }
}
