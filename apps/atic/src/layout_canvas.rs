//! El lienzo arrastrable para ordenar las pantallas de los equipos en
//! Ajustes → Equipos (fase 2 de `docs/PLAN_CONTROL_DISPOSITIVOS.md`).
//!
//! Dibuja todos los rectángulos del documento `layout3` escalados para
//! caber en el ancho del acordeón. El propio está fijo; los demás se
//! arrastran con el mouse: mientras se arrastra, el rectángulo sigue al
//! puntero sin retraso y las guías del imán (`snap`, en `atic-kvm`) se
//! ven en vivo; al soltar, se asienta en la posición pegada con un
//! movimiento corto (emphasized decelerate, sin rebote) y recién ahí se
//! guarda con `computers::set_layout3`. Las franjas donde dos pantallas
//! se tocan y se solapan (las aristas del documento) se iluminan en el
//! color primario del esquema.
//!
//! El estado del arrastre vive en [`CanvasState`], guardado por la
//! sección de Equipos (`computers_settings.rs`): solo hay un acordeón
//! abierto a la vez, así que un solo estado alcanza. La conversión
//! pantalla ↔ documento es [`Transform`], pura y probada.
//!
//! Con el teclado: el lienzo es enfocable (Tab) y las flechas mueven 10
//! unidades la pantalla elegida (la del acordeón, o la última tocada con
//! el mouse), con el mismo imán al soltar cada paso.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    canvas as gpui_canvas, div, prelude::*, px, Bounds, Context, Corners, ElementId, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, Window,
};
use gpui_m3::theme::type_scale::{self, TypeScaleExt};

use atic_kvm::layout::{edges, snap, Guide, Layout3};
use atic_kvm::Side;

use crate::anim::cubic_bezier;
use crate::computers;
use crate::computers_settings::ComputersPane;
use crate::i18n::t;

/// El alto del lienzo en pantalla.
const HEIGHT: f32 = 220.;
/// Margen interior del lienzo, en pantalla.
const PAD_X: f64 = 18.;
const PAD_Y: f64 = 14.;
/// Lo que vale el imán en pantalla (px): se convierte a unidades del
/// documento con la escala vigente.
const SNAP_PX: f64 = 12.;
/// El hueco máximo entre dos bordes para que haya cruce (unidades del
/// documento): el mismo criterio que usa el servicio.
const EDGE_TOL: f64 = 4.0;
/// Lo que tarda el rectángulo en asentarse al soltar (250 ms,
/// emphasized decelerate, sin rebote).
const SETTLE: Duration = Duration::from_millis(250);
/// Ancho de respaldo antes de medir el lienzo por primera vez (el
/// prepaint avisa y el cuadro siguiente ya usa el ancho real).
const FALLBACK_W: f32 = 540.;
/// Lo que mueve cada flecha del teclado, en unidades del documento.
const KEY_STEP: f64 = 10.;

/// Cómo se pasa del documento a la pantalla (y viceversa): una escala
/// uniforme y un origen, centrados en el lienzo con un margen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Píxeles de pantalla por unidad del documento.
    pub scale: f64,
    /// Dónde cae el origen del documento en el lienzo (px de pantalla).
    pub ox: f64,
    pub oy: f64,
}

impl Transform {
    /// Un punto del documento al lienzo.
    pub fn to_screen(&self, x: f64, y: f64) -> (f32, f32) {
        ((x * self.scale + self.ox) as f32, (y * self.scale + self.oy) as f32)
    }

    /// Un punto del lienzo al documento.
    pub fn to_doc(&self, sx: f32, sy: f32) -> (f64, f64) {
        ((f64::from(sx) - self.ox) / self.scale, (f64::from(sy) - self.oy) / self.scale)
    }

    /// Un tamaño del documento al lienzo.
    pub fn size(&self, w: f64, h: f64) -> (f32, f32) {
        ((w * self.scale) as f32, (h * self.scale) as f32)
    }

