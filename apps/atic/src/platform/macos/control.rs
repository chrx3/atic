//! Lo que el celular controla del Mac: el volumen, silenciar, bloquear la
//! pantalla, pasar diapositivas y suspender (`PcCommand`), y el panel táctil y
//! el teclado (`InputEvent`).
//!
//! El volumen va por AppleScript (`osascript`), que no pide permisos. Lo demás
//! son eventos de `CGEvent` a la app del frente, con el permiso de
//! Accesibilidad que la pill ya tiene para pegar.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use super::super::control::{Action, ComboKey, InputEvent, KeyModifier, MouseButton, PcKey, TouchPhase};
use crate::touch_input::{AccionToque, FaseToque, MaquinaToque};

pub fn run(action: Action) {
    match action {
        Action::VolumeUp => volume("set volume output volume ((output volume of (get volume settings)) + 6)"),
        Action::VolumeDown => volume("set volume output volume ((output volume of (get volume settings)) - 6)"),
        Action::Mute => volume("set volume output muted (not (output muted of (get volume settings)))"),
        // ⌃⌘Q: el bloqueo de pantalla del sistema.
        Action::LockScreen => key(Q, CONTROL | COMMAND),
        Action::SlideNext => key(RIGHT, 0),
        Action::SlidePrev => key(LEFT, 0),
        Action::Sleep => {
            if let Err(error) = std::process::Command::new("pmset").arg("sleepnow").spawn() {
                tracing::warn!(%error, "celular: no se pudo suspender");
            }
        }
    }
}

pub fn input(event: InputEvent) {
    match event {
        InputEvent::Move { dx, dy } => move_by(dx as f64, dy as f64),
        InputEvent::PointerTo { x, y } => pointer_to(x as f64, y as f64),
        InputEvent::Scroll { dx, dy } => scroll(dx, dy),
        InputEvent::Click { button } => {
            mouse_button(button, true);
            mouse_button(button, false);
        }
        InputEvent::Button { button, down } => mouse_button(button, down),
        InputEvent::Text { text } => type_text(&text),
        InputEvent::Key { key: pc_key } => match pc_key {
            PcKey::Home => key(115, 0),
            PcKey::Recents => {},
            PcKey::Delete => key(117, 0),
            PcKey::Enter => key(RETURN, 0),
            PcKey::Escape => key(ESCAPE, 0),
            PcKey::Backspace => key(DELETE, 0),
            PcKey::Tab => key(TAB, 0),
            PcKey::Space => key(SPACE, 0),
            PcKey::Up => key(UP, 0),
            PcKey::Down => key(DOWN, 0),
            PcKey::Left => key(LEFT, 0),
            PcKey::Right => key(RIGHT, 0),
            // El selector de apps necesita ⌘ apretado de verdad, no solo la bandera.
            PcKey::AppSwitch => chord(COMMAND_KEY, TAB, COMMAND),
            PcKey::Fullscreen => key(F, CONTROL | COMMAND),
            // F11 es «Mostrar escritorio» en Mission Control.
            PcKey::ShowDesktop => key(F11, 0),
            PcKey::BlackScreen => key(B, 0),
        },
        InputEvent::Combo { mods, key: combo } => combo_keys(&mods, &combo),
        InputEvent::Touch { id, phase, x, y, pressure } => toque(id, phase, x, y, pressure),
    }
}

/// El toque emulado (`touch_input`): macOS no tiene inyección táctil pública,
/// así que un dedo mueve el puntero y aprieta el botón izquierdo; dos dedos
/// desplazan con la rueda según su centro.
static TOQUE: Mutex<MaquinaToque> = Mutex::new(MaquinaToque::new());

fn toque(id: u32, phase: TouchPhase, x: f32, y: f32, pressure: f32) {
    let fase = match phase {
        TouchPhase::Down => FaseToque::Down,
        TouchPhase::Move => FaseToque::Move,
        TouchPhase::Up => FaseToque::Up,
        TouchPhase::Cancel => FaseToque::Cancel,
    };
    // Con la máquina tomada hasta terminar: si el vencimiento o el corte se cruzaran
    // entremedio, una subida podría salir antes que su bajada y dejar el botón pegado.
    let mut maquina = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    ejecutar(maquina.evento(id, fase, x, y, pressure, Instant::now()));
}

