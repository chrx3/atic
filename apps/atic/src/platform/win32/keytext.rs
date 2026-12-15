//! El texto de una tecla con la distribución ACTUAL de Windows, para
//! mandarlo al celular cuando el cursor cruza a él (`phone_cursor.rs`): el
//! teclado llega como HID y allá se quiere texto, ñ y ¿ incluidos, con las
//! teclas muertas ya compuestas (´ + a = á).
//!
//! `ToUnicodeEx` recibe un arreglo de estado PROPIO, con los modificadores y
//! el Bloq Mayús que manda el puente. La tecla muerta en curso la guarda
//! Windows por su cuenta (no está en ese arreglo) y la compone con la
//! siguiente; mientras el cursor está en el celular las teclas no llegan a
//! ninguna app de aquí, así que nadie más la consume. [`reset_dead`] la bota.

use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, MapVirtualKeyExW, ToUnicodeEx, MAPVK_VSC_TO_VK_EX, VK_CAPITAL, VK_CONTROL, VK_DECIMAL,
    VK_MENU, VK_NUMLOCK, VK_NUMPAD0, VK_NUMPAD1, VK_RMENU, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Quedó una tecla muerta esperando la siguiente.
static DEAD: AtomicBool = AtomicBool::new(false);

/// Nada que refrescar: en Windows la distribución se lee en cada llamada
/// (`GetKeyboardLayout`), sin hilo principal ni copia previa.
pub fn refresh_layout() {}

/// Olvida la tecla muerta en curso (al entrar o salir del celular): un
/// espacio la consume y se bota lo que salga.
pub fn reset_dead() {
    if !DEAD.swap(false, Ordering::Relaxed) {
        return;
    }
    let layout = layout();
    let state = [0u8; 256];
    let mut out = [0u16; 8];
    // SAFETY: `state` y `out` viven durante la llamada.
    unsafe { ToUnicodeEx(VK_SPACE as u32, 0x39, state.as_ptr(), out.as_mut_ptr(), out.len() as i32, 0, layout) };
}

/// La distribución de la ventana en la que se estaba escribiendo: cada hilo
/// tiene la suya y la de este (que no es de una ventana) no sigue los cambios.
fn layout() -> windows_sys::Win32::UI::Input::KeyboardAndMouse::HKL {
    // SAFETY: consultas puras; sin ventana al frente el hilo es 0, el propio.
    unsafe { GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut())) }
}

/// Si Bloq Mayús está prendido ahora (para partir la cuenta desde el estado
/// real al entrar al celular).
pub fn caps_on() -> bool {
    // SAFETY: consulta pura.
    (unsafe { GetKeyState(VK_CAPITAL as i32) } & 1) != 0
}

/// El texto de la tecla HID `hid` apretada, con estos modificadores y este
/// Bloq Mayús, en la distribución vigente. `None`: sin texto (tecla sin
/// carácter, o una muerta quedando en espera de la siguiente).
pub fn text_for(hid: u16, shift: bool, alt: bool, altgr: bool, caps: bool) -> Option<String> {
    let (scan, extended) = atic_kvm::keys::windows_from_hid(hid)?;
    // Alt solo es de atajos: en Windows no escribe nada.
    if alt && !altgr {
        return None;
    }
    let layout = layout();
    if layout.is_null() {
        return None;
    }
    let scancode = scan as u32 | if extended { 0xE000 } else { 0 };
    // SAFETY: convierte un código de escaneo; sin precondiciones.
    let vk = match hid {
        // El teclado numérico siempre escribe números: por el código de
        // escaneo saldrían Inicio, flechas y demás.
        0x59..=0x61 => VK_NUMPAD1 as u32 + (hid - 0x59) as u32,
        0x62 => VK_NUMPAD0 as u32,
        0x63 => VK_DECIMAL as u32,
        _ => unsafe { MapVirtualKeyExW(scancode, MAPVK_VSC_TO_VK_EX, layout) },
    };
    if vk == 0 {
        return None;
    }
    let mut state = [0u8; 256];
    set_bit(&mut state, VK_SHIFT as usize, shift);
    // Alt Gr es Ctrl + Alt para las distribuciones que lo usan.
    set_bit(&mut state, VK_CONTROL as usize, altgr);
    set_bit(&mut state, VK_MENU as usize, altgr);
    set_bit(&mut state, VK_RMENU as usize, altgr);
    // Bloq Mayús y Bloq Num: `ToUnicodeEx` mira el bit bajo («prendido»),
    // no el de «apretada» como en los modificadores.
    state[VK_CAPITAL as usize] = u8::from(caps);
    state[VK_NUMLOCK as usize] = 1;
    let mut out = [0u16; 8];
    // SAFETY: `state` y `out` viven durante la llamada.
    let written = unsafe { ToUnicodeEx(vk, scan as u32, state.as_ptr(), out.as_mut_ptr(), out.len() as i32, 0, layout) };
    DEAD.store(written < 0, Ordering::Relaxed);
    if written <= 0 {
        // 0: sin carácter. Negativo: tecla muerta en espera.
        return None;
    }
    let text: String = char::decode_utf16(out[..(written as usize).min(out.len())].iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// Prende o apaga el bit de estado de una tecla virtual.
fn set_bit(state: &mut [u8; 256], vk: usize, on: bool) {
    if vk < 256 {
        state[vk] = if on { 0x80 } else { 0 };
    }
}
