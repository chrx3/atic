//! Lo que el celular controla de Windows: el volumen, silenciar, bloquear la
//! pantalla, pasar diapositivas y suspender (`PcCommand`), y el panel táctil y
//! el teclado (`InputEvent`). Las teclas y el mouse van con `SendInput`, como
//! el pegado.

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F11, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
    VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP, VkKeyScanW,
};

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE,
    POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_NONE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, PT_TOUCH, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_CXSCREEN, SM_CYSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION, TOUCH_MASK_PRESSURE,
};

use super::super::control::{Action, ComboKey, InputEvent, KeyModifier, MouseButton, PcKey, TouchPhase};
use crate::touch_input::{AccionToque, FaseToque, MaquinaToque};

const VK_B: VIRTUAL_KEY = 0x42;
const VK_D: VIRTUAL_KEY = 0x44;

pub fn run(action: Action) {
    match action {
        Action::VolumeUp => tap(VK_VOLUME_UP),
        Action::VolumeDown => tap(VK_VOLUME_DOWN),
        Action::Mute => tap(VK_VOLUME_MUTE),
        // Win+L por `SendInput` no bloquea: el sistema lo filtra.
        Action::LockScreen => spawn("rundll32.exe", &["user32.dll,LockWorkStation"], "bloquear la pantalla"),
        Action::SlideNext => tap(VK_RIGHT),
        Action::SlidePrev => tap(VK_LEFT),
        // `SetSuspendState` de rundll32 hiberna si la hibernación está prendida;
        // el de .NET suspende siempre.
        Action::Sleep => spawn(
            "powershell.exe",
            &[
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)",
            ],
            "suspender",
        ),
    }
}

pub fn input(event: InputEvent) {
    match event {
        // Relativo: pasa por la aceleración del mouse, como un panel táctil.
        InputEvent::Move { dx, dy } => send(&[mouse(MOUSEEVENTF_MOVE, dx.round() as i32, dy.round() as i32, 0)]),
        // Absoluto sobre la pantalla que se comparte con el celular.
        InputEvent::PointerTo { x, y } => send(&[pointer_to(x, y)]),
        InputEvent::Scroll { dx, dy } => scroll(dx, dy),
        InputEvent::Click { button } => {
            let (down, up) = button_flags(button);
            send(&[mouse(down, 0, 0, 0), mouse(up, 0, 0, 0)]);
        }
        InputEvent::Button { button, down } => {
            let (d, u) = button_flags(button);
            send(&[mouse(if down { d } else { u }, 0, 0, 0)]);
        }
        InputEvent::Text { text } => type_text(&text),
        InputEvent::Key { key: pc_key } => match pc_key {
            PcKey::Home => tap(VK_HOME),
            // La Vista de tareas de Windows: las ventanas abiertas y los escritorios.
            PcKey::Recents => chord(VK_LWIN, VK_TAB),
            PcKey::Delete => tap(VK_DELETE),
            PcKey::Enter => tap(VK_RETURN),
            PcKey::Escape => tap(VK_ESCAPE),
            PcKey::Backspace => tap(VK_BACK),
            PcKey::Tab => tap(VK_TAB),
            PcKey::Space => tap(VK_SPACE),
            PcKey::Up => tap(VK_UP),
            PcKey::Down => tap(VK_DOWN),
            PcKey::Left => tap(VK_LEFT),
            PcKey::Right => tap(VK_RIGHT),
            PcKey::AppSwitch => chord(VK_MENU, VK_TAB),
            PcKey::Fullscreen => tap(VK_F11),
            PcKey::ShowDesktop => chord(VK_LWIN, VK_D),
            PcKey::BlackScreen => tap(VK_B),
        },
        InputEvent::Combo { mods, key: combo } => combo_keys(&mods, &combo),
        InputEvent::Touch { id, phase, x, y, pressure } => toque(id, phase, x, y, pressure),
    }
}

/// El toque del celular: inyección de verdad (hasta 10 contactos) con respaldo
/// emulado. La cuenta de contactos la lleva la misma máquina de `touch_input` en
/// los dos caminos; aquí solo se traduce el retrato a `POINTER_TOUCH_INFO` (o a
/// mouse y rueda si inyectar no se pudo).
struct EstadoToque {
    maquina: MaquinaToque,
    /// `InitializeTouchInjection` ya se intentó una vez.
    iniciado: bool,
    /// Inyectar salió bien hasta ahora; si falla, se sigue emulando siempre.
    inyecta: bool,
    /// (id, x, y, presión) inyectados en la última llamada: los que ya no están
    /// salen una vez con `UP`.
    previos: Vec<(u32, f32, f32, f32)>,
    /// La última inyección: un contacto quieto hay que repetirlo (ver `REPETIR_QUIETOS`).
    ultima: Option<Instant>,
}

