//! El archivo que vuela hacia la pill cuando otro equipo lo pasa por kvm.
//!
//! - Otro computador suelta archivos en el borde por donde está (arrastrados
//!   a Descargas o copiados para pegar): un ícono del formato sale de ese
//!   borde, describe un arco, se achica y aterriza en la pill, justo cuando
//!   el notch muestra «Llegó X desde Y» (la fila de `computers_notch.rs`, que
//!   no se toca: el vuelo es el aviso visual, el notch el detalle).
//! - Si llegan varios, vuela uno solo (el del primer archivo) con un contador
//!   «+N». Vale para los dos propósitos (`Drop` y `Clipboard`): lo copiado no
//!   abre el notch, así que el vuelo es su único aviso.
//! - Vive en una ventana `PopUp` chica que cubre solo el recorrido
//!   (`cross_overlay.rs`: `open_popup`, `screens`, `desk_of`, `edge_global`),
//!   con los clics pasantes y sin foco, y se cierra sola al aterrizar. El
//!   destino es la posición real de la marca (`Pill::fly_dest` en `main.rs`).
//! - Con movimiento reducido no hay vuelo (queda el resaltado del notch).
//!
//! El progreso sale del tiempo desde que llegó (`FlyEvent::at`), como el
//! cruce: abrir la ventana a mitad del vuelo lo muestra en su punto. Todo lo
//! afinable va por `num("fly.*", …)` (`tweak.rs`), para moverlo en vivo con
//! `tweaks.json` sin compilar.
//!
//! Para revisarlo sin el otro equipo: `PILL_FLY_DEMO=1` repite un vuelo cada
//! 6 s con formatos rotativos (`demo`, la pill la llama en su sondeo).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use atic_kvm::Side;
use gpui::{div, prelude::*, px, svg, App, Context, FontWeight, Hsla, Window};

use crate::anim::{ease_smooth_out, lerp, segment};
use crate::computers;
use crate::tweak::num;

/// El vuelo ya terminó y la ventana se puede cerrar: el recorrido más un
/// respiro para que el último cuadro pinte el aterrizaje.
fn total_secs() -> f32 {
    num("fly.secs", 1.0).clamp(0.3, 2.0)
}

/// El formato del archivo que vuela: un ícono por familia, cada una con su
/// forma y su color (ver `palette` y `shape_of`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Image,
    Video,
    Audio,
    Doc,
    Sheet,
    Slides,
    Archive,
    Code,
    Folder,
    Binary,
    Other,
}

/// El vuelo de un archivo hacia la pill: de qué borde sale, a qué altura,
/// qué formato, cuántos llegaron y cuándo. Lo llena `computers.rs` al llegar
/// `Event::FilesReceived`; lo lee `sync`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlyEvent {
    pub seq: u64,
    pub side: Side,
    /// La altura sobre el borde, en milésimas del largo (0 a 1000).
    pub along_permille: u16,
    pub kind: FileKind,
    /// Lo que dice el ícono («PDF», «XLSX»…; vacío si lleva dibujo).
    pub label: String,
    /// Cuántos archivos llegaron (el contador muestra `count - 1`).
    pub count: usize,
    pub at: Instant,
}

