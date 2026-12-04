//! Lo que una ventana normal de GPUI necesita en Windows para parecerse a la
//! app: el ícono de Atic en la barra de tareas y en Alt+Tab, la marca en la
//! barra de arriba y los botones de ventana de Windows 11.
//!
//! La barra nativa se esconde (`appears_transparent` en `open_window`) y la
//! barra de arriba de cada vista pasa a ser la de la ventana. GPUI deja que
//! cualquier elemento haga de zona de arrastre o de botón de ventana
//! (`WindowControlArea`) y Windows se ocupa del resto: mover, ajustar a los
//! bordes, el menú de maximizar de Windows 11, minimizar y cerrar.

use std::sync::{Arc, Mutex, OnceLock};

use gpui::{div, img, prelude::*, px, Div, RenderImage, Stateful, Window, WindowControlArea};

use super::console::hsla;
use super::TEXT;

/// El ícono de la app: el `128x128.png` de Tauri.
const ICON_PNG: &[u8] = include_bytes!("../../assets/atic.png");
/// A qué tamaño se prepara para la barra: cerca del doble de lo que se ve, para
/// que al achicarlo no se pierda el trazo fino de la «a».
const LOGO_PX: u32 = 48;
/// Los primeros píxeles de arriba no son zona de arrastre: ahí se agarra el
/// borde para cambiar el alto de la ventana.
pub const TOP_EDGE: f32 = 5.0;
/// Ancho de cada botón de ventana, el de Windows 11.
const CONTROL_W: f32 = 46.0;

/// El ícono de Atic a `size` px, en RGBA.
fn icon_rgba(size: u32) -> Option<image::RgbaImage> {
    let source = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
    Some(if source.width() == size {
        source
    } else {
        image::imageops::resize(&source, size, size, image::imageops::FilterType::Lanczos3)
    })
}

/// De RGBA a BGRA con el alfa directo: es lo que quieren GPUI y `CreateIcon`.
fn bgra(image: image::RgbaImage) -> Option<image::RgbaImage> {
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    image::RgbaImage::from_raw(width, height, pixels)
}

/// El mosaico del ícono es casi del mismo negro que el fondo de la ventana y
/// se pierde: solo se vería la «a», como un círculo. Para la barra se mezcla
/// su negro hacia un mosaico un poco más claro, por luminosidad, para que los
/// bordes suavizados de la letra queden bien.
fn lighten_tile(mut image: image::RgbaImage) -> image::RgbaImage {
    const TILE: [f32; 3] = [42.0, 42.0, 40.0];
    const CREAM: [f32; 3] = [246.0, 246.0, 241.0];
    // El negro y el crema del ícono original.
    const BLACK_LUM: f32 = 12.0;
    const CREAM_LUM: f32 = 246.0;
    for pixel in image.pixels_mut() {
        let [r, g, b, _] = pixel.0;
        let lum = (r as f32 + g as f32 + b as f32) / 3.0;
        let t = ((lum - BLACK_LUM) / (CREAM_LUM - BLACK_LUM)).clamp(0.0, 1.0);
        for channel in 0..3 {
            pixel.0[channel] = (TILE[channel] + (CREAM[channel] - TILE[channel]) * t).round() as u8;
        }
    }
    image
}

/// La marca de Atic para la barra de arriba.
pub fn logo(size: f32) -> impl IntoElement {
    static LOGO: OnceLock<Mutex<Option<Arc<RenderImage>>>> = OnceLock::new();
    let slot = LOGO.get_or_init(|| {
        let buffer = icon_rgba(LOGO_PX).map(lighten_tile).and_then(bgra);
        Mutex::new(buffer.map(|buffer| Arc::new(RenderImage::new([image::Frame::new(buffer)]))))
    });
    let image = slot.lock().ok().and_then(|slot| slot.clone());
    match image {
        Some(image) => img(image).size(px(size)).flex_none().into_any_element(),
        // Sin el PNG decodificado, un cuadrado claro: la barra sigue entera.
        None => div()
            .size(px(size))
            .flex_none()
            .rounded(px(size * 0.26))
            .bg(hsla(0xe9e9e2))
            .into_any_element(),
    }
}

/// La parte de la barra que mueve la ventana (y la maximiza con doble clic).
/// Ocupa todo el espacio libre: los botones de la barra no pueden quedar
/// dentro, porque Windows tomaría el clic como el arrastre de la ventana.
///
/// `occlude` es lo que hace que funcione: la raíz de la vista toma el foco al
/// recibir un clic y, al hacerlo, le avisa a GPUI que el clic ya fue atendido;
/// entonces GPUI no deja que Windows mueva la ventana ni pulse los botones.
/// Tapada por este elemento, la raíz ni se entera.
pub fn drag(height: f32) -> Div {
    movable(div().flex_1().mt(px(TOP_EDGE)).h(px(height - TOP_EDGE))).occlude()
}

