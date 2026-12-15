//! Lo que depende del sistema operativo, separado del resto de la pill.
//!
//! Hay dos: Windows (`win32/`) y macOS (`macos/`). Cada una tiene
//! los mismos módulos y las mismas funciones públicas, y se elige aquí con
//! `cfg`. El resto de la pill los usa como `crate::win`, `crate::paste`, etc.
//!
//! El contrato, módulo por módulo:
//!
//! - `win`: el overlay sobre la ventana de GPUI. Siempre encima sin robar el
//!   foco (`Overlay::attach`, `keep_topmost`, `set_focusable`), dejar pasar
//!   los clics fuera de la pill (`set_passthrough`), ocultarse de las
//!   capturas (`exclude_from_capture`), si se ve (`on_screen`), los
//!   monitores (`Screen`, `move_to`, `cover`), los menús de la app activa (`app_menus`, solo en Mac) y el
//!   cursor y teclas globales (`cursor`, `set_cursor`, `left_button_down`,
//!   `space_down`).
//! - `glass`: el vidrio esmerilado detrás de la pill (`Glass`, `Shape`,
//!   `enabled`, `backdrop_available`). En Mac, `NSVisualEffectView`.
//! - `paste`: la ventana destino y pegar en ella (`foreground_target`,
//!   `target_under_cursor`, `force_foreground`, `send_paste_chord`). En Mac,
//!   Cmd+V con CGEvent y permisos de accesibilidad.
//! - `hotkeys`: los atajos globales de `config.json` (`spawn` y `Action`).
//! - `drag`: arrastrar texto, imágenes y archivos hacia otras apps.
//! - `ocr`: leer el texto de una captura (`recognize`, `recognize_lines`) y,
//!   para el índice del portapapeles, `recognize_in_background`.
//! - `privacy`: quién usa el micrófono o la cámara.
//! - `running`: qué apps tienen ventanas abiertas y cerrarlas.
//! - `autostart`: iniciar con el sistema (`sync`). En Mac, un LaunchAgent.
//! - `tray_icon`: el ícono de la bandeja y su menú (`spawn` y `Command`). En
//!   Mac, un `NSStatusItem`.
//! - `control`: lo que el celular controla del sistema (volumen, bloquear,
//!   diapositivas): `control::run` con `control::Action`.
//! - `keytext`: el texto de una tecla HID con la distribución ACTUAL
//!   (`text_for(hid, shift, alt, altgr, caps)`, con las teclas muertas ya
//!   compuestas), `refresh_layout` para refrescar la distribución guardada
//!   (en Mac, desde el hilo principal), `reset_dead` al entrar o salir del
//!   celular y `caps_on` para partir desde el Bloq Mayús real.
//!
//! Pendiente: `capture.rs` todavía mezcla la mira (UI) con llamadas a Win32;
//! la parte nativa tiene que pasar aquí antes de portar Capturas.

pub mod control;
#[cfg(windows)]
mod win32;
#[cfg(windows)]
pub use win32::{autostart, drag, glass, hotkeys, key_guard, keytext, ocr, paste, privacy, running, screen_record, tray_icon, win};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::prepare_dev_start;
#[cfg(target_os = "macos")]
pub use macos::{autostart, drag, glass, hotkeys, keytext, ocr, paste, privacy, running, screen_record, tray_icon, win};
#[cfg(target_os = "macos")]
pub use macos::{apple, audio_tap, bundle_id, bundle_path, bundled, cg, coreaudio, keys, main_thread, permissions, ready, reopen_after_exit, popup_menu, running_name, segmented, startup, video_surface, window_glass, window_list, hot_reload};
#[cfg(target_os = "macos")]
pub use macos::{activate_other_code_app, close_installed_code_app, code_app, is_code_app, open_code_app, ready_code_app};

/// Corre `f` en un *autorelease pool* de Objective-C. En macOS lo necesita
/// todo hilo propio de Rust que llame a AppKit o Foundation en un bucle: si
/// no, cada objeto *autoreleased* (un `NSString`, un `NSData`) queda en
/// memoria para siempre. En Windows solo corre `f`.
pub fn pooled<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| f())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f()
    }
}