/// El formato por su extensión (en minúsculas o no: `.PDF` vale). `""` es sin
/// extensión. `tar.gz` llega como `gz`: igual es comprimido.
pub fn kind_of(ext: &str) -> FileKind {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => FileKind::Pdf,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "heif" | "avif" | "bmp" | "tif" | "tiff" | "svg" | "ico" => {
            FileKind::Image
        }
        "mp4" | "mov" | "mkv" | "webm" | "m4v" | "avi" | "mpeg" | "mpg" | "wmv" | "flv" | "mts" | "m2ts" | "3g2" => FileKind::Video,
        "mp3" | "wav" | "m4a" | "ogg" | "oga" | "flac" | "aac" | "opus" | "qta" | "weba" | "m4b" | "mka" | "aiff" | "aif" | "aifc"
        | "caf" | "amr" | "wma" | "mid" | "midi" => FileKind::Audio,
        "doc" | "docx" | "odt" | "txt" | "md" | "markdown" | "rst" | "rtf" | "pages" | "tex" | "log" => FileKind::Doc,
        "xls" | "xlsx" | "csv" | "tsv" | "numbers" | "ods" => FileKind::Sheet,
        "ppt" | "pptx" | "key" | "odp" | "pps" | "ppsx" => FileKind::Slides,
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "tgz" | "tbz" | "txz" => FileKind::Archive,
        "rs" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "py" | "rb" | "go" | "java" | "c" | "h" | "hpp" | "cpp"
        | "cc" | "cs" | "swift" | "kt" | "kts" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "htm" | "css"
        | "scss" | "sass" | "less" | "vue" | "svelte" | "php" | "sql" | "sh" | "bash" | "zsh" | "lua" | "r" | "dart"
        | "ex" | "exs" | "heex" | "hs" | "ml" | "mli" | "scala" | "pl" | "pm" | "ini" | "cfg" | "env" | "lock" | "gradle" => {
            FileKind::Code
        }
        "dmg" | "pkg" | "exe" | "msi" | "app" | "deb" | "rpm" | "apk" | "bin" | "run" | "msu" | "appx" => FileKind::Binary,
        _ => FileKind::Other,
    }
}

/// El formato por el nombre del archivo: la carpeta va antes que la
/// extensión (una carpeta que se llame `fotos.jpg` sigue siendo carpeta).
pub fn kind_of_name(file_name: &str, is_dir: bool) -> FileKind {
    if is_dir {
        return FileKind::Folder;
    }
    let ext = Path::new(file_name).extension().and_then(|e| e.to_str()).unwrap_or_default();
    kind_of(ext)
}

/// Lo que dice el ícono: el `PDF` fijo, la extensión en mayúsculas (a lo más
/// 4 letras) o nada si el formato lleva dibujo (foto, video, audio,
/// carpeta) o no tiene extensión.
pub fn label_for(kind: FileKind, file_name: &str) -> Option<String> {
    if kind == FileKind::Pdf {
        return Some("PDF".to_string());
    }
    if matches!(kind, FileKind::Image | FileKind::Video | FileKind::Audio | FileKind::Folder) {
        return None;
    }
    let ext: String =
        Path::new(file_name).extension().and_then(|e| e.to_str()).unwrap_or_default().chars().take(4).collect();
    (!ext.is_empty()).then(|| ext.to_ascii_uppercase())
}

/// El contador del ícono: cuántos más llegaron además del primero (`None`
/// si vino uno solo; a lo más «+99»).
pub fn badge_text(extra: usize) -> Option<String> {
    match extra {
        0 => None,
        n if n <= 99 => Some(format!("+{n}")),
        _ => Some("+99".to_string()),
    }
}

/// Dónde va el ícono a `u` (0 sale, 1 aterriza) en la cuadrática que une
/// `start` y `end` pasando por `ctrl`.
pub fn quad_pos(start: (f32, f32), ctrl: (f32, f32), end: (f32, f32), u: f32) -> (f32, f32) {
    let v = 1.0 - u;
    (
        v * v * start.0 + 2.0 * v * u * ctrl.0 + u * u * end.0,
        v * v * start.1 + 2.0 * v * u * ctrl.1 + u * u * end.1,
    )
}

/// El avance sobre la curva a `x` del tiempo (0 a 1): sale rápido y frena al
/// aterrizar (entrada corta, salida más rápida).
pub fn travel_u(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x) * (1.0 - x)
}

/// Qué tan grande se ve el ícono a `x` del tiempo: un salto de salida
/// (resorte) y después se achica hasta poco más de la mitad al aterrizar.
pub fn icon_scale(x: f32) -> f32 {
    let pop = 1.0 + 0.35 * (1.0 - segment(x, 0.0, 0.15));
    lerp(pop, 0.55, ease_smooth_out(segment(x, 0.08, 0.92)))
}