/// Las acciones de la máquina, en orden: primero el puntero (`HELD` ya sabe si va
/// arrastrando), después el botón o la rueda.
fn ejecutar(acciones: Vec<AccionToque>) {
    for accion in acciones {
        match accion {
            AccionToque::MoverA { x, y } => pointer_to(x as f64, y as f64),
            AccionToque::BajarIzquierdo => mouse_button(MouseButton::Left, true),
            AccionToque::SubirIzquierdo => mouse_button(MouseButton::Left, false),
            AccionToque::Rueda { dx, dy } => scroll(dx, dy),
        }
    }
}

/// Dónde está el puntero ahora (espacio de Quartz, en puntos): solo leer.
pub fn cursor_position() -> Option<(f64, f64)> {
    let at = cursor();
    (at.x.is_finite() && at.y.is_finite()).then_some((at.x, at.y))
}

/// Suelta el toque emulado y, si el botón izquierdo quedó abajo por cualquier
/// entrada del celular, también ese.
pub fn soltar_todo() {
    let mut maquina = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    ejecutar(maquina.soltar_todo());
    if HELD.load(Ordering::Relaxed) & 1 != 0 {
        mouse_button(MouseButton::Left, false);
    }
}

/// Vence el plazo del primer dedo (ver `TOQUE`): lo llama quien comparte.
pub fn tick_toque() {
    let mut maquina = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    ejecutar(maquina.tick(Instant::now()));
}

const Q: u16 = 0x0C;
const B: u16 = 0x0B;
const F: u16 = 0x03;
const RETURN: u16 = 0x24;
const TAB: u16 = 0x30;
const SPACE: u16 = 0x31;
const DELETE: u16 = 0x33;
const ESCAPE: u16 = 0x35;
const COMMAND_KEY: u16 = 0x37;
const F11: u16 = 0x67;
const LEFT: u16 = 0x7B;
const RIGHT: u16 = 0x7C;
const DOWN: u16 = 0x7D;
const UP: u16 = 0x7E;
const CONTROL: u64 = 1 << 18;
const COMMAND: u64 = 1 << 20;
const SHIFT: u64 = 1 << 17;
const OPTION: u64 = 1 << 19;
const SHIFT_KEY: u16 = 0x38;
const CONTROL_KEY: u16 = 0x3B;
const OPTION_KEY: u16 = 0x3A;

type CGEventRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGPoint,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> CGEventRef;
    fn CGEventCreateMouseEvent(source: *const c_void, kind: u32, at: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(source: *const c_void, units: u32, count: u32, wheel1: i32, ...) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, len: usize, text: *const u16);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGMainDisplayID() -> u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(object: *const c_void);
}

const HID_TAP: u32 = 0;

/// Manda el evento y lo suelta. Un evento nulo (sin permiso, sin memoria) no hace nada.
fn post(event: CGEventRef) {
    if event.is_null() {
        return;
    }
    // SAFETY: el evento viene de un `CGEventCreate…` y se suelta una sola vez.
    unsafe {
        CGEventPost(HID_TAP, event);
        CFRelease(event);
    }
}

/// La tecla con esas banderas (`CGEventFlags`), bajar y subir.
fn key(code: u16, flags: u64) {
    for down in [true, false] {
        // SAFETY: el evento se crea aquí y `post` lo manda y lo suelta.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
            if !event.is_null() {
                CGEventSetFlags(event, flags);
            }
            post(event);
        }
    }
}

/// Un modificador apretado de verdad alrededor de la tecla.
fn chord(modifier: u16, code: u16, flags: u64) {
    // SAFETY: cada evento se crea aquí y `post` lo manda y lo suelta.
    unsafe {
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), modifier, true);
        if !down.is_null() {
            CGEventSetFlags(down, flags);
        }
        post(down);
        key(code, flags);
        post(CGEventCreateKeyboardEvent(std::ptr::null(), modifier, false));
    }
}

