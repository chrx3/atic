//! La geometría de las pantallas de un equipo: dónde está su borde hacia el
//! otro, por dónde entra el cursor y dónde se lo devuelve.
//!
//! Las coordenadas son las del cursor del sistema: en macOS, las globales de
//! `CGEvent` (origen arriba a la izquierda de la pantalla principal); en
//! Windows, las del escritorio virtual en píxeles físicos. En los dos, `y`
//! crece hacia abajo y hay pantallas con coordenadas negativas.
//!
//! El punto del borde viaja como fracción (`along`, de 0 a 1) del largo total
//! de ese lado: el cursor sale por la mitad del borde derecho del PC y entra
//! por la mitad del borde izquierdo del Mac, aunque las pantallas no midan lo
//! mismo.

use serde::{Deserialize, Serialize};

/// De qué lado de este equipo está el otro.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn opposite(self) -> Self {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }

    /// Cuánto empuja un movimiento hacia fuera por este lado (negativo: hacia dentro).
    pub fn outward(self, dx: f64, dy: f64) -> f64 {
        match self {
            Side::Left => -dx,
            Side::Right => dx,
            Side::Top => -dy,
            Side::Bottom => dy,
        }
    }

    /// Los lados izquierdo y derecho se recorren de arriba abajo (`y`).
    fn vertical_edge(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "left" | "izquierda" | "izq" => Some(Side::Left),
            "right" | "derecha" | "der" => Some(Side::Right),
            "top" | "up" | "arriba" => Some(Side::Top),
            "bottom" | "down" | "abajo" => Some(Side::Bottom),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn right(&self) -> f64 {
        self.x + self.w - 1.0
    }

    fn bottom(&self) -> f64 {
        self.y + self.h - 1.0
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn clamp(&self, x: f64, y: f64) -> (f64, f64) {
        (x.clamp(self.x, self.right()), y.clamp(self.y, self.bottom()))
    }

    /// El tramo del borde (`desde`, `hasta`) por el eje que recorre ese lado.
    fn span(&self, side: Side) -> (f64, f64) {
        if side.vertical_edge() {
            (self.y, self.bottom())
        } else {
            (self.x, self.right())
        }
    }

    /// La coordenada del borde de ese lado (la `x` de la izquierda o la derecha, la `y` de arriba o abajo).
    fn edge(&self, side: Side) -> f64 {
        match side {
            Side::Left => self.x,
            Side::Right => self.right(),
            Side::Top => self.y,
            Side::Bottom => self.bottom(),
        }
    }
}

/// Las pantallas activas de un equipo.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screens(pub Vec<Rect>);

impl Screens {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// El rectángulo que las envuelve a todas.
    pub fn bounds(&self) -> Option<Rect> {
        let first = self.0.first()?;
        let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.right(), first.bottom());
        for r in &self.0[1..] {
            x0 = x0.min(r.x);
            y0 = y0.min(r.y);
            x1 = x1.max(r.right());
            y1 = y1.max(r.bottom());
        }
        Some(Rect { x: x0, y: y0, w: x1 - x0 + 1.0, h: y1 - y0 + 1.0 })
    }

    /// La pantalla donde está el punto, o la más cercana.
    fn display_near(&self, x: f64, y: f64) -> Option<&Rect> {
        self.0.iter().find(|r| r.contains(x, y)).or_else(|| {
            self.0.iter().min_by(|a, b| {
                let da = dist2(a.clamp(x, y), (x, y));
                let db = dist2(b.clamp(x, y), (x, y));
                da.total_cmp(&db)
            })
        })
    }

    /// El punto más cercano dentro de alguna pantalla: fuera de todas, el cursor se pierde.
    pub fn clamp(&self, x: f64, y: f64) -> (f64, f64) {
        match self.display_near(x, y) {
            Some(r) => r.clamp(x, y),
            None => (x, y),
        }
    }

    /// Si el punto está en el borde `side` de su pantalla y del otro lado no
    /// hay otra pantalla de este equipo, a qué fracción del largo de ese lado.
    pub fn at_edge(&self, side: Side, x: f64, y: f64) -> Option<f64> {
        let r = self.display_near(x, y)?;
        let (cx, cy) = r.clamp(x, y);
        let on_border = match side {
            Side::Left | Side::Top => (if side.vertical_edge() { cx } else { cy }) <= r.edge(side) + 0.5,
            Side::Right | Side::Bottom => (if side.vertical_edge() { cx } else { cy }) >= r.edge(side) - 0.5,
        };
        if !on_border {
            return None;
        }
        // Un poco más allá del borde: si cae en otra pantalla, el cursor sigue en este equipo.
        let (bx, by) = match side {
            Side::Left => (cx - 1.5, cy),
            Side::Right => (cx + 1.5, cy),
            Side::Top => (cx, cy - 1.5),
            Side::Bottom => (cx, cy + 1.5),
        };
        if self.0.iter().any(|o| o.contains(bx, by)) {
            return None;
        }
        Some(self.along(side, cx, cy))
    }

    /// La fracción del punto a lo largo del lado `side` del conjunto.
    fn along(&self, side: Side, x: f64, y: f64) -> f64 {
        let Some(b) = self.bounds() else { return 0.5 };
        let (lo, hi) = b.span(side);
        let c = if side.vertical_edge() { y } else { x };
        if hi <= lo {
            return 0.5;
        }
        ((c - lo) / (hi - lo)).clamp(0.0, 1.0)
    }

    /// Dónde aparece el cursor que entra por `side` a `along` de su largo: en
    /// el borde expuesto de la pantalla que está a esa altura (o la más cercana).
    pub fn entry(&self, side: Side, along: f64) -> Option<(f64, f64)> {
        let b = self.bounds()?;
        let (lo, hi) = b.span(side);
        let c = lo + along.clamp(0.0, 1.0) * (hi - lo);
        // Las pantallas cuyo tramo cubre `c`; de ellas, la que está más hacia fuera.
        let outermost = |a: &&Rect, z: &&Rect| match side {
            Side::Left | Side::Top => z.edge(side).total_cmp(&a.edge(side)),
            Side::Right | Side::Bottom => a.edge(side).total_cmp(&z.edge(side)),
        };
        let covering = self.0.iter().filter(|r| {
            let (a, z) = r.span(side);
            c >= a && c <= z
        });
        let r = match covering.max_by(outermost) {
            Some(r) => r,
            None => self.0.iter().min_by(|a, z| span_dist(a.span(side), c).total_cmp(&span_dist(z.span(side), c)))?,
        };
        let (a, z) = r.span(side);
        let c = c.clamp(a, z);
        Some(if side.vertical_edge() { (r.edge(side), c) } else { (c, r.edge(side)) })
    }

    /// El punto de entrada movido `by` píxeles hacia dentro de su pantalla:
    /// donde se deja el cursor al devolverlo, para que no vuelva a cruzar solo.
    pub fn inward(&self, side: Side, along: f64, by: f64) -> Option<(f64, f64)> {
        let (x, y) = self.entry(side, along)?;
        let (x, y) = match side {
            Side::Left => (x + by, y),
            Side::Right => (x - by, y),
            Side::Top => (x, y + by),
            Side::Bottom => (x, y - by),
        };
        Some(self.clamp(x, y))
    }

    /// Franjas de `thick` píxeles por dentro del borde `side` de cada pantalla
    /// que da hacia fuera (sin otra pantalla pegada de ese lado): donde un
    /// arrastre puede llegar al otro equipo. Se mira el centro de cada borde.
    pub fn exposed_strips(&self, side: Side, thick: f64) -> Vec<Rect> {
        self.0
            .iter()
            .filter(|r| {
                let (a, z) = r.span(side);
                let mid = (a + z) / 2.0;
                let (x, y) = if side.vertical_edge() { (r.edge(side), mid) } else { (mid, r.edge(side)) };
                self.at_edge(side, x, y).is_some()
            })
            .map(|r| match side {
                Side::Left => Rect { x: r.x, y: r.y, w: thick, h: r.h },
                Side::Right => Rect { x: r.x + r.w - thick, y: r.y, w: thick, h: r.h },
                Side::Top => Rect { x: r.x, y: r.y, w: r.w, h: thick },
                Side::Bottom => Rect { x: r.x, y: r.y + r.h - thick, w: r.w, h: thick },
            })
            .collect()
    }
}