/// Qué tan visible va a `x` del tiempo: aparece en seguida y se funde al
/// entrar a la pill.
pub fn fly_alpha(x: f32) -> f32 {
    segment(x, 0.0, 0.06) * (1.0 - segment(x, 0.9, 0.1))
}

/// El rebote del aterrizaje a `u` del recorrido (0 a 1 y de vuelta a 0): se
/// multiplica por `num("fly.bounce", …)` en la dirección de llegada.
pub fn bounce_off(u: f32) -> f32 {
    (std::f32::consts::PI * segment(u, 0.8, 0.2)).sin().max(0.0)
}

/// El punto de control del arco: el medio levantado `arc` px hacia el
/// interior del escritorio. Si el arco se saldría, se levanta para el otro
/// lado; si tampoco cabe, va recto por el medio.
pub fn arc_ctrl(start: (f32, f32), end: (f32, f32), arc: f32, desk: (f32, f32, f32, f32)) -> (f32, f32) {
    let mid = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let len = dx.hypot(dy);
    if len < 1.0 || arc <= 0.0 {
        return mid;
    }
    let (px, py) = (-dy / len, dx / len);
    let (up, down) = ((mid.0 + px * arc, mid.1 + py * arc), (mid.0 - px * arc, mid.1 - py * arc));
    // Hacia arriba primero: el arco se ve mejor por encima del recorrido.
    let up_first = if up.1 <= down.1 { [up, down] } else { [down, up] };
    let (x, y, w, h) = desk;
    let margin = 40.0;
    up_first
        .into_iter()
        .find(|(cx, cy)| *cx >= x + margin && *cx <= x + w - margin && *cy >= y + margin && *cy <= y + h - margin)
        .unwrap_or(mid)
}

/// La ventana del vuelo: lo justo para el recorrido (los tres puntos) con
/// `pad` a cada lado para el ícono, la estela y el contador. El recorrido
/// nunca sale de acá: la curva vive dentro del casco de sus tres puntos.
pub fn fly_rect(start: (f32, f32), ctrl: (f32, f32), end: (f32, f32), pad: f32) -> (f32, f32, f32, f32) {
    let x0 = start.0.min(ctrl.0).min(end.0) - pad;
    let y0 = start.1.min(ctrl.1).min(end.1) - pad;
    let x1 = start.0.max(ctrl.0).max(end.0) + pad;
    let y1 = start.1.max(ctrl.1).max(end.1) + pad;
    (x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
}

/// La forma de cada formato (contraste de formas de M3 Expressive: el vuelo
/// es el héroe, una sola forma especial entre rectángulos).
fn shape_of(kind: FileKind) -> gpui_m3::ShapeName {
    match kind {
        FileKind::Pdf => gpui_m3::ShapeName::Fan,
        FileKind::Image => gpui_m3::ShapeName::Cookie12,
        FileKind::Video => gpui_m3::ShapeName::Oval,
        FileKind::Audio => gpui_m3::ShapeName::Circle,
        FileKind::Doc => gpui_m3::ShapeName::Arch,
        FileKind::Sheet => gpui_m3::ShapeName::Square,
        FileKind::Slides => gpui_m3::ShapeName::ClamShell,
        FileKind::Archive => gpui_m3::ShapeName::PixelCircle,
        FileKind::Code => gpui_m3::ShapeName::PixelTriangle,
        FileKind::Folder => gpui_m3::ShapeName::Bun,
        FileKind::Binary => gpui_m3::ShapeName::Diamond,
        FileKind::Other => gpui_m3::ShapeName::Cookie4,
    }
}

/// El dibujo dentro del ícono, si el formato lleva uno en vez de texto.
fn icon_for(kind: FileKind, label: &str) -> Option<&'static str> {
    match (kind, label.is_empty()) {
        (FileKind::Image, _) => Some("icons/image.svg"),
        (FileKind::Video, _) => Some("icons/video.svg"),
        (FileKind::Audio, _) => Some("icons/audio-lines.svg"),
        (FileKind::Folder, _) => Some("icons/folder.svg"),
        (_, true) => Some("icons/file.svg"),
        _ => None,
    }
}

