//! El texto de una tecla con la distribución ACTUAL de Windows, para
//! mandarlo al celular cuando el cursor cruza a él (`phone_cursor.rs`): el
//! teclado llega como HID y allá se quiere texto, ñ y ¿ incluidos, con las
//! teclas muertas ya compuestas (´ + a = á).
//!
//! `ToUnicodeEx` con un arreglo de estado PROPIO, guardado entre llamadas:
//! ahí anota Windows la tecla muerta en curso y compone la siguiente, sin
//! tocar el estado del teclado del sistema (que es el de la sesión, y la
//! pulsación ya la tragó el gancho de kvm). En cada llamada se reescriben
//! solo los bits de los modificadores y de Bloq Mayús con los que manda el
//! puente; el resto (la muerta, Bloq Num) queda como estaba.

use std::sync::Mutex;

use atic_core::MutexExt;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx, MAPVK_VSC_TO_VK_EX, VK_CAPITAL, VK_CONTROL, VK_MENU,
    VK_NUMLOCK, VK_RMENU, VK_SHIFT,
};

/// El arreglo de estado que `ToUnicodeEx` usa y anota entre llamadas.
static STATE: Mutex<[u8; 256]> = Mutex::new([0; 256]);

/// Nada que refrescar: en Windows la distribución se lee en cada llamada
/// (`GetKeyboardLayout`), sin hilo principal ni copia previa.
pub fn refresh_layout() {}

/// Olvida la tecla muerta en curso (al entrar o salir del celular). El
/// arreglo de estado no guarda la muerta en un bit visible, así que se
/// parte de uno limpio (con Bloq Num prendido, como siempre para el
/// teclado numérico).
pub fn reset_dead() {
    let mut state = STATE.lock_or_recover();
    *state = [0; 256];
    // Bloq Num prendido: el bit bajo es el de «prendido» en las teclas de
    // alternancia, que es el que mira `ToUnicodeEx`.
    state[VK_NUMLOCK as usize] = 1;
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
    // SAFETY: solo lectura del identificador de la distribución.
    let layout = unsafe { GetKeyboardLayout(0) };
    if layout.is_null() {
        return None;
    }
    let scancode = scan as u32 | if extended { 0x100 } else { 0 };
    // SAFETY: convierte un código de escaneo; sin precondiciones.
    let vk = unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) };
    if vk == 0 {
        return None;
    }
    let mut state = STATE.lock_or_recover();
    set_bit(&mut state, VK_SHIFT as usize, shift);
    set_bit(&mut state, VK_CONTROL as usize, false);
    set_bit(&mut state, VK_MENU as usize, alt && !altgr);
    set_bit(&mut state, VK_RMENU as usize, altgr);
    // Bloq Mayús y Bloq Num: `ToUnicodeEx` mira el bit bajo («prendido»),
    // no el de «apretada» como en los modificadores.
    state[VK_CAPITAL as usize] = u8::from(caps);
    state[VK_NUMLOCK as usize] = 1;
    let mut out = [0u16; 8];
    // SAFETY: `state` y `out` viven durante la llamada; el arreglo es el
    // propio y queda guardado para la tecla muerta siguiente.
    let written = unsafe { ToUnicodeEx(vk, scan as u32, state.as_ptr(), out.as_mut_ptr(), out.len() as i32, 0, layout) };
    if written <= 0 {
        // 0: sin carácter. Negativo: tecla muerta en espera (ya anotada en
        // el arreglo).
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