fn dist2(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)
}

fn span_dist((a, z): (f64, f64), c: f64) -> f64 {
    if c < a {
        a - c
    } else if c > z {
        c - z
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Layout libre (Fase 2): varios equipos con posición, tamaño y rotación.
//
// A diferencia del modelo viejo (un `Side` y un `along`), acá cada dispositivo
// es un rectángulo en un plano común, en unidades lógicas ya normalizadas por
// DPI. `x` crece a la derecha e `y` hacia abajo, como en el resto de este
// archivo. Las aristas se derivan por par y el cruce del cursor se limita a la
// franja en que dos pantallas se solapan.
// ---------------------------------------------------------------------------

/// Un dispositivo (equipo o pantalla) en el lienzo, con su rectángulo y cuánto
/// está rotado su contenido.
///
/// `x`, `y`, `w` y `h` describen el rectángulo **tal como se ve en el lienzo**
/// (ya girado). `rot` es la rotación en sentido horario del contenido respecto
/// de su orientación nativa (0: sin girar; 90 o 270: apaisado; 180: patas
/// arriba). Un teléfono en vertical tiene `w < h` y `rot = 0`; al girarlo 90° en
/// sentido horario su rectángulo queda `w > h` y `rot = 90`.
/// [`DeviceRect::rotated_size`] devuelve el tamaño nativo para convertir
/// coordenadas al sistema del dispositivo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceRect {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// 0, 90, 180 o 270 (sentido horario, con `y` hacia abajo).
    #[serde(default)]
    pub rot: u16,
}

impl DeviceRect {
    /// El tamaño nativo del dispositivo: `w` y `h` intercambiados si está en
    /// apaisado (rot 90 o 270).
    pub fn rotated_size(&self) -> (f64, f64) {
        if self.rot % 180 == 90 {
            (self.h, self.w)
        } else {
            (self.w, self.h)
        }
    }

    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn cx(&self) -> f64 {
        self.x + self.w / 2.0
    }

    fn cy(&self) -> f64 {
        self.y + self.h / 2.0
    }

    /// La coordenada del borde de ese lado (la `x` de izquierda o derecha, la
    /// `y` de arriba o abajo).
    fn edge(&self, side: Side) -> f64 {
        match side {
            Side::Left => self.x,
            Side::Right => self.right(),
            Side::Top => self.y,
            Side::Bottom => self.bottom(),
        }
    }

    /// El tramo del borde por el eje paralelo a ese lado: los lados verticales
    /// se recorren en `y`, los horizontales en `x`.
    fn span(&self, side: Side) -> (f64, f64) {
        if matches!(side, Side::Left | Side::Right) {
            (self.y, self.bottom())
        } else {
            (self.x, self.right())
        }
    }

    /// El largo del borde de ese lado (la altura para los verticales, el ancho
    /// para los horizontales).
    fn length(&self, side: Side) -> f64 {
        if matches!(side, Side::Left | Side::Right) {
            self.h
        } else {
            self.w
        }
    }
}

/// El documento `layout3`: dónde está cada dispositivo y cuándo cambió.
///
/// Se guarda en `share.json` junto al `sides` viejo (que se conserva). Un
/// documento de antes no trae estos campos, por eso `rev` y `devices` llevan
/// [`serde(default)`](serde).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout3 {
    /// Cuándo se eligió este orden (milisegundos desde 1970; 0 si no se sabe).
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub devices: Vec<DeviceRect>,
}