    /// El umbral del imán en unidades del documento.
    fn threshold(&self) -> f64 {
        if self.scale > 1e-9 {
            SNAP_PX / self.scale
        } else {
            SNAP_PX
        }
    }
}

/// La escala y el origen para que el documento quepa centrado en un
/// lienzo de `width` × `height` (con el margen interior de arriba),
/// sin deformar: manda el eje que menos espacio tiene.
pub fn fit(doc: &Layout3, width: f32, height: f32) -> Transform {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for d in &doc.devices {
        if d.w <= 0. || d.h <= 0. {
            continue;
        }
        min_x = min_x.min(d.x);
        min_y = min_y.min(d.y);
        max_x = max_x.max(d.x + d.w);
        max_y = max_y.max(d.y + d.h);
    }
    if !min_x.is_finite() {
        return Transform { scale: 1., ox: PAD_X, oy: PAD_Y };
    }
    let doc_w = (max_x - min_x).max(1.);
    let doc_h = (max_y - min_y).max(1.);
    let avail_w = (f64::from(width) - 2. * PAD_X).max(1.);
    let avail_h = (f64::from(height) - 2. * PAD_Y).max(1.);
    let scale = (avail_w / doc_w).min(avail_h / doc_h);
    Transform {
        scale,
        ox: PAD_X + (avail_w - doc_w * scale) / 2. - min_x * scale,
        oy: PAD_Y + (avail_h - doc_h * scale) / 2. - min_y * scale,
    }
}

/// Si `a` y `b` se tocan en el documento y se solapan: hay cruce entre
/// ellos. Lo usa el aviso de «no toca a ninguno» y el texto de compartir.
pub fn touches(doc: &Layout3, a: &str, b: &str) -> bool {
    edges(doc, EDGE_TOL).iter().any(|e| (e.from == a && e.to == b) || (e.from == b && e.to == a))
}

/// El arrastre en curso: el rectángulo sigue al puntero en `raw` (sin
/// tocar) y el imán propone `snapped` con sus guías.
struct Drag {
    id: String,
    /// Dónde se agarró el rectángulo, en el documento (respecto de su origen).
    grab: (f64, f64),
    raw: (f64, f64),
    snapped: (f64, f64),
    guides: Vec<Guide>,
}

/// El asentamiento al soltar: de dónde venía el rectángulo (`from`, la
/// posición cruda bajo el puntero) a dónde lo pegó el imán (`to`). El
/// progreso sale de `at`, no de cuándo se dibujó.
#[derive(Clone)]
struct Settle {
    id: String,
    from: (f64, f64),
    to: (f64, f64),
    at: Instant,
}

/// El estado del lienzo: lo medido, lo arrastrado y lo que se está
/// asentando. Lo guarda la sección de Equipos, una sola instancia.
#[derive(Default)]
pub struct CanvasState {
    /// Los bordes del lienzo en la ventana (lo que mide el prepaint).
    bounds: Option<Bounds<Pixels>>,
    /// La conversión vigente: se guarda al dibujar y la usan los eventos
    /// de mouse, para que el rectángulo siga al puntero en el mismo
    /// sistema en que se dibujó el cuadro anterior.
    transform: Option<Transform>,
    drag: Option<Drag>,
    settle: Option<Settle>,
    /// La pantalla elegida con el mouse o el teclado (si no, manda la del
    /// acordeón abierto).
    selected: Option<String>,
}

impl CanvasState {
    /// Al cambiar de acordeón se suelta todo lo que estaba a medio
    /// arrastrar o asentándose.
    pub fn reset(&mut self) {
        self.drag = None;
        self.settle = None;
    }

    fn width(&self) -> f32 {
        self.bounds
            .map(|b| f32::from(b.size.width))
            .filter(|w| *w > 0.)
            .unwrap_or(FALLBACK_W)
    }