/// El par fondo y letra de cada formato: los roles `*_container` con sus
/// `on_*_container`, que se leen en claro y oscuro. En Atic (sin esquema del
/// contenido) se aproximan con fijos sobre el panel oscuro de siempre.
fn colors(kind: FileKind, scheme: Option<gpui_m3::Scheme>) -> (Hsla, Hsla) {
    if let Some(s) = scheme {
        return match kind {
            FileKind::Pdf => (s.error_container, s.on_error_container),
            FileKind::Image => (s.tertiary_container, s.on_tertiary_container),
            FileKind::Video => (s.secondary_container, s.on_secondary_container),
            FileKind::Audio => (s.secondary_container, s.on_secondary_container),
            FileKind::Doc => (s.primary_container, s.on_primary_container),
            FileKind::Sheet => (s.tertiary_container, s.on_tertiary_container),
            FileKind::Slides => (s.secondary_container, s.on_secondary_container),
            FileKind::Archive => (s.primary_container, s.on_primary_container),
            FileKind::Code => (s.primary_container, s.on_primary_container),
            FileKind::Folder => (s.tertiary_container, s.on_tertiary_container),
            FileKind::Binary | FileKind::Other => (s.surface_container_high, s.on_surface),
        };
    }
    use gpui::rgb;
    let pair = |bg: u32, fg: u32| (rgb(bg).into(), rgb(fg).into());
    match kind {
        FileKind::Pdf => pair(0xc04738, 0xffffff),
        FileKind::Image => pair(0x2e7d4f, 0xffffff),
        FileKind::Video => pair(0x4a6fa5, 0xffffff),
        FileKind::Audio => pair(0x7a5ea8, 0xffffff),
        FileKind::Doc => pair(0x2f6f9e, 0xffffff),
        FileKind::Sheet => pair(0x2e7d4f, 0xffffff),
        FileKind::Slides => pair(0xb98114, 0x1c1b18),
        FileKind::Archive => pair(0x6b6a62, 0xffffff),
        FileKind::Code => pair(0x3f5a8a, 0xffffff),
        FileKind::Folder => pair(0xc99a2c, 0x1c1b18),
        FileKind::Binary => pair(0x55554e, 0xffffff),
        FileKind::Other => pair(0x3a3a38, 0xf0f0ea),
    }
}

/// El vuelo en una ventana chica que cubre solo el recorrido, del borde de
/// origen al destino en la pill. Se cierra sola al aterrizar (`tick`).
pub struct FlyView {
    start: (f32, f32),
    ctrl: (f32, f32),
    end: (f32, f32),
    since: Instant,
    total: f32,
    kind: FileKind,
    label: String,
    extra: usize,
    base: f32,
}

impl FlyView {
    fn done(&self) -> bool {
        self.since.elapsed().as_secs_f32() >= self.total
    }