/// Una arista entre dos dispositivos: por qué franja del borde `side` de `from`
/// se cruza hacia `to`. `lo`/`hi` son la franja (fracción 0..1 del lado) en el
/// origen; `to_lo`/`to_hi`, la franja en el destino. `gap` es el hueco entre
/// los bordes enfrentados (0 si están pegados).
#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: String,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub to: String,
    pub to_lo: f64,
    pub to_hi: f64,
    pub gap: f64,
}

/// Aristas de `layout`: para cada par con un hueco ≤ `tolerance` entre sus
/// bordes enfrentados y solape > 0 en el eje paralelo, una arista por dirección
/// (`A→B` y `B→A`). Sin solape no hay arista.
pub fn edges(layout: &Layout3, tolerance: f64) -> Vec<Edge> {
    let mut out = Vec::new();
    for (i, a) in layout.devices.iter().enumerate() {
        for b in layout.devices.iter().skip(i + 1) {
            push_edges(&mut out, a, b, tolerance);
            push_edges(&mut out, b, a, tolerance);
        }
    }
    out
}

/// Todas las aristas que salen de `from` hacia `to` (una por lado, si se tocan).
fn push_edges(out: &mut Vec<Edge>, from: &DeviceRect, to: &DeviceRect, tolerance: f64) {
    for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
        if let Some(e) = edge_between(from, to, side, tolerance) {
            out.push(e);
        }
    }
}

/// La arista de `from` por `side` hacia `to`, si se tocan. El hueco va de 0 a
/// `tolerance` y el solape en el eje paralelo debe ser estrictamente positivo.
fn edge_between(from: &DeviceRect, to: &DeviceRect, side: Side, tolerance: f64) -> Option<Edge> {
    let to_side = side.opposite();
    // Hueco entre los bordes enfrentados (negativo: se solapan).
    let gap = match side {
        Side::Right => to.edge(Side::Left) - from.edge(Side::Right),
        Side::Left => from.edge(Side::Left) - to.edge(Side::Right),
        Side::Bottom => to.edge(Side::Top) - from.edge(Side::Bottom),
        Side::Top => from.edge(Side::Top) - to.edge(Side::Bottom),
    };
    if gap < 0.0 || gap > tolerance {
        return None;
    }
    // Solape en el eje paralelo, en coordenadas absolutas.
    let (f0, f1) = from.span(side);
    let (t0, t1) = to.span(to_side);
    let lo = f0.max(t0);
    let hi = f1.min(t1);
    if hi <= lo {
        return None;
    }
    let f_len = from.length(side);
    let t_len = to.length(to_side);
    if f_len <= 0.0 || t_len <= 0.0 {
        return None;
    }
    Some(Edge {
        from: from.id.clone(),
        side,
        lo: (lo - f0) / f_len,
        hi: (hi - f0) / f_len,
        to: to.id.clone(),
        to_lo: (lo - t0) / t_len,
        to_hi: (hi - t0) / t_len,
        gap,
    })
}

/// A dónde llega el cursor al cruzar: el dispositivo destino, por qué lado de
/// su rectángulo entra y a qué fracción de ese lado.
#[derive(Clone, Debug, PartialEq)]
pub struct Crossing {
    pub to: String,
    /// Lado del rectángulo del destino por el que entra, en el lienzo. Si el
    /// destino está rotado, [`reorient`] lo pasa a su sistema.
    pub side_in: Side,
    pub along_in: f64,
}

/// Cruza desde `from` por su lado `side` a `along` (fracción 0..1). Si `along`
/// cae en la franja de solape `[lo, hi]` de alguna arista de ese lado, se mapea
/// linealmente a la franja `[to_lo, to_hi]` del destino; fuera del solape no
/// cruza (`None`). Con varias aristas que contienen el punto, gana la de menor
/// hueco.
pub fn cross(edges: &[Edge], from: &str, side: Side, along: f64) -> Option<Crossing> {
    let mut best: Option<&Edge> = None;
    for e in edges {
        if e.from == from && e.side == side && along >= e.lo && along <= e.hi {
            let replace = match best {
                None => true,
                Some(b) => e.gap < b.gap,
            };
            if replace {
                best = Some(e);
            }
        }
    }
    let e = best?;
    if e.hi <= e.lo {
        return None;
    }
    let t = (along - e.lo) / (e.hi - e.lo);
    Some(Crossing {
        to: e.to.clone(),
        side_in: e.side.opposite(),
        along_in: e.to_lo + t * (e.to_hi - e.to_lo),
    })
}

/// Pasa un lado y su fracción del lienzo al sistema del dispositivo, cuando su
/// contenido está rotado `rot` grados en sentido horario (0, 90, 180 o 270,
/// con `y` hacia abajo). Se rota el lado en sentido antihorario por `rot` y la
/// fracción se invierte cuando la rotación invierte el sentido del borde.
pub fn reorient(side: Side, along: f64, rot: u16) -> (Side, f64) {
    let rot = rot % 360;
    let native = rotate_side(side, rot);
    // Al deshacer la rotación, el sentido de `along` queda al revés en: 90° los
    // lados horizontales, 180° todos, 270° los verticales.
    let flip = match rot {
        90 => matches!(side, Side::Top | Side::Bottom),
        180 => true,
        270 => matches!(side, Side::Left | Side::Right),
        _ => false,
    };
    let along = if flip { 1.0 - along } else { along };
    (native, along)
}

