//! La tecla del atajo de dictado (la X de Alt+X), sin que llegue a la app con el foco.
//!
//! El dictado se vigila sondeando el teclado (`dictation::Shortcut`): `RegisterHotKey` no
//! avisa al soltar. Sondeando, el atajo no se consumía y la X le llegaba a la app de
//! adelante: algunas (las de GPUI, las terminales) la escribían como una «x» antes del
//! texto dictado, y si se soltaba Alt un instante antes que la X, la siguiente repetición
//! llegaba como una «x» normal. Antes se enganchaba el teclado recién al detectar el
//! atajo, y la primera pulsación ya había pasado.
//!
//! Ahora un gancho `WH_KEYBOARD_LL` queda puesto mientras haya un atajo con tecla (no
//! botón del mouse): se come la tecla del atajo cuando sus modificadores están abajo, y
//! sus repeticiones y su soltar mientras dure. Como una tecla comida no cambia el estado
//! que lee `GetAsyncKeyState`, el gancho lleva el suyo (`main_down`, `take_pressed`).
//! Lo inyectado también cuenta: con el teclado de otro equipo (Computadores), el Alt+X
//! llega inyectado y tiene que dictar igual que el de este teclado.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, SetWindowsHookExW, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// La tecla del atajo (código virtual), o 0 si no hay que cuidar ninguna.
static MAIN: AtomicU32 = AtomicU32::new(0);
/// Los modificadores del atajo: bits `SHIFT`, `CTRL`, `ALT`, `WIN`.
static MODS: AtomicU32 = AtomicU32::new(0);
/// La tecla del atajo está abajo según el gancho (se comió su bajar).
static DOWN: AtomicBool = AtomicBool::new(false);
/// Se apretó desde la última vez que se miró: un toque más corto que el sondeo cuenta igual.
static PRESSED: AtomicBool = AtomicBool::new(false);
/// Cuándo llegó lo último de esa tecla (ms desde `EPOCH`): sin soltar ni repetición por un
/// rato, el soltar se perdió (pantalla segura de UAC, Ctrl+Alt+Supr).
static LAST: AtomicU64 = AtomicU64::new(0);
static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// El gancho quedó puesto.
static HOOKED: AtomicBool = AtomicBool::new(false);

const SHIFT: u32 = 1;
const CTRL: u32 = 2;
const ALT: u32 = 4;
const WIN: u32 = 8;

/// Sin repeticiones por este rato, la tecla se da por suelta. Windows repite una tecla
/// mantenida cada ≤ 400 ms después de ≤ 1 s, así que no corta un dictado mantenido.
const STALE: Duration = Duration::from_millis(2_000);

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Cuida el atajo `keys` (códigos virtuales, como `dictation::Shortcut`); con `None` o sin
/// tecla (solo botones del mouse) deja pasar todo. Barato: se llama en cada cuadro.
pub fn watch(keys: Option<&[i32]>) {
    let (main, mods) = match keys.and_then(split) {
        Some(split) => split,
        None => (0, 0),
    };
    if MAIN.swap(main, Ordering::SeqCst) != main || MODS.swap(mods, Ordering::SeqCst) != mods {
        DOWN.store(false, Ordering::SeqCst);
        PRESSED.store(false, Ordering::SeqCst);
    }
    if main == 0 {
        return;
    }
    static START: Once = Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new().name("atic-key-guard".into()).spawn(|| unsafe {
            let module = GetModuleHandleW(None).ok().map(Into::into);
            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), module, 0) {
                Ok(hook) => hook,
                Err(error) => {
                    tracing::warn!(%error, "dictado: no se pudo enganchar el teclado para el atajo");
                    return;
                }
            };
            HOOKED.store(true, Ordering::SeqCst);
            // El gancho corre en este hilo: hay que bombear mensajes.
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
            HOOKED.store(false, Ordering::SeqCst);
            let _ = UnhookWindowsHookEx(hook);
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "dictado: sin hilo para el gancho del atajo");
        }
    });
}