    /// El ícono a `x` del tiempo con `alpha`, en coordenadas de la ventana:
    /// la forma del formato con su texto o dibujo, y el contador si hay más.
    fn icon(&self, x: f32, alpha: f32, badge: bool, scheme: Option<gpui_m3::Scheme>) -> gpui::AnyElement {
        let u = travel_u(x);
        let mut pos = quad_pos(self.start, self.ctrl, self.end, u);
        // El rebote del aterrizaje, en la dirección de llegada.
        let (dx, dy) = (self.end.0 - self.ctrl.0, self.end.1 - self.ctrl.1);
        let len = dx.hypot(dy);
        if len > 1.0 {
            let off = bounce_off(u) * num("fly.bounce", 14.0);
            pos.0 += dx / len * off;
            pos.1 += dy / len * off;
        }
        let s = (self.base * icon_scale(x)).max(1.0);
        let (mut bg, mut fg) = colors(self.kind, scheme);
        bg.a = (bg.a * alpha).clamp(0.0, 1.0);
        fg.a = (fg.a * alpha).clamp(0.0, 1.0);
        let content = match icon_for(self.kind, &self.label) {
            Some(path) => div().child(svg().path(crate::icons::themed(path)).size(px(s * 0.44)).text_color(fg)),
            None => div()
                .text_size(px((s * 0.26).max(9.0)))
                .line_height(px(s * 0.3))
                .font_weight(FontWeight::SEMIBOLD)
                .font_family(crate::fonts::UI)
                .text_color(fg)
                .child(self.label.clone()),
        }
        .into_any_element();
        let mut el = div()
            .absolute()
            .left(px(pos.0 - s / 2.0))
            .top(px(pos.1 - s / 2.0))
            .w(px(s))
            .h(px(s))
            .child(
                gpui_m3::Shape::new(shape_of(self.kind))
                    .size(px(s))
                    .color(bg)
                    .child(div().size_full().flex().items_center().justify_center().child(content)),
            );
        // El contador, arriba a la derecha del ícono (solo el que aterriza).
        if badge && self.extra > 0 {
            if let Some(text) = badge_text(self.extra) {
                let (mut bbg, mut bfg) = match scheme {
                    Some(s) => (s.error_container, s.on_error_container),
                    None => {
                        use gpui::rgb;
                        (rgb(0xc04738).into(), rgb(0xffffff).into())
                    }
                };
                bbg.a = (bbg.a * alpha).clamp(0.0, 1.0);
                bfg.a = (bfg.a * alpha).clamp(0.0, 1.0);
                el = el.child(
                    div()
                        .absolute()
                        .left(px(s - 14.0))
                        .top(px(-8.0))
                        .min_w(px(20.0))
                        .h(px(20.0))
                        .px(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(bbg)
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family(crate::fonts::UI)
                                .text_color(bfg)
                                .child(text),
                        ),
                );
            }
        }
        el.into_any_element()
    }
}

impl gpui::Render for FlyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let t = self.since.elapsed().as_secs_f32();
        let scheme = crate::pill_look::content_scheme();
        let mut root = div().size_full();
        if t < self.total {
            let x = (t / self.total).clamp(0.0, 1.0);
            // La estela: el ícono de hace un poco, más chico y apagado.
            for k in (1..=3).rev() {
                let xk = x - 0.07 * k as f32;
                if xk > 0.0 {
                    root = root.child(self.icon(xk, fly_alpha(xk) * 0.22, false, scheme));
                }
            }
            root = root.child(self.icon(x, fly_alpha(x), true, scheme));
            window.request_animation_frame();
        }
        // Los componentes de gpui-m3 toman el esquema de la pill, no el de Atic Code.
        let m3_scope = crate::pill_look::scope_m3(cx);
        root.children(m3_scope)
    }
}

/// Las ventanas del vuelo que hay abiertas.
fn flies(cx: &mut App) -> Vec<gpui::WindowHandle<FlyView>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<FlyView>()).collect()
}

/// El último vuelo que ya se atendió (`FlyEvent::seq`).
static LAST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pone el vuelo al día con Computadores: si llegó algo nuevo, abre su
/// ventana desde el borde de origen hasta `dest` (la posición real de la
/// pill, en coordenadas del escritorio). Sin destino se aterriza al centro
/// de arriba; con movimiento reducido no se abre nada.
pub fn sync(cx: &mut App, dest: Option<(f32, f32)>) {
    let Some(fly) = computers::status().received_fly else {
        return;
    };
    if fly.seq == LAST_SEQ.swap(fly.seq, Ordering::SeqCst) {
        return;
    }
    start_fly(cx, &fly, dest);
}