    /// Pasa un punto de la ventana al documento con la conversión vigente.
    fn doc_at(&self, position: Point<Pixels>) -> Option<(f64, f64)> {
        let (bounds, tr) = (self.bounds?, self.transform?);
        let local = position - bounds.origin;
        Some(tr.to_doc(f32::from(local.x), f32::from(local.y)))
    }

    /// Empieza el arrastre si el punto cae en un rectángulo que no es el
    /// propio (el propio queda fijo). Tocar un rectángulo lo elige igual.
    fn begin_drag(&mut self, doc: &Layout3, this_id: &str, position: Point<Pixels>) -> bool {
        let Some((px, py)) = self.doc_at(position) else { return false };
        // El de arriba de todo manda: el último de la lista que contenga el punto.
        let Some(rect) = doc
            .devices
            .iter()
            .rev()
            .find(|d| px >= d.x && px < d.x + d.w && py >= d.y && py < d.y + d.h)
        else {
            return false;
        };
        let (id, x, y) = (rect.id.clone(), rect.x, rect.y);
        self.selected = Some(id.clone());
        if id == this_id {
            return false;
        }
        self.settle = None;
        self.drag = Some(Drag { id, grab: (px - x, py - y), raw: (x, y), snapped: (x, y), guides: Vec::new() });
        true
    }

    /// Mueve lo arrastrado con el puntero: la posición cruda sigue al
    /// puntero y el imán calcula la pegada y sus guías. `true` si había
    /// arrastre (hay que redibujar).
    fn drag_to(&mut self, doc: &Layout3, position: Point<Pixels>) -> bool {
        let (Some(tr), Some((px, py)), Some(drag)) = (self.transform, self.doc_at(position), self.drag.as_ref()) else {
            return false;
        };
        let proposed = (px - drag.grab.0, py - drag.grab.1);
        let result = snap(doc, &drag.id, proposed, tr.threshold());
        let drag = self.drag.as_mut().expect("recién estaba");
        drag.raw = proposed;
        drag.snapped = result.pos;
        drag.guides = result.guides;
        true
    }

    /// Suelta el arrastre: devuelve (equipo, crudo, pegado) para guardar
    /// el pegado, y arma el asentamiento del crudo al pegado salvo con
    /// movimiento reducido o si ya quedaron pegados.
    fn finish_drag(&mut self, reduced: bool) -> Option<(String, (f64, f64), (f64, f64))> {
        let drag = self.drag.take()?;
        let dist = (drag.raw.0 - drag.snapped.0).hypot(drag.raw.1 - drag.snapped.1);
        if !reduced && dist > 0.01 {
            self.settle = Some(Settle { id: drag.id.clone(), from: drag.raw, to: drag.snapped, at: Instant::now() });
        }
        Some((drag.id, drag.raw, drag.snapped))
    }

    /// Mueve `KEY_STEP` la pantalla elegida (la última tocada, o la del
    /// acordeón) y le aplica el mismo imán. Devuelve el equipo y su
    /// posición pegada, para guardarla al tiro.
    fn nudge(&mut self, doc: &Layout3, chosen: &str, this_id: &str, dx: f64, dy: f64) -> Option<(String, (f64, f64))> {
        let id = match &self.selected {
            Some(id) if id != this_id => id.clone(),
            _ => chosen.to_string(),
        };
        let rect = doc.devices.iter().find(|d| d.id == id)?;
        let threshold = self.transform.map(|tr| tr.threshold()).unwrap_or(SNAP_PX);
        let result = snap(doc, &id, (rect.x + dx, rect.y + dy), threshold);
        self.selected = Some(id.clone());
        Some((id, result.pos))
    }