/// Rota el lado `side` `ccw` grados en sentido antihorario (en el plano del
/// lienzo, con `y` hacia abajo).
fn rotate_side(side: Side, ccw: u16) -> Side {
    // Orden en sentido horario: Top → Right → Bottom → Left.
    const ORDER: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];
    let idx = ORDER.iter().position(|&s| s == side).unwrap();
    let steps = (ccw / 90) as usize % 4;
    ORDER[(idx + 4 - steps) % 4]
}

/// Rota un movimiento relativo `(dx, dy)` en sentido horario por `rot` grados
/// (0, 90, 180 o 270, con `y` hacia abajo). Sirve para pasar un `Move` del
/// sistema de un equipo al de otro que está girado.
pub fn rotate_delta(dx: i32, dy: i32, rot: u16) -> (i32, i32) {
    match rot % 360 {
        90 => (-dy, dx),
        180 => (-dx, -dy),
        270 => (dy, -dx),
        _ => (dx, dy),
    }
}

/// Una guía de alineación del imán: línea vertical (en `x`) u horizontal (en `y`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Guide {
    V(f64),
    H(f64),
}

/// Lo que devuelve [`snap`]: la posición pegada y las guías activas.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapResult {
    pub pos: (f64, f64),
    pub guides: Vec<Guide>,
}

/// Imán para el lienzo de Ajustes: pega los bordes y centros de `moving` a los
/// de los demás si están a ≤ `threshold`, y devuelve las guías activas. Si la
/// posición (ya pegada) solapa a otro dispositivo, lo empuja al lado libre más
/// cercano para que nunca queden encimados.
pub fn snap(layout: &Layout3, moving: &str, proposed: (f64, f64), threshold: f64) -> SnapResult {
    let Some(me) = layout.devices.iter().find(|d| d.id == moving) else {
        return SnapResult { pos: proposed, guides: Vec::new() };
    };
    let (w, h) = (me.w, me.h);
    // Borde1, borde2 y centro del que se mueve, en la posición propuesta.
    let feats_x = [proposed.0, proposed.0 + w, proposed.0 + w / 2.0];
    let feats_y = [proposed.1, proposed.1 + h, proposed.1 + h / 2.0];
    let others: Vec<&DeviceRect> = layout.devices.iter().filter(|d| d.id != moving).collect();
    // Borde1, borde2 y centro de cada uno de los demás.
    let targets_x: Vec<[f64; 3]> = others.iter().map(|d| [d.x, d.x + d.w, d.x + d.w / 2.0]).collect();
    let targets_y: Vec<[f64; 3]> = others.iter().map(|d| [d.y, d.y + d.h, d.y + d.h / 2.0]).collect();

    let (sx, gx) = snap_axis(feats_x, proposed.0, &targets_x, threshold);
    let (sy, gy) = snap_axis(feats_y, proposed.1, &targets_y, threshold);

    let mut guides: Vec<Guide> = gx.into_iter().map(Guide::V).collect();
    guides.extend(gy.into_iter().map(Guide::H));

    let (x, y) = resolve_overlap(sx, sy, w, h, &others);
    SnapResult { pos: (x, y), guides }
}

/// Alinea un eje. `feats` son [borde1, centro, borde2] del que se mueve;
/// `targets`, los de los demás. Devuelve la posición corregida (la alineación
/// más cercana) y las guías (coordenadas absolutas de las líneas).
fn snap_axis(feats: [f64; 3], proposed: f64, targets: &[[f64; 3]], threshold: f64) -> (f64, Vec<f64>) {
    let mut best = f64::INFINITY;
    let mut pos = proposed;
    let mut guides = Vec::new();
    for t in targets {
        for (i, target) in t.iter().enumerate() {
            for feat in feats {
                let diff = *target - feat;
                let ad = diff.abs();
                if ad <= threshold {
                    // Guía solo al alinear contra un borde del otro (índices 0 y
                    // 1), no contra su centro.
                    if i < 2 {
                        guides.push(*target);
                    }
                    if ad < best {
                        best = ad;
                        pos = proposed + diff;
                    }
                }
            }
        }
    }
    guides.sort_by(|a, b| a.total_cmp(b));
    guides.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    (pos, guides)
}

/// Empuja el rectángulo `(x, y, w, h)` al lado libre más cercano de cada
/// dispositivo con el que se solapa, hasta que no solape a nadie (acotado al
/// número de vecinos + 1 pasadas).
fn resolve_overlap(mut x: f64, mut y: f64, w: f64, h: f64, others: &[&DeviceRect]) -> (f64, f64) {
    for _ in 0..others.len() + 1 {
        let mut best: Option<(f64, f64, f64)> = None; // (empuje, nx, ny)
        for o in others {
            let right = x + w;
            let bottom = y + h;
            let o_right = o.right();
            let o_bottom = o.bottom();
            if right <= o.x || o_right <= x || bottom <= o.y || o_bottom <= y {
                continue;
            }
            let (push, nx, ny) = [
                (right - o.x, o.x - w, y),
                (o_right - x, o_right, y),
                (bottom - o.y, x, o.y - h),
                (o_bottom - y, x, o_bottom),
            ]
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
            let better = match best {
                None => true,
                Some((bp, _, _)) => push < bp,
            };
            if better {
                best = Some((push, nx, ny));
            }
        }
        let Some((_, nx, ny)) = best else { break };
        x = nx;
        y = ny;
    }
    (x, y)
}