/// Empieza el vuelo de `fly`: una ventana chica sobre el recorrido, que
/// reemplaza a la del vuelo anterior si aún quedaba.
fn start_fly(cx: &mut App, fly: &FlyEvent, dest: Option<(f32, f32)>) {
    use crate::cross_overlay::{desk_of, edge_global, open_popup, scale_at, screens, Area};
    if crate::anim::reduced_motion() {
        return;
    }
    let total = total_secs();
    if fly.at.elapsed().as_secs_f32() >= total {
        return;
    }
    let all = screens();
    let Some(desk_native) = desk_of(&all) else {
        return;
    };
    // Todo el trazado va en píxeles lógicos (lo que dibuja la vista); la ventana se coloca en
    // nativos. En macOS la escala es 1 y no cambia nada; en Windows con 150 % se divide.
    let scale = scale_at(dest.map_or(desk_native.x + desk_native.w / 2.0, |d| d.0), dest.map_or(desk_native.y + 1.0, |d| d.1));
    let desk = Area { x: desk_native.x / scale, y: desk_native.y / scale, w: desk_native.w / scale, h: desk_native.h / scale };
    let along = f32::from(fly.along_permille) / 1000.0;
    let start = edge_global(fly.side, along, desk);
    let end = dest.map(|(x, y)| (x / scale, y / scale)).unwrap_or((desk.x + desk.w / 2.0, desk.y + 24.0));
    let arc = num("fly.arc", 120.0).clamp(0.0, 400.0);
    let ctrl = arc_ctrl(start, end, arc, (desk.x, desk.y, desk.w, desk.h));
    let base = num("fly.icon", 56.0).clamp(24.0, 120.0);
    let pad = num("fly.pad", 80.0).clamp(32.0, 200.0);
    let (x, y, w, h) = fly_rect(start, ctrl, end, pad);
    for handle in flies(cx) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    let rect = Area { x: x * scale, y: y * scale, w: w * scale, h: h * scale };
    let to_local = move |(gx, gy): (f32, f32)| (gx - x, gy - y);
    let view = FlyView {
        start: to_local(start),
        ctrl: to_local(ctrl),
        end: to_local(end),
        since: fly.at,
        total,
        kind: fly.kind,
        label: fly.label.clone(),
        extra: fly.count.saturating_sub(1),
        base,
    };
    open_popup::<FlyView>(cx, rect, scale, move |_| view);
}

/// Cierra los vuelos que ya aterrizaron, para que no quede ninguna ventana
/// de más componiéndose. La pill la llama en su sondeo.
pub fn tick(cx: &mut App) {
    for handle in flies(cx) {
        let _ = handle.update(cx, |view, window, _| {
            if view.done() {
                window.remove_window();
            }
        });
    }
}