/// Píxeles a dejar libres arriba en Windows dentro de una barra que empieza a
/// `offset_y` px del borde superior de la ventana (`0` si ya está por debajo de
/// `TOP_EDGE`, p. ej. con paneles flotantes `gap = 8`).
pub fn top_inset(offset_y: f32) -> f32 {
    (TOP_EDGE - offset_y).max(0.0)
}

/// Capa de arrastre detrás de toda una barra superior: cubre cada píxel libre
/// (rellenos, huecos y el espacio arriba/abajo de los botones).
///
/// Va como **hermana** (antes) de los controles de la barra; cada botón encima
/// va envuelto con [`no_drag`] (`.occlude()`) para cortar el `hit_test` antes
/// de llegar a `WindowControlArea::Drag` en Windows y evitar `mac_titlebar` en macOS.
///
/// `edge_left` / `edge_right`: en Windows deja `TOP_EDGE` px libres en ese borde
/// exterior para que siga funcionando el redimensionado lateral de la ventana.
pub fn drag_backdrop_inset(top_inset: f32, edge_left: bool, edge_right: bool) -> Div {
    let top = if cfg!(windows) { top_inset.max(0.0) } else { 0.0 };
    let left = if cfg!(windows) && edge_left { TOP_EDGE } else { 0.0 };
    let right = if cfg!(windows) && edge_right { TOP_EDGE } else { 0.0 };
    movable(div().absolute().top(px(top)).left(px(left)).right(px(right)).bottom_0()).occlude()
}

/// Atajo de [`drag_backdrop_inset`] para barras interiores (sin borde exterior lateral).
pub fn drag_backdrop(top_inset: f32) -> Div {
    drag_backdrop_inset(top_inset, false, false)
}

/// Envuelve un control interactivo encima de [`drag_backdrop`] para que reciba
/// clics y hover sin activar el arrastre de la ventana.
pub fn no_drag(el: impl IntoElement) -> Div {
    div().flex_none().occlude().child(el)
}

/// Lo que hace de barra de título: el espacio libre de `drag` y también lo
/// que solo se lee en la barra (el logo, el nombre de la app, el título de
/// una conversación). Arrastrarlo mueve la ventana y el doble clic hace lo
/// de la barra nativa.
pub fn movable(el: Div) -> Div {
    el.window_control_area(WindowControlArea::Drag).when(cfg!(target_os = "macos"), mac_titlebar)
}

/// En macOS: arrastrar mueve la ventana (`win::start_move`) y el doble clic
/// hace lo que diga Ajustes del Sistema (Escritorio y Dock → «Doble clic en
/// la barra de título»: acercar, minimizar o nada). AppKit no lo ve: la vista
/// de GPUI tapa la barra nativa. En Windows lo hace el sistema con
/// `WindowControlArea::Drag`.
fn mac_titlebar(el: Div) -> Div {
    el.on_mouse_down(gpui::MouseButton::Left, |event: &gpui::MouseDownEvent, window: &mut Window, _| {
        if event.click_count == 2 {
            window.titlebar_double_click();
        } else {
            #[cfg(target_os = "macos")]
            crate::win::start_move(window);
        }
    })
}

/// Lo que ocupan los semáforos de macOS (cerrar, minimizar y pantalla
/// completa) a la izquierda de la barra de arriba; en Windows, nada.
pub const LIGHTS_W: f32 = if cfg!(target_os = "macos") { 72.0 } else { 0.0 };

/// El alto libre arriba de una barra lateral angosta (el riel de Atic Code):
/// en macOS ahí van los semáforos.
pub const RAIL_TOP: f32 = if cfg!(target_os = "macos") { 40.0 } else { 12.0 };

/// El hueco de los semáforos al principio de la barra de arriba.
pub fn lights() -> Div {
    movable(div().flex_none().w(px(LIGHTS_W)).h_full())
}

/// La barra de título de una ventana normal: sin la nativa (la barra de cada
/// vista hace de barra de título) y, en macOS, con los semáforos centrados en
/// una barra de `bar_h`.
pub fn titlebar(title: &str, bar_h: f32) -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        title: Some(title.to_string().into()),
        appears_transparent: true,
        traffic_light_position: cfg!(target_os = "macos").then(|| gpui::point(px(14.), px(((bar_h - 14.) / 2.).max(6.)))),
    }
}

/// Minimizar, maximizar y cerrar, a ras de la esquina de arriba a la derecha.
/// Windows hace la acción; aquí solo se dibujan. En macOS no van: están los
/// semáforos nativos a la izquierda.
pub fn controls(maximized: bool, height: f32) -> impl IntoElement {
    match crate::theme::expressive() {
        Some(t) if !cfg!(target_os = "macos") => controls_m3(maximized, height, t).into_any_element(),
        _ => controls_colored(maximized, height, hsla(TEXT), hsla(0x2a2a28)).into_any_element(),
    }
}