static TOQUE: Mutex<EstadoToque> = Mutex::new(EstadoToque {
    maquina: MaquinaToque::new(),
    iniciado: false,
    inyecta: false,
    previos: Vec::new(),
    ultima: None,
});

/// Windows da por levantado un contacto que no se repite en un rato (~100 ms): un
/// dedo quieto se vuelve a mandar cada tanto, con los mismos datos.
const REPETIR_QUIETOS: Duration = Duration::from_millis(50);

fn toque(id: u32, phase: TouchPhase, x: f32, y: f32, pressure: f32) {
    let fase = match phase {
        TouchPhase::Down => FaseToque::Down,
        TouchPhase::Move => FaseToque::Move,
        TouchPhase::Up => FaseToque::Up,
        TouchPhase::Cancel => FaseToque::Cancel,
    };
    let mut estado = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    if !estado.iniciado {
        estado.iniciado = true;
        // SAFETY: una sola vez por proceso alcanza; sin verificación visual (es
        // entrada remota, no un dedo sobre esta pantalla).
        estado.inyecta = unsafe { InitializeTouchInjection(10, TOUCH_FEEDBACK_NONE) } != 0;
        if !estado.inyecta {
            tracing::warn!("celular: InitializeTouchInjection no salió; el toque se emula con mouse");
        }
    }
    let acciones = estado.maquina.evento(id, fase, x, y, pressure, Instant::now());
    if estado.inyecta && inyectar(&mut estado, fase == FaseToque::Cancel) {
        return;
    }
    // Sin inyección (o acaba de fallar): la emulación con mouse y rueda. Los
    // contactos ya inyectados no se reinyectan (Windows los suelta solo al vencer);
    // la máquina sigue desde aquí.
    estado.inyecta = false;
    estado.previos.clear();
    ejecutar(acciones);
}

/// Manda el retrato completo de contactos (`InjectTouchInput` quiere todos, cada
/// vez): los nuevos con `DOWN`, los que siguen con `UPDATE` y los que se levantaron
/// una vez más con `UP`, o con `UP` y `CANCELED` si se canceló (sin eso, la app de
/// abajo lo leería como un toque). `false` si la llamada no salió.
fn inyectar(estado: &mut EstadoToque, cancelado: bool) -> bool {
    let contactos = estado.maquina.contactos();
    let mut infos: Vec<POINTER_TOUCH_INFO> = Vec::new();
    for contacto in &contactos {
        let ya_estaba = estado.previos.iter().any(|(previo, _, _, _)| *previo == contacto.id);
        let flags = (if ya_estaba { POINTER_FLAG_UPDATE } else { POINTER_FLAG_DOWN })
            | POINTER_FLAG_INCONTACT
            | POINTER_FLAG_INRANGE;
        infos.push(info_contacto(contacto.id, flags, contacto.x, contacto.y, contacto.pressure));
    }
    for &(id, x, y, pressure) in &estado.previos {
        if !contactos.iter().any(|c| c.id == id) {
            let flags = if cancelado { POINTER_FLAG_UP | POINTER_FLAG_CANCELED } else { POINTER_FLAG_UP };
            infos.push(info_contacto(id, flags, x, y, pressure));
        }
    }
    if infos.is_empty() {
        estado.previos.clear();
        return true;
    }
    // SAFETY: `infos` vive durante la llamada y cada estructura va completa
    // (cerada antes de llenar los campos que usa la inyección).
    let ok = unsafe { InjectTouchInput(infos.len() as u32, infos.as_ptr()) } != 0;
    if ok {
        estado.previos = contactos.iter().map(|c| (c.id, c.x, c.y, c.pressure)).collect();
        estado.ultima = Some(Instant::now());
    }
    ok
}

fn info_contacto(id: u32, flags: u32, x: f32, y: f32, pressure: f32) -> POINTER_TOUCH_INFO {
    let (px, py) = pixel_en_pantalla(x, y);
    // SAFETY: estructura de datos puros, cerada y llenada campo a campo abajo.
    let mut info: POINTER_TOUCH_INFO = unsafe { std::mem::zeroed() };
    info.pointerInfo.pointerType = PT_TOUCH;
    info.pointerInfo.pointerId = id;
    info.pointerInfo.pointerFlags = flags;
    info.pointerInfo.ptPixelLocation = POINT { x: px, y: py };
    info.touchMask = TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE;
    info.rcContact = RECT { left: px - 8, top: py - 8, right: px + 8, bottom: py + 8 };
    info.rcContactRaw = info.rcContact;
    info.orientation = 90;
    info.pressure = (pressure.clamp(0.0, 1.0) * 1024.0).round() as u32;
    info
}