/// `PILL_FLY_DEMO=1`: un vuelo cada 6 s con formatos rotativos, sin necesitar
/// el otro equipo. La pill la llama en su sondeo con el destino real.
pub fn demo(cx: &mut App, dest: Option<(f32, f32)>) {
    use std::sync::Mutex;
    use std::time::Duration;
    static START: Mutex<Option<Instant>> = Mutex::new(None);
    static LAST_CYCLE: AtomicU64 = AtomicU64::new(u64::MAX);
    if std::env::var_os("PILL_FLY_DEMO").is_none() {
        return;
    }
    const DEMO: [(&str, bool); 12] = [
        ("informe.pdf", false),
        ("foto.jpg", false),
        ("clip.mp4", false),
        ("nota.m4a", false),
        ("apuntes.md", false),
        ("cuentas.xlsx", false),
        ("charla.pptx", false),
        ("respaldo.zip", false),
        ("main.rs", false),
        ("carpeta", true),
        ("instalador.dmg", false),
        ("datos.xyz", false),
    ];
    const SIDES: [Side; 4] = [Side::Right, Side::Bottom, Side::Left, Side::Top];
    let started = *START.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
    let elapsed = started.elapsed().as_secs_f32();
    let cycle = (elapsed / 6.0) as u64;
    if LAST_CYCLE.swap(cycle, Ordering::SeqCst) == cycle {
        return;
    }
    let index = (cycle as usize) % DEMO.len();
    let (name, is_dir) = DEMO[index];
    let kind = kind_of_name(name, is_dir);
    let fly = FlyEvent {
        seq: u64::MAX - cycle,
        side: SIDES[(cycle as usize) % SIDES.len()],
        along_permille: [300, 500, 700][(cycle as usize) % 3],
        kind,
        label: label_for(kind, name).unwrap_or_default(),
        count: [1, 2, 4][(cycle as usize) % 3],
        at: started + Duration::from_secs_f32(cycle as f32 * 6.0),
    };
    start_fly(cx, &fly, dest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_formato_sale_de_la_extension_en_cualquier_caja() {
        assert_eq!(kind_of("pdf"), FileKind::Pdf);
        assert_eq!(kind_of("PDF"), FileKind::Pdf);
        assert_eq!(kind_of("JpG"), FileKind::Image);
        assert_eq!(kind_of("heic"), FileKind::Image);
        assert_eq!(kind_of("mp4"), FileKind::Video);
        assert_eq!(kind_of("m4a"), FileKind::Audio);
        assert_eq!(kind_of("md"), FileKind::Doc);
        assert_eq!(kind_of("xlsx"), FileKind::Sheet);
        assert_eq!(kind_of("csv"), FileKind::Sheet);
        assert_eq!(kind_of("pptx"), FileKind::Slides);
        assert_eq!(kind_of("zip"), FileKind::Archive);
        assert_eq!(kind_of("gz"), FileKind::Archive);
        assert_eq!(kind_of("rs"), FileKind::Code);
        assert_eq!(kind_of("json"), FileKind::Code);
        assert_eq!(kind_of("dmg"), FileKind::Binary);
        assert_eq!(kind_of("exe"), FileKind::Binary);
    }

    #[test]
    fn sin_extension_o_raro_es_generico_y_la_carpeta_manda() {
        assert_eq!(kind_of(""), FileKind::Other);
        assert_eq!(kind_of("xyz"), FileKind::Other);
        assert_eq!(kind_of_name("Makefile", false), FileKind::Other);
        assert_eq!(kind_of_name(".gitignore", false), FileKind::Other);
        assert_eq!(kind_of_name("fotos.jpg", true), FileKind::Folder);
        assert_eq!(kind_of_name("informe.PDF", false), FileKind::Pdf);
    }

    #[test]
    fn la_etiqueta_es_corta_y_solo_donde_toca() {
        assert_eq!(label_for(FileKind::Pdf, "informe.pdf"), Some("PDF".to_string()));
        assert_eq!(label_for(FileKind::Image, "foto.jpg"), None);
        assert_eq!(label_for(FileKind::Video, "clip.mp4"), None);
        assert_eq!(label_for(FileKind::Audio, "nota.m4a"), None);
        assert_eq!(label_for(FileKind::Folder, "carpeta"), None);
        assert_eq!(label_for(FileKind::Sheet, "cuentas.xlsx"), Some("XLSX".to_string()));
        assert_eq!(label_for(FileKind::Code, "main.rs"), Some("RS".to_string()));
        assert_eq!(label_for(FileKind::Other, "datos.xyz"), Some("XYZ".to_string()));
        assert_eq!(label_for(FileKind::Other, "Makefile"), None);
    }

    #[test]
    fn el_contador_solo_si_hay_mas_de_uno_y_acotado() {
        assert_eq!(badge_text(0), None);
        assert_eq!(badge_text(1), Some("+1".to_string()));
        assert_eq!(badge_text(2), Some("+2".to_string()));
        assert_eq!(badge_text(99), Some("+99".to_string()));
        assert_eq!(badge_text(100), Some("+99".to_string()));
    }

    #[test]
    fn el_recorrido_empieza_en_el_origen_y_termina_en_el_destino() {
        let (s, c, e) = ((0.0, 500.0), (400.0, 200.0), (800.0, 60.0));
        assert_eq!(quad_pos(s, c, e, 0.0), s);
        assert_eq!(quad_pos(s, c, e, 1.0), e);
        // A mitad de camino pasa por el promedio ponderado.
        let mid = quad_pos(s, c, e, 0.5);
        assert_eq!(mid, ((s.0 + 2.0 * c.0 + e.0) / 4.0, (s.1 + 2.0 * c.1 + e.1) / 4.0));
        // El avance es monótono y frena al final.
        let mut last = 0.0;
        for i in 1..=10 {
            let u = travel_u(i as f32 / 10.0);
            assert!(u > last && u <= 1.0, "x={i}: {u}");
            last = u;
        }
        assert_eq!(travel_u(0.0), 0.0);
    }

    #[test]
    fn el_arco_se_queda_dentro_del_escritorio() {
        let desk = (0.0, 0.0, 3000.0, 1000.0);
        let inside = |p: (f32, f32)| p.0 >= 0.0 && p.0 <= 3000.0 && p.1 >= 0.0 && p.1 <= 1000.0;
        // De cada borde al centro de arriba: el arco no se sale. Si el arco
        // no cabe (origen y destino pegados arriba), va por el medio.
        for (s, e) in [
            ((0.0, 500.0), (1500.0, 24.0)),
            ((3000.0, 500.0), (1500.0, 24.0)),
            ((1500.0, 0.0), (1500.0, 24.0)),
            ((1500.0, 1000.0), (1500.0, 24.0)),
        ] {
            assert!(inside(arc_ctrl(s, e, 120.0, desk)), "{s:?} -> {e:?}");
        }
        // Sin recorrido o sin arco, va por el medio.
        assert_eq!(arc_ctrl((100.0, 100.0), (100.0, 100.0), 120.0, desk), (100.0, 100.0));
        assert_eq!(arc_ctrl((0.0, 0.0), (100.0, 100.0), 0.0, desk), (50.0, 50.0));
    }

    #[test]
    fn la_ventana_cubre_el_recorrido_entero() {
        let (s, c, e) = ((0.0, 500.0), (400.0, 200.0), (800.0, 60.0));
        let (x, y, w, h) = fly_rect(s, c, e, 80.0);
        assert!(w > 0.0 && h > 0.0);
        for p in [s, c, e] {
            assert!(p.0 >= x && p.0 <= x + w && p.1 >= y && p.1 <= y + h, "{p:?}");
        }
        // Toda la curva muestreada queda dentro.
        for i in 0..=32 {
            let p = quad_pos(s, c, e, i as f32 / 32.0);
            assert!(p.0 >= x && p.0 <= x + w && p.1 >= y && p.1 <= y + h, "{p:?}");
        }
        // En local (restando el origen), el origen y el destino quedan dentro.
        assert!((s.0 - x) >= 0.0 && (s.0 - x) <= w);
        assert!((e.0 - x) >= 0.0 && (e.0 - x) <= w);
        assert!((s.1 - y) >= 0.0 && (s.1 - y) <= h);
        assert!((e.1 - y) >= 0.0 && (e.1 - y) <= h);
    }

    #[test]
    fn el_icono_se_achica_y_se_funde_al_aterrizar() {
        assert!((icon_scale(0.0) - 1.35).abs() < 1e-3);
        assert!((icon_scale(1.0) - 0.55).abs() < 1e-3);
        for i in 0..=20 {
            let s = icon_scale(i as f32 / 20.0);
            assert!((0.4..=1.5).contains(&s), "x={i}: {s}");
        }
        assert_eq!(fly_alpha(0.0), 0.0);
        assert!(fly_alpha(0.5) > 0.9);
        assert_eq!(fly_alpha(1.0), 0.0);
        // El rebote solo vive al final y vuelve a cero.
        assert_eq!(bounce_off(0.0), 0.0);
        assert_eq!(bounce_off(0.79), 0.0);
        assert!(bounce_off(0.9) > 0.9);
        // sin(π) no da cero exacto en coma flotante.
        assert!(bounce_off(1.0) < 1e-5);
    }
}