/// Construye un [`Layout3`] desde el modelo viejo: el par local-remoto con el
/// `side` de qué lado del local está el remoto. El local queda en su [`Screens`]
/// (su rectángulo envolvente) y el remoto se pone pegado a ese lado, con el
/// mismo tamaño (no se conoce el suyo). Sirve para migrar un `share.json` viejo
/// y para que [`to_side`] lo lea de vuelta.
pub fn from_sides(local: &str, local_screens: &Screens, remote: &str, side: Side) -> Layout3 {
    let r = local_screens
        .bounds()
        .unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
    let local_rect = DeviceRect { id: local.to_string(), x: r.x, y: r.y, w: r.w, h: r.h, rot: 0 };
    let (x, y) = match side {
        Side::Right => (r.x + r.w, r.y),
        Side::Left => (r.x - r.w, r.y),
        Side::Bottom => (r.x, r.y + r.h),
        Side::Top => (r.x, r.y - r.h),
    };
    let remote_rect = DeviceRect { id: remote.to_string(), x, y, w: r.w, h: r.h, rot: 0 };
    Layout3 { rev: 0, devices: vec![local_rect, remote_rect] }
}

/// De qué lado de `local` está `remote` en `layout`, para equipos viejos: se
/// compara el centro de ambos y gana el eje con mayor separación. `None` si
/// falta alguno o están en el mismo punto.
pub fn to_side(layout: &Layout3, local: &str, remote: &str) -> Option<Side> {
    let l = layout.devices.iter().find(|d| d.id == local)?;
    let r = layout.devices.iter().find(|d| d.id == remote)?;
    let dx = r.cx() - l.cx();
    let dy = r.cy() - l.cy();
    if dx == 0.0 && dy == 0.0 {
        return None;
    }
    if dx.abs() >= dy.abs() {
        Some(if dx > 0.0 { Side::Right } else { Side::Left })
    } else {
        Some(if dy > 0.0 { Side::Bottom } else { Side::Top })
    }
}

/// Fusiona dos documentos: manda `theirs` (posición de cada equipo que trae)
/// y se conservan los equipos de `ours` que `theirs` no trae. El `rev` es el
/// mayor de los dos.
pub fn merge_layouts(ours: &Layout3, theirs: &Layout3) -> Layout3 {
    let mut devices = theirs.devices.clone();
    for d in &ours.devices {
        if !devices.iter().any(|e| e.id == d.id) {
            devices.push(d.clone());
        }
    }
    Layout3 { rev: ours.rev.max(theirs.rev), devices }
}

/// [`Layout3`] desde los `Placement` viejos: este equipo en sus `Screens` y
/// cada equipo remoto pegado al lado dicho, como en [`from_sides`].
pub fn from_placements(local: &str, local_screens: &Screens, placements: &[(String, Side)]) -> Layout3 {
    let r = local_screens.bounds().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
    let mut layout = Layout3 { rev: 0, devices: vec![DeviceRect { id: local.to_string(), x: r.x, y: r.y, w: r.w, h: r.h, rot: 0 }] };
    for (remote, side) in placements {
        layout = place_beside(&layout, local, remote, *side, local_screens);
    }
    layout
}

/// Pega `remote` al lado `side` de `local`, centrado en ese lado. Si el
/// documento no trae a `local`, lo crea desde `local_screens` (como
/// [`from_sides`]); si ya trae a `remote`, conserva su tamaño. El `rev` no
/// cambia: quien llama lo ajusta.
pub fn place_beside(layout: &Layout3, local: &str, remote: &str, side: Side, local_screens: &Screens) -> Layout3 {
    if !layout.devices.iter().any(|d| d.id == local) {
        return from_sides(local, local_screens, remote, side);
    }
    let local_rect = layout.devices.iter().find(|d| d.id == local).unwrap();
    let (w, h) = layout
        .devices
        .iter()
        .find(|d| d.id == remote)
        .map_or((local_rect.w, local_rect.h), |d| (d.w, d.h));
    let rot = layout.devices.iter().find(|d| d.id == remote).map_or(0, |d| d.rot);
    let (x, y) = match side {
        Side::Right => (local_rect.right(), local_rect.cy() - h / 2.0),
        Side::Left => (local_rect.x - w, local_rect.cy() - h / 2.0),
        Side::Bottom => (local_rect.cx() - w / 2.0, local_rect.bottom()),
        Side::Top => (local_rect.cx() - w / 2.0, local_rect.y - h),
    };
    let rect = DeviceRect { id: remote.to_string(), x, y, w, h, rot };
    let mut devices = layout.devices.clone();
    match devices.iter_mut().find(|d| d.id == remote) {
        Some(existing) => *existing = rect,
        None => devices.push(rect),
    }
    Layout3 { rev: layout.rev, devices }
}