    /// El documento tal como se dibuja ahora: con lo arrastrado bajo el
    /// puntero, o con lo que se está asentando interpolado desde su
    /// instante. El segundo valor dice si hay que seguir pidiendo
    /// cuadros (asentándose). Con movimiento reducido, el asentado se
    /// salta y se muestra el documento guardado.
    fn display_doc(&mut self, base: &Layout3, reduced: bool) -> (Layout3, bool) {
        let mut doc = base.clone();
        if let Some(drag) = &self.drag {
            if let Some(rect) = doc.devices.iter_mut().find(|d| d.id == drag.id) {
                rect.x = drag.raw.0;
                rect.y = drag.raw.1;
            }
            return (doc, false);
        }
        let Some(settle) = self.settle.clone() else { return (doc, false) };
        if reduced {
            self.settle = None;
            return (doc, false);
        }
        let t = settle.at.elapsed().as_secs_f32() / SETTLE.as_secs_f32();
        if t >= 1.0 {
            self.settle = None;
            return (doc, false);
        }
        // Emphasized decelerate (cubic-bezier 0.05/0.7/0.1/1, la misma del
        // acordeón), sin rebote: el rectángulo frena donde lo pegó el imán.
        let e = cubic_bezier(0.05, 0.7, 0.1, 1., t.clamp(0., 1.)) as f64;
        if let Some(rect) = doc.devices.iter_mut().find(|d| d.id == settle.id) {
            rect.x = settle.from.0 + (settle.to.0 - settle.from.0) * e;
            rect.y = settle.from.1 + (settle.to.1 - settle.from.1) * e;
        }
        (doc, true)
    }
}

/// Guarda la posición pegada de `id` y refresca la sección (el lado que
/// se deriva cambia al tiro). Si es un celular, su posición va a su campo
/// aparte (`set_phone_rect`), jamás al documento compartido: el documento
/// que se guarda acá sale del servicio, que nunca trae celulares.
fn commit(pane: &mut ComputersPane, cx: &mut Context<ComputersPane>, id: &str, pos: (f64, f64)) {
    let (doc_now, _this, phones) = computers::canvas_doc();
    if phones.iter().any(|(phone_id, _, _)| phone_id.as_str() == id) {
        if let Some(mut rect) = doc_now.devices.iter().find(|d| d.id == id).cloned() {
            rect.x = pos.0;
            rect.y = pos.1;
            computers::set_phone_rect(id, rect);
        }
    } else if let Some(mut doc) = computers::layout3() {
        if let Some(rect) = doc.devices.iter_mut().find(|d| d.id == id) {
            rect.x = pos.0;
            rect.y = pos.1;
            computers::set_layout3(doc);
        }
    }
    pane.refresh(cx);
}

/// El documento del lienzo con los celulares puestos (copia local: el
/// compartido no los trae nunca).
fn display_base() -> Layout3 {
    computers::canvas_doc().0
}

/// El rótulo del rectángulo propio según la plataforma.
fn own_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t("pill.devices.canvas.thisMac")
    } else {
        t("pill.devices.canvas.thisPc")
    }
}