/// El gancho está puesto y cuida esta tecla: su estado sale de aquí, no de `GetAsyncKeyState`.
pub fn owns(vk: i32) -> bool {
    HOOKED.load(Ordering::SeqCst) && vk != 0 && MAIN.load(Ordering::SeqCst) == vk as u32
}

/// La tecla del atajo sigue abajo (con el gancho).
pub fn main_down() -> bool {
    if !DOWN.load(Ordering::SeqCst) {
        return false;
    }
    if now_ms().saturating_sub(LAST.load(Ordering::SeqCst)) > STALE.as_millis() as u64 {
        DOWN.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

/// Se apretó desde la última vez (y lo olvida).
pub fn take_pressed() -> bool {
    PRESSED.swap(false, Ordering::SeqCst)
}

/// La tecla principal y los modificadores de un atajo; `None` si no tiene tecla.
fn split(keys: &[i32]) -> Option<(u32, u32)> {
    let mut main = 0;
    let mut mods = 0;
    for &vk in keys {
        match vk {
            0x10 => mods |= SHIFT,
            0x11 => mods |= CTRL,
            0x12 => mods |= ALT,
            0x5B | 0x5C => mods |= WIN,
            // Botones del mouse: no pasan por el teclado.
            0x01..=0x06 => return None,
            vk => main = vk as u32,
        }
    }
    (main != 0).then_some((main, mods))
}

fn mods_down() -> u32 {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
    let mut mods = 0;
    if down(0x10) {
        mods |= SHIFT;
    }
    if down(0x11) {
        mods |= CTRL;
    }
    if down(0x12) {
        mods |= ALT;
    }
    if down(0x5B) || down(0x5C) {
        mods |= WIN;
    }
    mods
}

/// Una tecla sin uso (0xE8) bajada y soltada: con Alt o Win solos, su soltar abriría la
/// barra de menú de la app o el menú Inicio, porque la tecla del atajo nunca les llegó.
fn mask_modifier() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let event = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let main = MAIN.load(Ordering::SeqCst);
        // Lo inyectado se atiende igual: el teclado de otro equipo llega así. La tecla de
        // relleno (`mask_modifier`), lo único que se inyecta desde aquí, nunca es la del atajo.
        if main != 0 && event.vkCode == main {
            let message = wparam.0 as u32;
            if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
                let mods = MODS.load(Ordering::SeqCst);
                // Recién apretada con sus modificadores exactos (AltGr es Ctrl+Alt: no
                // cuenta para Alt+Q), o una repetición de la que ya se comió.
                let repeat = DOWN.load(Ordering::SeqCst);
                if repeat || mods_down() == mods {
                    LAST.store(now_ms(), Ordering::SeqCst);
                    if !repeat {
                        DOWN.store(true, Ordering::SeqCst);
                        PRESSED.store(true, Ordering::SeqCst);
                        if mods & (ALT | WIN) != 0 {
                            mask_modifier();
                        }
                    }
                    return LRESULT(1);
                }
            } else if (message == WM_KEYUP || message == WM_SYSKEYUP) && DOWN.swap(false, Ordering::SeqCst) {
                // Su bajar no llegó a nadie: su soltar tampoco.
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separa_la_tecla_de_los_modificadores() {
        assert_eq!(split(&[0x12, 0x58]), Some((0x58, ALT)));
        assert_eq!(split(&[0x11, 0x10, 0x44]), Some((0x44, CTRL | SHIFT)));
        assert_eq!(split(&[0x5B, 0x20]), Some((0x20, WIN)));
    }

    #[test]
    fn los_botones_del_mouse_no_se_cuidan() {
        assert_eq!(split(&[0x12, 0x05]), None);
        assert_eq!(split(&[0x06]), None);
        assert_eq!(split(&[0x12]), None);
    }
}