/// Los vecinos alcanzables desde `id` por las aristas: `(lado, destino)`.
pub fn neighbors(edges: &[Edge], id: &str) -> Vec<(Side, String)> {
    let mut out = Vec::new();
    for e in edges {
        if e.from == id {
            let pair = (e.side, e.to.clone());
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    /// Un PC con dos monitores lado a lado: 1920x1080 y, a su derecha, 2560x1440 más arriba.
    fn pc() -> Screens {
        Screens(vec![r(0., 0., 1920., 1080.), r(1920., -360., 2560., 1440.)])
    }

    #[test]
    fn las_franjas_de_arrastre_van_solo_en_los_bordes_hacia_fuera() {
        let s = pc();
        // A la derecha, solo el segundo monitor da hacia fuera.
        assert_eq!(s.exposed_strips(Side::Right, 2.), vec![r(4478., -360., 2., 1440.)]);
        // A la izquierda, solo el primero.
        assert_eq!(s.exposed_strips(Side::Left, 2.), vec![r(0., 0., 2., 1080.)]);
        // Arriba, los dos.
        assert_eq!(s.exposed_strips(Side::Top, 2.).len(), 2);
    }

    #[test]
    fn el_borde_entre_dos_monitores_no_cuenta() {
        let s = pc();
        // El borde derecho del primero tiene al segundo pegado.
        assert_eq!(s.at_edge(Side::Right, 1919., 500.), None);
        // El borde derecho del segundo sí.
        assert!(s.at_edge(Side::Right, 4479., 500.).is_some());
        // Lejos del borde, no.
        assert_eq!(s.at_edge(Side::Right, 4000., 500.), None);
    }

    #[test]
    fn un_punto_mas_alla_del_borde_cuenta_como_borde() {
        // El gancho de Windows puede dar el punto sin recortar a la pantalla.
        let s = pc();
        assert!(s.at_edge(Side::Right, 4485., 0.).is_some());
    }

    #[test]
    fn la_fraccion_se_mide_sobre_todo_el_lado() {
        let s = pc();
        // El conjunto va de y = -360 a 1079.
        let along = s.at_edge(Side::Right, 4479., -360.).unwrap();
        assert!(along.abs() < 1e-9);
        let along = s.at_edge(Side::Right, 4479., 1079.).unwrap();
        assert!((along - 1.0).abs() < 1e-9);
    }

    #[test]
    fn se_entra_por_el_borde_expuesto_de_la_pantalla_a_esa_altura() {
        // Un Mac con su pantalla y un monitor a la izquierda, más bajo.
        let mac = Screens(vec![r(0., 0., 1512., 982.), r(-1920., 200., 1920., 1080.)]);
        // Entrando por la izquierda, arriba del todo: solo el Mac cubre esa altura.
        let (x, y) = mac.entry(Side::Left, 0.0).unwrap();
        assert_eq!((x, y), (0., 0.));
        // Más abajo, el monitor está más hacia fuera.
        let (x, _) = mac.entry(Side::Left, 0.8).unwrap();
        assert_eq!(x, -1920.);
        // Por la derecha, arriba: el Mac. Abajo del todo el Mac ya no llega, y el
        // borde expuesto a esa altura es el derecho del monitor.
        assert_eq!(mac.entry(Side::Right, 0.0).unwrap(), (1511., 0.));
        assert_eq!(mac.entry(Side::Right, 1.0).unwrap(), (-1., 1279.));
    }

    #[test]
    fn salir_y_volver_cae_en_el_mismo_punto() {
        let s = pc();
        let along = s.at_edge(Side::Right, 4479., 700.).unwrap();
        let (x, y) = s.entry(Side::Right, along).unwrap();
        assert_eq!((x, y), (4479., 700.));
        let (x, _) = s.inward(Side::Right, along, 10.).unwrap();
        assert_eq!(x, 4469.);
        assert_eq!(s.at_edge(Side::Right, x, y), None);
    }

    #[test]
    fn hacia_fuera_depende_del_lado() {
        assert!(Side::Right.outward(3., 0.) > 0.);
        assert!(Side::Left.outward(3., 0.) < 0.);
        assert!(Side::Top.outward(0., -2.) > 0.);
        assert_eq!(Side::Bottom.opposite(), Side::Top);
    }

    /// Tres monitores lado a lado: por la derecha solo sale el último, por la
    /// izquierda solo el primero, y todo el alto expuesto responde.
    #[test]
    fn con_tres_monitores_lado_a_lado_el_borde_es_todo_el_lado_expuesto() {
        let s = Screens(vec![r(0., 0., 1920., 1080.), r(1920., 0., 1920., 1080.), r(3840., 0., 1920., 1080.)]);
        for y in [0., 540., 1079.] {
            assert!(s.at_edge(Side::Right, 5759., y).is_some(), "derecha a y={y}");
            assert_eq!(s.at_edge(Side::Left, 5759., y), None);
            assert!(s.at_edge(Side::Left, 0., y).is_some(), "izquierda a y={y}");
            // La junta entre monitores no es borde hacia fuera.
            assert_eq!(s.at_edge(Side::Right, 1919., y), None);
            assert_eq!(s.at_edge(Side::Right, 3839., y), None);
        }
        // Arriba y abajo sí exponen los tres, en todo el ancho.
        for x in [10., 2000., 4000., 5759.] {
            assert!(s.at_edge(Side::Top, x, 0.).is_some(), "arriba a x={x}");
            assert!(s.at_edge(Side::Bottom, x, 1079.).is_some(), "abajo a x={x}");
        }
    }

    /// Dos monitores apilados: arriba solo el de arriba, abajo solo el de
    /// abajo, y los lados exponen los dos tramos completos.
    #[test]
    fn con_monitores_apilados_el_borde_es_todo_el_lado_expuesto() {
        let s = Screens(vec![r(0., 0., 1920., 1080.), r(0., 1080., 1920., 1080.)]);
        for x in [0., 960., 1919.] {
            assert!(s.at_edge(Side::Top, x, 0.).is_some(), "arriba a x={x}");
            assert_eq!(s.at_edge(Side::Bottom, x, 0.), None);
            assert!(s.at_edge(Side::Bottom, x, 2159.).is_some(), "abajo a x={x}");
            // La junta horizontal entre ambos no sale hacia abajo ni arriba.
            assert_eq!(s.at_edge(Side::Bottom, x, 1079.), None);
            assert_eq!(s.at_edge(Side::Top, x, 1080.), None);
        }
        for y in [0., 540., 1079., 1080., 1600., 2159.] {
            assert!(s.at_edge(Side::Right, 1919., y).is_some(), "derecha a y={y}");
            assert!(s.at_edge(Side::Left, 0., y).is_some(), "izquierda a y={y}");
        }
    }

    /// Monitores desalineados (en «L»): el tramo del borde que da a la nada
    /// sale; el que da al otro monitor, no.
    #[test]
    fn con_monitores_desalineados_solo_sale_el_tramo_expuesto() {
        // El segundo empieza 500 px más abajo que el primero.
        let s = Screens(vec![r(0., 0., 1920., 1080.), r(1920., 500., 1920., 1080.)]);
        // Derecha del primero: expuesto arriba de los 500, tapado desde ahí.
        assert!(s.at_edge(Side::Right, 1919., 100.).is_some());
        assert_eq!(s.at_edge(Side::Right, 1919., 700.), None);
        // Izquierda del segundo: tapado donde está el primero, expuesto abajo.
        assert_eq!(s.at_edge(Side::Left, 1920., 700.), None);
        assert!(s.at_edge(Side::Left, 1920., 1200.).is_some());
        // Los extremos de afuera salen en todo su alto.
        assert!(s.at_edge(Side::Right, 3839., 500.).is_some());
        assert!(s.at_edge(Side::Right, 3839., 1579.).is_some());
        assert!(s.at_edge(Side::Left, 0., 0.).is_some());
        assert!(s.at_edge(Side::Left, 0., 1079.).is_some());
    }
}

#[cfg(test)]
mod layout3_tests {
    use super::*;

    fn dev(id: &str, x: f64, y: f64, w: f64, h: f64) -> DeviceRect {
        DeviceRect { id: id.to_string(), x, y, w, h, rot: 0 }
    }

    fn dev_rot(id: &str, x: f64, y: f64, w: f64, h: f64, rot: u16) -> DeviceRect {
        DeviceRect { id: id.to_string(), x, y, w, h, rot }
    }

    fn layout(devs: Vec<DeviceRect>) -> Layout3 {
        Layout3 { rev: 0, devices: devs }
    }

    #[test]
    fn el_tamano_rotado_intercambia_w_y_h() {
        let d = dev("a", 0., 0., 100., 200.);
        assert_eq!(d.rotated_size(), (100., 200.));
        assert_eq!(dev_rot("a", 0., 0., 100., 200., 90).rotated_size(), (200., 100.));
        assert_eq!(dev_rot("a", 0., 0., 100., 200., 180).rotated_size(), (100., 200.));
        assert_eq!(dev_rot("a", 0., 0., 100., 200., 270).rotated_size(), (200., 100.));
    }

    #[test]
    fn el_solape_parcial_cruza_dentro_y_no_fuera() {
        // B a la derecha, más alto y corrido hacia abajo: solo se solapan en la
        // mitad inferior de A.
        let l = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 100., 50., 200., 200.)]);
        let es = edges(&l, 10.);
        assert_eq!(es.len(), 2);
        // La franja de A por la derecha va de 0.5 a 1.0; la de B por la izquierda, de 0.0 a 0.25.
        let ab = es.iter().find(|e| e.from == "a" && e.side == Side::Right).unwrap();
        assert!((ab.lo - 0.5).abs() < 1e-9 && (ab.hi - 1.0).abs() < 1e-9);
        assert!((ab.to_lo - 0.0).abs() < 1e-9 && (ab.to_hi - 0.25).abs() < 1e-9);
        // Dentro del solape cruza, mapeando linealmente.
        let c = cross(&es, "a", Side::Right, 0.75).unwrap();
        assert_eq!(c.to, "b");
        assert_eq!(c.side_in, Side::Left);
        assert!((c.along_in - 0.125).abs() < 1e-9);
        // Fuera del solape no cruza.
        assert_eq!(cross(&es, "a", Side::Right, 0.25), None);
    }

    #[test]
    fn el_hueco_se_limita_a_la_tolerancia() {
        let pegadas = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 100., 0., 100., 100.)]);
        assert_eq!(edges(&pegadas, 10.).len(), 2);
        let separadas = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 105., 0., 100., 100.)]);
        assert_eq!(edges(&separadas, 3.).len(), 0);
        assert_eq!(edges(&separadas, 10.).len(), 2);
    }

    #[test]
    fn entre_varias_aristas_gana_la_de_menor_hueco() {
        let l = layout(vec![
            dev("a", 0., 0., 100., 100.),
            dev("b", 100., 0., 100., 100.),
            dev("c", 110., 0., 100., 100.),
        ]);
        let es = edges(&l, 15.);
        // B (hueco 0) y C (hueco 10) están a la derecha de A; cruza hacia el más cercano.
        let c = cross(&es, "a", Side::Right, 0.5).unwrap();
        assert_eq!(c.to, "b");
    }

    #[test]
    fn reorienta_lado_y_fraccion_segun_la_rotacion() {
        // 90°: el lado derecho del lienzo es el superior del dispositivo, sin invertir.
        assert_eq!(reorient(Side::Right, 0.25, 90), (Side::Top, 0.25));
        // 90°: el lado inferior se invierte.
        assert_eq!(reorient(Side::Bottom, 0.25, 90), (Side::Right, 0.75));
        // 180°: todo se invierte.
        assert_eq!(reorient(Side::Left, 0.5, 180), (Side::Right, 0.5));
        // 270°: el superior del lienzo es el derecho del dispositivo, sin invertir.
        assert_eq!(reorient(Side::Top, 0.125, 270), (Side::Right, 0.125));
        // Sin rotación, no cambia nada.
        assert_eq!(reorient(Side::Left, 0.5, 0), (Side::Left, 0.5));
    }

    #[test]
    fn rota_movimientos_relativos_en_sentido_horario() {
        assert_eq!(rotate_delta(5, 0, 90), (0, 5));
        assert_eq!(rotate_delta(0, -3, 90), (3, 0));
        assert_eq!(rotate_delta(5, 2, 180), (-5, -2));
        assert_eq!(rotate_delta(5, 2, 270), (2, -5));
        assert_eq!(rotate_delta(5, 2, 0), (5, 2));
    }

    #[test]
    fn el_iman_pega_y_saca_guia() {
        let l = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 200., 0., 100., 100.)]);
        // A queda 5 px a la izquierda de B: se pega su borde derecho al izquierdo de B.
        let s = snap(&l, "a", (95., 300.), 10.);
        assert!((s.pos.0 - 100.).abs() < 1e-9);
        assert!((s.pos.1 - 300.).abs() < 1e-9);
        assert!(s.guides.contains(&Guide::V(200.)));
    }

    #[test]
    fn el_iman_no_deja_rectangulos_solapados() {
        let l = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 200., 0., 100., 100.)]);
        // Propuesta que cae encima de B: lo empuja al lado libre más cercano (a su izquierda).
        let s = snap(&l, "a", (180., 0.), 10.);
        assert!((s.pos.0 - 100.).abs() < 1e-9);
        assert!((s.pos.1 - 0.).abs() < 1e-9);
    }

    #[test]
    fn ida_y_vuelta_vuelve_al_mismo_punto() {
        let l = layout(vec![dev("a", 0., 0., 100., 100.), dev("b", 100., 50., 100., 200.)]);
        let es = edges(&l, 10.);
        let c = cross(&es, "a", Side::Right, 0.75).unwrap();
        assert_eq!(c.to, "b");
        let back = cross(&es, "b", Side::Left, c.along_in).unwrap();
        assert_eq!(back.to, "a");
        assert_eq!(back.side_in, Side::Right);
        assert!((back.along_in - 0.75).abs() < 1e-9);
    }

    #[test]
    fn la_cadena_a_b_c_encuentra_el_segundo_salto() {
        let l = layout(vec![
            dev("a", 0., 0., 100., 100.),
            dev("b", 100., 0., 100., 100.),
            dev("c", 200., 0., 100., 100.),
        ]);
        let es = edges(&l, 10.);
        let primero = cross(&es, "a", Side::Right, 0.5).unwrap();
        assert_eq!(primero.to, "b");
        // Siguiendo hacia la derecha desde B, se llega a C.
        let segundo = cross(&es, "b", Side::Right, primero.along_in).unwrap();
        assert_eq!(segundo.to, "c");
        assert_eq!(segundo.side_in, Side::Left);
    }

    #[test]
    fn los_vecinos_de_b_son_a_y_c() {
        let l = layout(vec![
            dev("a", 0., 0., 100., 100.),
            dev("b", 100., 0., 100., 100.),
            dev("c", 200., 0., 100., 100.),
        ]);
        let es = edges(&l, 10.);
        let ns = neighbors(&es, "b");
        assert!(ns.contains(&(Side::Left, "a".to_string())));
        assert!(ns.contains(&(Side::Right, "c".to_string())));
    }

    #[test]
    fn la_fusion_adopta_lo_que_trae_el_otro_y_conserva_lo_propio() {
        let ours = Layout3 {
            rev: 5,
            devices: vec![dev("a", 0., 0., 100., 100.), dev("b", 100., 0., 100., 100.), dev("c", 200., 0., 100., 100.)],
        };
        let theirs = Layout3 { rev: 9, devices: vec![dev("a", 0., 10., 100., 100.), dev("b", 100., 10., 100., 100.)] };
        let merged = merge_layouts(&ours, &theirs);
        assert_eq!(merged.rev, 9);
        // a y b quedan donde dice theirs; c, que no trae, se conserva.
        assert_eq!(merged.devices.len(), 3);
        assert_eq!(merged.devices[0].y, 10.);
        assert_eq!(merged.devices[2].id, "c");
        // Con rev menor en theirs, el rev de la fusión es el mayor igual.
        let other = Layout3 { rev: 3, devices: vec![dev("a", 0., 20., 100., 100.)] };
        assert_eq!(merge_layouts(&ours, &other).rev, 5);
    }

    #[test]
    fn desde_varios_placements_y_pegar_al_lado_centrado() {
        let screens = Screens(vec![Rect { x: 0., y: 0., w: 100., h: 100. }]);
        let layout = from_placements("yo", &screens, &[("b".into(), Side::Right), ("c".into(), Side::Bottom)]);
        assert_eq!(layout.devices.len(), 3);
        assert_eq!(to_side(&layout, "yo", "b"), Some(Side::Right));
        assert_eq!(to_side(&layout, "yo", "c"), Some(Side::Bottom));

        // Pegar un equipo ya presente conserva su tamaño y lo centra en el lado.
        let layout = Layout3 { rev: 7, devices: vec![dev("yo", 0., 0., 100., 100.), dev("b", 50., 50., 20., 20.)] };
        let pegado = place_beside(&layout, "yo", "b", Side::Right, &screens);
        assert_eq!(pegado.rev, 7);
        let b = pegado.devices.iter().find(|d| d.id == "b").unwrap();
        assert_eq!((b.x, b.y, b.w, b.h), (100., 40., 20., 20.));
        // Uno nuevo debajo queda centrado en horizontal, con el tamaño de este.
        let pegado = place_beside(&layout, "yo", "c", Side::Bottom, &screens);
        let c = pegado.devices.iter().find(|d| d.id == "c").unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (0., 100., 100., 100.));
    }

    #[test]
    fn del_modelo_viejo_al_nuevo_y_vuelta() {
        let screens = Screens(vec![Rect { x: 0., y: 0., w: 1920., h: 1080. }]);
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let l = from_sides("local", &screens, "remote", side);
            assert_eq!(l.devices.len(), 2);
            assert_eq!(to_side(&l, "local", "remote"), Some(side));
        }
    }
}