/// Un id largo no cabe en un rectángulo: los primeros caracteres.
fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// El lienzo completo para el acordeón de `chosen`: el rectángulo de cada
/// equipo del documento, las franjas de cruce iluminadas, las guías
/// mientras se arrastra y los avisos cortos debajo.
#[allow(clippy::too_many_arguments)]
pub fn canvas(
    index: usize,
    chosen: &str,
    doc: Layout3,
    this_id: &str,
    names: &BTreeMap<String, String>,
    phones: &[(String, String, bool)],
    state: Rc<RefCell<CanvasState>>,
    window: &mut Window,
    cx: &mut Context<ComputersPane>,
) -> gpui::AnyElement {
    let scheme = *gpui_m3::Theme::of(cx);
    let reduced = crate::anim::reduced_motion() || gpui_m3::MotionSettings::get(cx).reduced;
    let (mut display, animating) = state.borrow_mut().display_doc(&doc, reduced);
    let phone_ids: std::collections::HashSet<&str> = phones.iter().map(|(id, _, _)| id.as_str()).collect();
    let phone_connected: BTreeMap<&str, bool> = phones.iter().map(|(id, _, on)| (id.as_str(), *on)).collect();
    // Solo este equipo y los vinculados (y los celulares): un equipo
    // olvidado (o uno que solo conoce otro de la cadena) puede seguir en
    // el documento compartido.
    display
        .devices
        .retain(|d| d.id == this_id || names.contains_key(&d.id) || phone_ids.contains(d.id.as_str()));
    // Mientras se arrastra, la escala queda congelada: si se recalculara con
    // el rectángulo que se aleja, el lienzo se achicaría bajo el puntero y
    // cada movimiento lo alejaría más.
    let frozen = {
        let st = state.borrow();
        if st.drag.is_some() { st.transform } else { None }
    };
    let tr = frozen.unwrap_or_else(|| fit(&display, state.borrow().width(), HEIGHT));
    state.borrow_mut().transform = Some(tr);
    // Asentándose se piden cuadros solo mientras dura el movimiento.
    if animating {
        gpui_m3::motion::request_animation_frame(window);
    }
    let (guides, dragging_id) = {
        let st = state.borrow();
        (
            st.drag.as_ref().map(|d| d.guides.clone()).unwrap_or_default(),
            st.drag.as_ref().map(|d| d.id.clone()),
        )
    };
    let edges_now = edges(&display, EDGE_TOL);
    let chosen_touching = edges_now.iter().any(|e| e.from == chosen || e.to == chosen);

    // Los rectángulos, con su nombre. El propio va en el contenedor
    // primario; el elegido y el arrastrado se marcan con el borde.
    let mut rects = div().absolute().inset_0();
    for rect in &display.devices {
        let (sx, sy) = tr.to_screen(rect.x, rect.y);
        let (sw, sh) = tr.size(rect.w, rect.h);
        let own = rect.id == this_id;
        let dragging = dragging_id.as_deref() == Some(rect.id.as_str());
        let label = if own {
            own_label().to_string()
        } else {
            names.get(&rect.id).cloned().unwrap_or_else(|| short_id(&rect.id))
        };
        let (bg, fg, border) = if own {
            (scheme.primary_container, scheme.on_primary_container, scheme.primary)
        } else if dragging {
            (scheme.secondary_container, scheme.on_secondary_container, scheme.primary)
        } else if rect.id == chosen {
            (scheme.surface_container_high, scheme.on_surface, scheme.primary)
        } else {
            (scheme.surface_container_high, scheme.on_surface, scheme.outline_variant)
        };
        let text = div().min_w_0().truncate();
        let text = if rect.id == chosen {
            text.type_emphasized(type_scale::LABEL_MEDIUM)
        } else {
            text.type_style(type_scale::LABEL_MEDIUM)
        };
        // El celular lleva su ícono; sin conexión va tenue (sigue en el
        // lienzo, con su posición guardada, pero no se puede cruzar a él).
        let is_phone = phone_ids.contains(rect.id.as_str());
        let phone_off = is_phone && !phone_connected.get(rect.id.as_str()).copied().unwrap_or(false);
        let label_row = if is_phone {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(gpui::svg().path("icons/smartphone.svg").size(px(12.)).flex_none().text_color(fg))
                .child(text.child(label))
        } else {
            div().flex().min_w_0().child(text.child(label))
        };
        let mut el = div()
            .absolute()
            .left(px(sx))
            .top(px(sy))
            .w(px(sw.max(2.)))
            .h(px(sh.max(2.)))
            .rounded(gpui_m3::corner::M)
            .bg(bg)
            .text_color(fg)
            .border_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_center()
            .px(px(6.))
            .child(label_row);
        if phone_off {
            el = el.opacity(0.55);
        }
        if !own {
            el = if dragging { el.cursor_grabbing() } else { el.cursor_grab() };
        }
        rects = rects.child(el);
    }

    // Las franjas de cruce: donde dos pantallas se tocan y se solapan, el
    // tramo del borde por donde se cruza (en primario; en atenuado, las
    // que no tienen que ver con este acordeón ni con el propio).
    let mut strips = div().absolute().inset_0();
    let thick = 4.;
    for edge in &edges_now {
        let Some(from) = display.devices.iter().find(|d| d.id == edge.from) else { continue };
        let (sx, sy) = tr.to_screen(from.x, from.y);
        let (sw, sh) = tr.size(from.w, from.h);
        let emphasis = edge.from == chosen || edge.to == chosen || edge.from == this_id || edge.to == this_id;
        let color = if emphasis { scheme.primary } else { scheme.primary.opacity(0.5) };
        let el = match edge.side {
            Side::Right => div()
                .absolute()
                .left(px(sx + sw - thick))
                .top(px(sy + (edge.lo as f32 * sh)))
                .w(px(thick))
                .h(px(((edge.hi - edge.lo) as f32 * sh).max(2.))),
            Side::Left => div()
                .absolute()
                .left(px(sx))
                .top(px(sy + (edge.lo as f32 * sh)))
                .w(px(thick))
                .h(px(((edge.hi - edge.lo) as f32 * sh).max(2.))),
            Side::Bottom => div()
                .absolute()
                .left(px(sx + (edge.lo as f32 * sw)))
                .top(px(sy + sh - thick))
                .w(px(((edge.hi - edge.lo) as f32 * sw).max(2.)))
                .h(px(thick)),
            Side::Top => div()
                .absolute()
                .left(px(sx + (edge.lo as f32 * sw)))
                .top(px(sy))
                .w(px(((edge.hi - edge.lo) as f32 * sw).max(2.)))
                .h(px(thick)),
        };
        strips = strips.child(el.rounded(px(thick / 2.)).bg(color));
    }

    // Las guías del imán, mientras se arrastra.
    let mut guide_els = div().absolute().inset_0();
    for guide in &guides {
        let el = match *guide {
            Guide::V(x) => {
                let (sx, _) = tr.to_screen(x, 0.);
                div().absolute().left(px(sx)).top(px(0.)).w(px(1.)).h_full()
            }
            Guide::H(y) => {
                let (_, sy) = tr.to_screen(0., y);
                div().absolute().left(px(0.)).top(px(sy)).w_full().h(px(1.))
            }
        };
        guide_els = guide_els.child(el.bg(scheme.tertiary.opacity(0.85)));
    }

    // Medir el lienzo (el prepaint avisa si cambió el ancho: puede pasar
    // al abrir el acordeón o al cambiar el tamaño de la ventana).
    let measure_state = state.clone();
    let measure = gpui_canvas(
        move |bounds, window, _| {
            let changed = {
                let mut st = measure_state.borrow_mut();
                let changed = st.bounds.as_ref().map_or(true, |b| b.origin != bounds.origin || b.size != bounds.size);
                if changed {
                    st.bounds = Some(bounds);
                }
                changed
            };
            if changed {
                gpui_m3::motion::request_animation_frame(window);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();

    // Arrastrar: al apretar se agarra el rectángulo bajo el puntero, al
    // mover sigue crudo con sus guías y al soltar se guarda el pegado.
    // Nada se guarda en cada movimiento.
    let down_state = state.clone();
    let down_this = this_id.to_string();
    let on_down = cx.listener(move |_pane: &mut ComputersPane, event: &MouseDownEvent, _, cx| {
        let empty = Layout3::default();
        let doc_now = Some(display_base());
        let started = down_state.borrow_mut().begin_drag(doc_now.as_ref().unwrap_or(&empty), &down_this, event.position);
        if started {
            cx.stop_propagation();
            cx.notify();
        }
    });
    let move_state = state.clone();
    let on_move = cx.listener(move |_pane: &mut ComputersPane, event: &MouseMoveEvent, _, cx| {
        let empty = Layout3::default();
        let doc_now = Some(display_base());
        if move_state.borrow_mut().drag_to(doc_now.as_ref().unwrap_or(&empty), event.position) {
            cx.notify();
        }
    });
    let up_state = state.clone();
    let on_up = cx.listener(move |pane: &mut ComputersPane, _: &MouseUpEvent, _, cx| {
        let reduced = crate::anim::reduced_motion() || gpui_m3::MotionSettings::get(cx).reduced;
        if let Some((id, _raw, snapped)) = up_state.borrow_mut().finish_drag(reduced) {
            commit(pane, cx, &id, snapped);
        }
    });
    let out_state = state.clone();
    let on_up_out = cx.listener(move |pane: &mut ComputersPane, _: &MouseUpEvent, _, cx| {
        let reduced = crate::anim::reduced_motion() || gpui_m3::MotionSettings::get(cx).reduced;
        if let Some((id, _raw, snapped)) = out_state.borrow_mut().finish_drag(reduced) {
            commit(pane, cx, &id, snapped);
        }
    });
    // Con el teclado: las flechas mueven la pantalla elegida de a 10
    // unidades, pegándola con el mismo imán y guardándola al tiro.
    let key_state = state.clone();
    let key_chosen = chosen.to_string();
    let key_this = this_id.to_string();
    let on_key = cx.listener(move |pane: &mut ComputersPane, event: &KeyDownEvent, _, cx| {
        let (dx, dy) = match event.keystroke.key.as_str() {
            "up" => (0., -KEY_STEP),
            "down" => (0., KEY_STEP),
            "left" => (-KEY_STEP, 0.),
            "right" => (KEY_STEP, 0.),
            _ => return,
        };
        cx.stop_propagation();
        let doc_now = display_base();
        if let Some((id, pos)) = key_state.borrow_mut().nudge(&doc_now, &key_chosen, &key_this, dx, dy) {
            commit(pane, cx, &id, pos);
        }
    });

    let canvas_id: ElementId = SharedString::from(format!("kvm-layout-canvas-{index}")).into();
    let board = div()
        .id(canvas_id.clone())
        .relative()
        .h(px(HEIGHT))
        .w_full()
        .rounded(gpui_m3::corner::L)
        .bg(scheme.surface_container_low)
        .border_1()
        .border_color(scheme.outline_variant)
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, on_down)
        .on_mouse_move(on_move)
        .on_mouse_up(MouseButton::Left, on_up)
        .on_mouse_up_out(MouseButton::Left, on_up_out)
        .on_key_down(on_key)
        .child(measure)
        .child(rects)
        .child(strips)
        .child(guide_els)
        .map(|el| gpui_m3::interaction::keyboard_focus(el, &canvas_id, Corners::all(gpui_m3::corner::L), false, window, cx));

    let mut column = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(16.))
        .child(board)
        // La pista de arrastre va en el encabezado de la zona (donde el
        // selector de lado tenía la suya); acá van el atajo de teclado y,
        // si este equipo no toca a nadie, el aviso.
        .child(
            div()
                .type_style(type_scale::LABEL_SMALL)
                .text_color(scheme.on_surface_variant)
                .child(t("pill.devices.canvas.keyboardHint")),
        );
    // Un celular solo sirve pegado a ESTE equipo: pegado a otro equipo no
    // hay cruce desde aquí, y el aviso lo dice corto.
    let phone_not_touching = phone_ids.contains(chosen) && !touches(&display, this_id, chosen);
    if phone_not_touching {
        column = column.child(
            div()
                .type_emphasized(type_scale::BODY_MEDIUM)
                .text_color(scheme.on_surface_variant)
                .child(t("pill.devices.canvas.phoneNotTouching")),
        );
    } else if !chosen_touching {
        column = column.child(
            div()
                .type_emphasized(type_scale::BODY_MEDIUM)
                .text_color(scheme.on_surface_variant)
                .child(t("pill.devices.canvas.notTouching")),
        );
    }
    column.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(id: &str, x: f64, y: f64, w: f64, h: f64) -> atic_kvm::layout::DeviceRect {
        atic_kvm::layout::DeviceRect { id: id.into(), x, y, w, h, rot: 0 }
    }

    /// Dos pantallas pegadas de 100×50: el documento mide 200×50 y en un
    /// lienzo de 400×200 (margen 18/14) manda el ancho: escala 1,82.
    #[test]
    fn fit_centra_el_documento_y_escala_sin_deformar() {
        let doc = Layout3 { rev: 0, devices: vec![rect("a", 0., 0., 100., 50.), rect("b", 100., 0., 100., 50.)] };
        let tr = fit(&doc, 400., 200.);
        assert!((tr.scale - 1.82).abs() < 1e-9, "escala {}", tr.scale);
        // Centrado: sobra 0 a los lados (364 disponibles) y 40,5 arriba/abajo.
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let (x0, y0) = tr.to_screen(0., 0.);
        assert!(close(x0, 18.) && close(y0, 54.5), "({x0},{y0})");
        let (x1, y1) = tr.to_screen(200., 50.);
        assert!(close(x1, 382.) && close(y1, 145.5), "({x1},{y1})");
        // Los tamaños se escalan parejo en los dos ejes.
        let (w, h) = tr.size(100., 50.);
        assert!(close(w, 182.) && close(h, 91.), "({w},{h})");
    }

    /// Si manda el alto, la escala es la del alto y sobra a los lados.
    #[test]
    fn fit_con_el_alto_justo_centra_a_los_lados() {
        let doc = Layout3 { rev: 0, devices: vec![rect("a", 0., 0., 100., 100.), rect("b", 100., 0., 100., 100.)] };
        let tr = fit(&doc, 400., 127.); // alto disponible 99: escala 0,99
        assert!((tr.scale - 0.99).abs() < 1e-9, "escala {}", tr.scale);
        // El documento (198 px en pantalla) queda centrado en los 400:
        // quedan 101 px de cada lado.
        let (x0, _) = tr.to_screen(0., 0.);
        let (x1, _) = tr.to_screen(200., 0.);
        assert!((x0 - 101.).abs() < 1e-6, "x0={x0}");
        assert!((x1 - 299.).abs() < 1e-6, "x1={x1}");
    }

    /// La ida y la vuelta pantalla ↔ documento son la misma cuenta.
    #[test]
    fn pantalla_y_documento_se_invierten() {
        let doc = Layout3 { rev: 0, devices: vec![rect("a", -300., 120., 500., 400.)] };
        let tr = fit(&doc, 600., 300.);
        for (x, y) in [(0., 0.), (-300., 120.), (200., 520.), (33.3, -77.7)] {
            let (sx, sy) = tr.to_screen(x, y);
            let (bx, by) = tr.to_doc(sx, sy);
            // El lienzo va en f32: la vuelta es exacta hasta su precisión.
            assert!((bx - x).abs() < 1e-3 && (by - y).abs() < 1e-3, "({x},{y}) -> ({sx},{sy}) -> ({bx},{by})");
        }
    }

    /// Sin dispositivos, respaldo: escala 1 en el margen (no se divide por cero).
    #[test]
    fn fit_sin_dispositivos_no_se_rompe() {
        let tr = fit(&Layout3::default(), 400., 200.);
        assert_eq!(tr, Transform { scale: 1., ox: PAD_X, oy: PAD_Y });
    }

    /// El umbral del imán: 12 px de pantalla en unidades del documento.
    #[test]
    fn el_umbral_del_iman_sigue_a_la_escala() {
        let tr = Transform { scale: 0.5, ox: 0., oy: 0. };
        assert_eq!(tr.threshold(), 24.);
        let tr = Transform { scale: 2., ox: 0., oy: 0. };
        assert_eq!(tr.threshold(), 6.);
    }
}