/// El píxel físico de (`x`, `y`) 0..1 sobre la pantalla compartida, como
/// `pointer_to`: la compartida si hay, si no la principal.
fn pixel_en_pantalla(x: f32, y: f32) -> (i32, i32) {
    let (x, y) = (x.clamp(0.0, 1.0) as f64, y.clamp(0.0, 1.0) as f64);
    match super::super::control::pointer_screen() {
        Some((bx, by, bw, bh)) => (
            bx + (x * (bw.max(1) - 1) as f64).round() as i32,
            by + (y * (bh.max(1) - 1) as f64).round() as i32,
        ),
        None => {
            // SAFETY: `GetSystemMetrics` no tiene precondiciones.
            let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN).max(2), GetSystemMetrics(SM_CYSCREEN).max(2)) };
            ((x * (w - 1) as f64).round() as i32, (y * (h - 1) as f64).round() as i32)
        }
    }
}

/// La emulación de respaldo: las acciones de la máquina como mouse y rueda.
fn ejecutar(acciones: Vec<AccionToque>) {
    for accion in acciones {
        match accion {
            AccionToque::MoverA { x, y } => send(&[pointer_to(x, y)]),
            AccionToque::BajarIzquierdo => send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)]),
            AccionToque::SubirIzquierdo => send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]),
            AccionToque::Rueda { dx, dy } => scroll(dx, dy),
        }
    }
}