/// Como `controls`, en M3 Expressive: cada botón ocupa lo mismo (el clic lo
/// sigue atendiendo Windows), pero al pasar el mouse se ve la capa de estado
/// redonda de un botón de ícono de M3 en vez del rectángulo de Windows 11.
fn controls_m3(maximized: bool, height: f32, t: crate::code::style::Tokens) -> impl IntoElement {
    let max_glyph = if maximized { "\u{E923}" } else { "\u{E922}" };
    div()
        .flex()
        .flex_none()
        .h(px(height))
        .child(control_m3("win-min", "\u{E921}", WindowControlArea::Min, height, false, t))
        .child(control_m3("win-max", max_glyph, WindowControlArea::Max, height, false, t))
        .child(control_m3("win-close", "\u{E8BB}", WindowControlArea::Close, height, true, t))
}

fn control_m3(
    id: &'static str,
    glyph: &'static str,
    area: WindowControlArea,
    height: f32,
    danger: bool,
    t: crate::code::style::Tokens,
) -> Stateful<Div> {
    let layer = t.text.opacity(0.08);
    div()
        .id(id)
        .group(id)
        .w(px(CONTROL_W))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .window_control_area(area)
        .occlude()
        .child(
            div()
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(gpui_m3::corner::FULL)
                .font_family(crate::fonts::ICONS)
                .text_size(px(10.))
                .text_color(t.muted)
                .group_hover(id, move |el| {
                    // Cerrar se enciende con el color de error; el panel se lee
                    // encima en los dos temas.
                    if danger {
                        el.bg(t.bad).text_color(t.pane)
                    } else {
                        el.bg(layer).text_color(t.text)
                    }
                })
                .child(glyph),
        )
}

/// Como `controls`, con los colores de quien los pone (Atic Code tiene sus
/// propios estilos y modos).
pub fn controls_colored(maximized: bool, height: f32, text: gpui::Hsla, hover: gpui::Hsla) -> impl IntoElement {
    if cfg!(target_os = "macos") {
        return div().into_any_element();
    }
    // Los glifos de «Segoe Fluent Icons», la fuente de íconos de Windows 11.
    let max_glyph = if maximized { "\u{E923}" } else { "\u{E922}" };
    div()
        .flex()
        .flex_none()
        .h(px(height))
        .child(control("win-min", "\u{E921}", WindowControlArea::Min, height, false, text, hover))
        .child(control("win-max", max_glyph, WindowControlArea::Max, height, false, text, hover))
        .child(control("win-close", "\u{E8BB}", WindowControlArea::Close, height, true, text, hover))
        .into_any_element()
}

fn control(
    id: &'static str,
    glyph: &'static str,
    area: WindowControlArea,
    height: f32,
    danger: bool,
    text: gpui::Hsla,
    hover: gpui::Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(CONTROL_W))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .font_family(crate::fonts::ICONS)
        .text_size(px(10.))
        .text_color(text)
        .hover(move |el| {
            if danger {
                el.bg(hsla(0xc42b1c)).text_color(hsla(0xffffff))
            } else {
                el.bg(hover)
            }
        })
        .window_control_area(area)
        .occlude()
        .child(glyph)
}

/// Lo que se le hace a la ventana una vez creada: el ícono de Atic para la
/// barra de tareas y Alt+Tab, y sin el filo que Windows 11 le pinta alrededor.
#[cfg(windows)]
pub fn setup(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIcon, SendMessageW, ICON_BIG, ICON_SMALL, WM_SETICON,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    for (size, which) in [(32u32, ICON_SMALL), (64, ICON_BIG)] {
        let Some(pixels) = icon_rgba(size).and_then(bgra) else {
            continue;
        };
        // Máscara AND vacía: el alfa de los 32 bits es el que manda.
        let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
        let icon = unsafe {
            CreateIcon(None, size as i32, size as i32, 1, 32, mask.as_ptr(), pixels.as_raw().as_ptr())
        };
        if let Ok(icon) = icon {
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                );
            }
        }
    }
    unsafe {
        let none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &none as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(not(windows))]
pub fn setup(_: &Window) {}

/// Con `false`, Windows 11 deja de redondear la ventana (sus esquinas son de 8 px y no se
/// pueden agrandar): la ventana, transparente, dibuja las suyas. Su sombra también se
/// quita: DWM la dibuja rectangular y se veía como un marco cuadrado detrás de la esquina.
#[cfg(windows)]
pub fn set_system_corners(window: &Window, round: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_USEWINDOWSTYLE, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    let preference = if round { DWMWCP_DEFAULT } else { DWMWCP_DONOTROUND };
    let policy = if round { DWMNCRP_USEWINDOWSTYLE } else { DWMNCRP_DISABLED };
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &preference as *const _ as *const _, std::mem::size_of_val(&preference) as u32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_NCRENDERING_POLICY, &policy as *const _ as *const _, std::mem::size_of_val(&policy) as u32);
    }
}

#[cfg(not(windows))]
pub fn set_system_corners(_: &Window, _: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_inset_respeta_borde_superior_en_ventanas_pegadas_y_flotantes() {
        assert_eq!(top_inset(0.0), TOP_EDGE);
        assert_eq!(top_inset(3.0), 2.0);
        assert_eq!(top_inset(8.0), 0.0);
    }
}

