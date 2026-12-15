//! El texto de una tecla con la distribución ACTUAL del Mac, para mandarlo
//! al celular cuando el cursor cruza a él (`phone_cursor.rs`): el teclado
//! llega como HID y allá se quiere texto, ñ y ¿ incluidos, con las teclas
//! muertas ya compuestas (´ + a = á).
//!
//! La distribución se lee con TIS (`TISCopyCurrentKeyboardLayoutInputSource`)
//! y se guarda copiada: TIS pide el hilo principal, así que
//! [`refresh_layout`] (que la pill llama desde su tick, en el hilo de la
//! ventana) la refresca y [`text_for`] solo usa la copia, desde cualquier
//! hilo. El estado de tecla muerta de `UCKeyTranslate` vive entre llamadas
//! aquí mismo, no en el sistema.

use std::ffi::{c_char, c_void};
use std::sync::Mutex;

use atic_core::MutexExt;

/// La copia de la distribución vigente (`kTISPropertyUnicodeKeyLayoutData`).
static LAYOUT: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// El estado de tecla muerta de `UCKeyTranslate`, entre llamadas.
static DEAD: Mutex<u32> = Mutex::new(0);

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, property: *const c_void) -> *const c_void;
    fn UCKeyTranslate(
        layout_data: *const u8,
        virtual_key_code: u16,
        key_action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_string_len: usize,
        actual_string_len: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
    fn LMGetKbdType() -> u32;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceFlagsState(state: i32) -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFDataGetLength(data: *const c_void) -> usize;
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFStringCreateWithCString(alloc: *const c_void, c_str: *const c_char, encoding: u32) -> *const c_void;
}

/// `kUCKeyActionDown`.
const KEY_ACTION_DOWN: u16 = 0;
/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;
/// `kCGEventSourceStateCombinedSessionState` y la bandera de Bloq Mayús
/// (`kCGEventFlagMaskAlphaShift`).
const COMBINED: i32 = 0;
const FLAG_CAPS: u64 = 0x0001_0000;
const FLAG_SHIFT: u32 = 0x0002_0000;
const FLAG_CONTROL: u32 = 0x0004_0000;
const FLAG_OPTION: u32 = 0x0008_0000;
const FLAG_COMMAND: u32 = 0x0010_0000;

/// Refresca la copia de la distribución. Solo en el hilo principal (TIS lo
/// pide): fuera de él no hace nada. Llamarla seguido es barato y así un
/// cambio de distribución en Ajustes del sistema se nota sin reiniciar.
pub fn refresh_layout() {
    if objc2::MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: el hilo principal, y cada ref se suelta una sola vez. La
    // propiedad se lee con la fuente viva y se copia antes de soltarla.
    unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return;
        }
        let key = CFStringCreateWithCString(std::ptr::null(), c"UnicodeKeyLayoutData".as_ptr(), UTF8);
        if key.is_null() {
            CFRelease(source);
            return;
        }
        let data = TISGetInputSourceProperty(source, key);
        CFRelease(key);
        if data.is_null() {
            CFRelease(source);
            return;
        }
        let len = CFDataGetLength(data);
        let ptr = CFDataGetBytePtr(data);
        if ptr.is_null() || len == 0 {
            CFRelease(source);
            return;
        }
        // La copia se hace con la fuente viva: los bytes son de su propiedad.
        let bytes: Vec<u8> = std::slice::from_raw_parts(ptr, len).to_vec();
        CFRelease(source);
        let mut slot = LAYOUT.lock_or_recover();
        if slot.as_deref() == Some(bytes.as_slice()) {
            return;
        }
        *slot = Some(bytes);
        drop(slot);
        // Con otra distribución, la tecla muerta en curso no compone igual.
        *DEAD.lock_or_recover() = 0;
    }
}

/// El texto de la tecla HID `hid` apretada, con estos modificadores y este
/// Bloq Mayús, en la distribución guardada. `None`: sin texto (tecla sin
/// carácter, o una muerta quedando en espera de la siguiente).
pub fn text_for(hid: u16, shift: bool, alt: bool, altgr: bool, caps: bool) -> Option<String> {
    let Some(code) = atic_kvm::keys::mac_from_hid(hid) else { return None };
    let layout = LAYOUT.lock_or_recover();
    let bytes = layout.as_deref()?;
    let mut dead = DEAD.lock_or_recover();
    let mut out = [0u16; 16];
    let mut len = 0usize;
    // SAFETY: `bytes` y `out` viven durante la llamada; `dead` guarda el
    // estado entre llamadas (la composición ´ + a sale de ahí).
    let status = unsafe {
        UCKeyTranslate(
            bytes.as_ptr(),
            code,
            KEY_ACTION_DOWN,
            modifiers(shift, alt || altgr, false, false, caps),
            LMGetKbdType(),
            0,
            &mut *dead,
            out.len(),
            &mut len,
            out.as_mut_ptr(),
        )
    };
    if status != 0 || len == 0 {
        return None;
    }
    let text: String = char::decode_utf16(out[..len.min(out.len())].iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// Olvida la tecla muerta en curso (al entrar o salir del celular).
pub fn reset_dead() {
    *DEAD.lock_or_recover() = 0;
}

/// Si Bloq Mayús está prendido ahora (para partir la cuenta desde el estado
/// real al entrar al celular).
pub fn caps_on() -> bool {
    // SAFETY: consulta pura del estado de las banderas.
    (unsafe { CGEventSourceFlagsState(COMBINED) } & FLAG_CAPS) != 0
}

fn modifiers(shift: bool, option: bool, control: bool, command: bool, caps: bool) -> u32 {
    let mut state = 0u32;
    if caps {
        state |= 0x0001_0000;
    }
    if shift {
        state |= FLAG_SHIFT;
    }
    if control {
        state |= FLAG_CONTROL;
    }
    if option {
        state |= FLAG_OPTION;
    }
    if command {
        state |= FLAG_COMMAND;
    }
    state
}