/// Un atajo con modificadores (`Ctrl+C`, `⌘V`…): los modificadores se aprietan de
/// verdad, la tecla va con sus banderas y todo se suelta en orden inverso, siempre
/// (también si la tecla no se conoce: se aprieta y se suelta sin hacer nada en medio).
fn combo_keys(mods: &[KeyModifier], key: &ComboKey) {
    // Primary es Cmd en Mac.
    let mut held: Vec<u16> = Vec::new();
    let mut flags = 0u64;
    for modifier in mods {
        let (code, flag) = match modifier {
            KeyModifier::Ctrl => (CONTROL_KEY, CONTROL),
            KeyModifier::Alt => (OPTION_KEY, OPTION),
            KeyModifier::Shift => (SHIFT_KEY, SHIFT),
            KeyModifier::Meta | KeyModifier::Primary => (COMMAND_KEY, COMMAND),
        };
        flags |= flag;
        if !held.contains(&code) {
            held.push(code);
        }
    }
    // SAFETY: cada evento se crea aquí y `post` lo manda y lo suelta.
    unsafe {
        for code in &held {
            let down = CGEventCreateKeyboardEvent(std::ptr::null(), *code, true);
            if !down.is_null() {
                CGEventSetFlags(down, flags);
            }
            post(down);
        }
        match key {
            ComboKey::Named { key: pc_key } => {
                if let Some((code, extra)) = named_keycode(*pc_key) {
                    key_with_flags(code, flags | extra, None);
                }
            }
            ComboKey::Char { ch } => {
                // El keycode US si es una letra o un signo común (con otro teclado
                // igual llega por el Unicode que se pone abajo).
                let code = ch.chars().next().and_then(us_keycode).unwrap_or(0);
                key_with_flags(code, flags, Some(ch.as_str()));
            }
        }
        for code in held.iter().rev() {
            post(CGEventCreateKeyboardEvent(std::ptr::null(), *code, false));
        }
    }
}

/// La tecla y sus banderas propias, como en el brazo `Key` de `input`; `None`: no hace nada.
fn named_keycode(key: PcKey) -> Option<(u16, u64)> {
    Some(match key {
        PcKey::Enter => (RETURN, 0),
        PcKey::Escape => (ESCAPE, 0),
        PcKey::Backspace => (DELETE, 0),
        PcKey::Tab => (TAB, 0),
        PcKey::Space => (SPACE, 0),
        PcKey::Up => (UP, 0),
        PcKey::Down => (DOWN, 0),
        PcKey::Left => (LEFT, 0),
        PcKey::Right => (RIGHT, 0),
        PcKey::Home => (115, 0),
        PcKey::Delete => (117, 0),
        PcKey::Recents => return None,
        PcKey::AppSwitch => (TAB, COMMAND),
        PcKey::Fullscreen => (F, CONTROL | COMMAND),
        PcKey::ShowDesktop => (F11, 0),
        PcKey::BlackScreen => (B, 0),
    })
}

/// La tecla con esas banderas, bajar y subir; con `text`, además va como Unicode
/// (respaldo cuando el keycode es de la distribución US y el teclado es otro).
fn key_with_flags(code: u16, flags: u64, text: Option<&str>) {
    let units: Vec<u16> = text.map(|t| t.encode_utf16().collect()).unwrap_or_default();
    for down in [true, false] {
        // SAFETY: el evento se crea aquí y `post` lo manda y lo suelta; `units` vive durante la llamada.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
            if !event.is_null() {
                CGEventSetFlags(event, flags);
                if !units.is_empty() {
                    CGEventKeyboardSetUnicodeString(event, units.len(), units.as_ptr());
                }
            }
            post(event);
        }
    }
}

/// El keycode US de una letra, un dígito o un signo común; con otro carácter
/// igual llega por el Unicode de respaldo.
fn us_keycode(c: char) -> Option<u16> {
    Some(match c.to_ascii_lowercase() {
        'a' => 0x00, 's' => 0x01, 'd' => 0x02, 'f' => 0x03, 'h' => 0x04, 'g' => 0x05,
        'z' => 0x06, 'x' => 0x07, 'c' => 0x08, 'v' => 0x09, 'b' => 0x0B, 'q' => 0x0C,
        'w' => 0x0D, 'e' => 0x0E, 'r' => 0x0F, 'y' => 0x10, 't' => 0x11, '1' => 0x12,
        '2' => 0x13, '3' => 0x14, '4' => 0x15, '6' => 0x16, '5' => 0x17, '9' => 0x19,
        '7' => 0x1A, '-' => 0x1B, '8' => 0x1C, '0' => 0x1D, 'o' => 0x1F, 'u' => 0x20,
        'i' => 0x22, 'p' => 0x23, 'l' => 0x24, 'j' => 0x25, 'k' => 0x28, 'n' => 0x2D,
        'm' => 0x2E, ',' => 0x2B, '.' => 0x2F, '/' => 0x2C,
        _ => return None,
    })
}

/// Texto tal cual, sin pasar por la distribución del teclado. `CGEvent` lleva
/// hasta 20 unidades UTF-16 por evento.
fn type_text(text: &str) {
    let units: Vec<u16> = text.encode_utf16().collect();
    for chunk in units.chunks(20) {
        for down in [true, false] {
            // SAFETY: `chunk` vive durante la llamada y su largo es el que se pasa.
            unsafe {
                let event = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
                if !event.is_null() {
                    CGEventKeyboardSetUnicodeString(event, chunk.len(), chunk.as_ptr());
                }
                post(event);
            }
        }
    }
}