/// Dónde está el puntero ahora (píxeles físicos del escritorio virtual): solo leer.
pub fn cursor_position() -> Option<(f64, f64)> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` es un `POINT` válido para escribir.
    (unsafe { GetCursorPos(&mut point) } != 0).then_some((f64::from(point.x), f64::from(point.y)))
}

/// Suelta todo el toque: los contactos inyectados salen cancelados (cortar no es
/// tocar) y la emulación, si era el camino, suelta el botón.
pub fn soltar_todo() {
    let mut estado = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    let acciones = estado.maquina.soltar_todo();
    if estado.inyecta {
        if !estado.previos.is_empty() {
            let infos: Vec<POINTER_TOUCH_INFO> = estado
                .previos
                .iter()
                .map(|&(id, x, y, pressure)| info_contacto(id, POINTER_FLAG_UP | POINTER_FLAG_CANCELED, x, y, pressure))
                .collect();
            // SAFETY: `infos` vive durante la llamada.
            unsafe { InjectTouchInput(infos.len() as u32, infos.as_ptr()) };
            estado.previos.clear();
        }
    } else {
        ejecutar(acciones);
    }
}

/// Emulando, vence el plazo del primer dedo; inyectando, repite los contactos
/// quietos para que Windows no los suelte.
pub fn tick_toque() {
    let mut estado = TOQUE.lock().unwrap_or_else(|e| e.into_inner());
    if !estado.inyecta {
        let acciones = estado.maquina.tick(Instant::now());
        ejecutar(acciones);
    } else if !estado.previos.is_empty() && estado.ultima.is_none_or(|t| t.elapsed() >= REPETIR_QUIETOS) && !inyectar(&mut estado, false) {
        estado.inyecta = false;
        estado.previos.clear();
    }
}

fn spawn(program: &str, args: &[&str], what: &str) {
    if let Err(error) = std::process::Command::new(program).args(args).spawn() {
        tracing::warn!(%error, "celular: no se pudo {what}");
    }
}

fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

/// En píxeles, a unidades de rueda: 120 es un salto (unas 3 líneas, ~40 px).
fn scroll(dx: f32, dy: f32) {
    let wy = (-dy * 3.0).round() as i32;
    let wx = (dx * 3.0).round() as i32;
    let mut inputs = Vec::new();
    if wy != 0 {
        inputs.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, wy));
    }
    if wx != 0 {
        inputs.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, wx));
    }
    send(&inputs);
}

/// El puntero en (`x`, `y`) (0..1) de la pantalla que ve el celular. Con una sola pantalla
/// (o sin saber cuál), es la principal en 0..65535; si es otra, se pasa por el escritorio
/// virtual, que es donde `SendInput` entiende las coordenadas de varios monitores.
fn pointer_to(x: f32, y: f32) -> INPUT {
    let (x, y) = (x.clamp(0.0, 1.0) as f64, y.clamp(0.0, 1.0) as f64);
    let Some((bx, by, bw, bh)) = super::super::control::pointer_screen() else {
        return mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, (x * 65535.0).round() as i32, (y * 65535.0).round() as i32, 0);
    };
    // SAFETY: `GetSystemMetrics` no tiene precondiciones.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN) as f64,
            GetSystemMetrics(SM_YVIRTUALSCREEN) as f64,
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2) as f64,
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2) as f64,
        )
    };
    let px = bx as f64 + x * (bw.max(1) - 1) as f64;
    let py = by as f64 + y * (bh.max(1) - 1) as f64;
    mouse(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ((px - vx) / (vw - 1.0) * 65535.0).round().clamp(0.0, 65535.0) as i32,
        ((py - vy) / (vh - 1.0) * 65535.0).round().clamp(0.0, 65535.0) as i32,
        0,
    )
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn key(vk: VIRTUAL_KEY, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// La tecla, bajar y subir.
fn tap(vk: VIRTUAL_KEY) {
    send(&[key(vk, 0, 0), key(vk, 0, KEYEVENTF_KEYUP)]);
}

/// Un modificador apretado alrededor de la tecla.
fn chord(modifier: VIRTUAL_KEY, vk: VIRTUAL_KEY) {
    send(&[key(modifier, 0, 0), key(vk, 0, 0), key(vk, 0, KEYEVENTF_KEYUP), key(modifier, 0, KEYEVENTF_KEYUP)]);
}

/// Un atajo con modificadores (`Ctrl+C`, `Win+D`…): los modificadores abajo, la tecla,
/// y todo arriba en orden inverso, en un solo `SendInput` para que nada quede apretado.
fn combo_keys(mods: &[KeyModifier], combo: &ComboKey) {
    // Primary es Ctrl en Windows; cada modificador, una sola vez aunque venga repetido.
    let mut held: Vec<VIRTUAL_KEY> = Vec::new();
    for modifier in mods {
        let vk = match modifier {
            KeyModifier::Ctrl | KeyModifier::Primary => VK_CONTROL,
            KeyModifier::Alt => VK_MENU,
            KeyModifier::Shift => VK_SHIFT,
            KeyModifier::Meta => VK_LWIN,
        };
        if !held.contains(&vk) {
            held.push(vk);
        }
    }
    let mut inputs: Vec<INPUT> = held.iter().map(|vk| key(*vk, 0, 0)).collect();
    match combo {
        ComboKey::Named { key: pc_key } => {
            if let Some(vk) = named_vk(*pc_key) {
                inputs.push(key(vk, 0, 0));
                inputs.push(key(vk, 0, KEYEVENTF_KEYUP));
            }
        }
        ComboKey::Char { ch } => {
            let mut chars = ch.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if !c.is_control() {
                    push_char(&mut inputs, c);
                }
            }
        }
    }
    for vk in held.iter().rev() {
        inputs.push(key(*vk, 0, KEYEVENTF_KEYUP));
    }
    send(&inputs);
}

/// La tecla virtual de una tecla con nombre, como en el brazo `Key` de `input`;
/// `None`: no hace nada.
fn named_vk(key: PcKey) -> Option<VIRTUAL_KEY> {
    Some(match key {
        PcKey::Enter => VK_RETURN,
        PcKey::Escape => VK_ESCAPE,
        PcKey::Backspace => VK_BACK,
        PcKey::Tab => VK_TAB,
        PcKey::Space => VK_SPACE,
        PcKey::Up => VK_UP,
        PcKey::Down => VK_DOWN,
        PcKey::Left => VK_LEFT,
        PcKey::Right => VK_RIGHT,
        PcKey::Home => VK_HOME,
        PcKey::Delete => VK_DELETE,
        // Como `ShowDesktop`: aquí va solo la tecla; el Win lo pone el atajo.
        PcKey::Recents => VK_TAB,
        PcKey::AppSwitch => VK_TAB,
        PcKey::Fullscreen => VK_F11,
        PcKey::ShowDesktop => VK_D,
        PcKey::BlackScreen => VK_B,
    })
}

/// El carácter entre los modificadores: su tecla real (`VkKeyScanW`) si la hay
/// (así `Ctrl+C` usa la tecla de la `C`, sin importar mayúsculas), o Unicode.
fn push_char(inputs: &mut Vec<INPUT>, c: char) {
    // SAFETY: `VkKeyScanW` no tiene precondiciones.
    let vk = u16::try_from(c as u32).ok().and_then(|unit| {
        let scanned = unsafe { VkKeyScanW(unit) };
        (scanned != -1).then(|| (scanned as u16 & 0xFF) as VIRTUAL_KEY)
    });
    match vk {
        Some(vk) => {
            inputs.push(key(vk, 0, 0));
            inputs.push(key(vk, 0, KEYEVENTF_KEYUP));
        }
        None => {
            let mut units = [0u16; 2];
            let len = c.encode_utf16(&mut units).len();
            for unit in &units[..len] {
                inputs.push(key(0, *unit, KEYEVENTF_UNICODE));
                inputs.push(key(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
        }
    }
}

/// Texto tal cual, sin pasar por la distribución del teclado.
fn type_text(text: &str) {
    let inputs: Vec<INPUT> = text
        .encode_utf16()
        .flat_map(|unit| [key(0, unit, KEYEVENTF_UNICODE), key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
        .collect();
    send(&inputs);
}

fn send(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    // SAFETY: `inputs` vive durante la llamada y su largo es el que se pasa.
    unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
}