/// Los botones apretados (bit 0 izquierdo, 1 derecho, 2 el del medio), para
/// que mover sea arrastrar mientras siguen abajo.
static HELD: AtomicU8 = AtomicU8::new(0);

fn cursor() -> CGPoint {
    // SAFETY: un evento vacío solo para leer dónde está el puntero.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() {
            return CGPoint { x: 0.0, y: 0.0 };
        }
        let at = CGEventGetLocation(event);
        CFRelease(event);
        at
    }
}

/// El punto dentro de alguna pantalla: fuera de todas, el puntero se pierde.
fn clamp_to_displays(p: CGPoint) -> CGPoint {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: `ids` tiene lugar para los 16 que se piden.
    let ok = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } == 0;
    if !ok || count == 0 {
        return p;
    }
    let mut best = p;
    let mut best_d = f64::MAX;
    for &id in &ids[..count as usize] {
        // SAFETY: un id que acaba de dar el sistema.
        let r = unsafe { CGDisplayBounds(id) };
        let x = p.x.clamp(r.origin.x, r.origin.x + r.size.x - 1.0);
        let y = p.y.clamp(r.origin.y, r.origin.y + r.size.y - 1.0);
        let d = (x - p.x).powi(2) + (y - p.y).powi(2);
        if d < best_d {
            best_d = d;
            best = CGPoint { x, y };
        }
    }
    best
}

fn move_by(dx: f64, dy: f64) {
    let from = cursor();
    move_to(clamp_to_displays(CGPoint { x: from.x + dx, y: from.y + dy }));
}

/// `(x, y)` de 0 a 1 sobre la pantalla principal, la que se comparte con el celular
/// (`phone_screen.rs`): un toque en su imagen cae en el mismo punto.
fn pointer_to(x: f64, y: f64) {
    // La pantalla que ve el celular, si hay (sus límites ya van en el espacio del cursor);
    // si no, la principal.
    let (ox, oy, w, h) = match super::super::control::pointer_screen() {
        Some((x, y, w, h)) => (x as f64, y as f64, w as f64, h as f64),
        None => {
            // SAFETY: el id de la pantalla principal y sus límites, del sistema.
            let r = unsafe { CGDisplayBounds(CGMainDisplayID()) };
            (r.origin.x, r.origin.y, r.size.x, r.size.y)
        }
    };
    let to = CGPoint { x: ox + x.clamp(0.0, 1.0) * (w - 1.0), y: oy + y.clamp(0.0, 1.0) * (h - 1.0) };
    move_to(to);
}

/// El puntero a `to` (o el arrastre, con un botón apretado).
fn move_to(to: CGPoint) {
    let held = HELD.load(Ordering::Relaxed);
    // kCGEventMouseMoved, o el arrastre del botón que esté abajo.
    let (kind, button) = if held & 1 != 0 {
        (6, 0)
    } else if held & 2 != 0 {
        (7, 1)
    } else if held & 4 != 0 {
        (27, 2)
    } else {
        (5, 0)
    };
    // SAFETY: el evento se crea aquí y `post` lo manda y lo suelta.
    post(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, to, button) });
}

fn mouse_button(button: MouseButton, down: bool) {
    // (bajar, subir, número de botón) de `CGEventType` y `CGMouseButton`.
    let (bit, down_kind, up_kind, number) = match button {
        MouseButton::Left => (1, 1, 2, 0),
        MouseButton::Right => (2, 3, 4, 1),
        MouseButton::Middle => (4, 25, 26, 2),
    };
    if down {
        HELD.fetch_or(bit, Ordering::Relaxed);
    } else {
        HELD.fetch_and(!bit, Ordering::Relaxed);
    }
    let kind = if down { down_kind } else { up_kind };
    // SAFETY: el evento se crea aquí y `post` lo manda y lo suelta.
    post(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, cursor(), number) });
}

fn scroll(dx: f32, dy: f32) {
    // En píxeles; la rueda positiva sube por la página, al revés que `dy`.
    let (wy, wx) = (-dy.round() as i32, -dx.round() as i32);
    if wy == 0 && wx == 0 {
        return;
    }
    // SAFETY: dos ruedas, así que van dos valores después de `wheel1`.
    post(unsafe { CGEventCreateScrollWheelEvent(std::ptr::null(), 0, 2, wy, wx) });
}

fn volume(script: &str) {
    if let Err(error) = std::process::Command::new("osascript").args(["-e", script]).spawn() {
        tracing::warn!(%error, "celular: no se pudo cambiar el volumen");
    }
}
