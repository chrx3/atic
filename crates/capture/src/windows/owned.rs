//! Las ventanas de unos procesos concretos y la foto de una de ellas, sin activarla y sin
//! caer nunca a la pantalla: si la ventana sola no se puede fotografiar, no hay foto. Es
//! para mostrar una app que uno mismo lanzó (la herramienta `atic_app`), así que lo que
//! haya encima o alrededor, de otras apps, no puede colarse.

use crate::error::{Error, Result};
use crate::frame::Frame;

/// Una ventana de uno de los procesos pedidos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedWindow {
    /// `HWND` en Windows, `CGWindowID` en macOS.
    pub id: isize,
    pub pid: u32,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

/// Lado mínimo (en puntos o píxeles) para contar como ventana y no como un detalle del sistema.
const MIN_SIDE: u32 = 40;

/// Las ventanas visibles de `pids`, de la más grande a la más chica. Vale cualquier capa: los
/// paneles flotantes y los overlays de la app también son suyos.
pub fn windows_of(pids: &[u32]) -> Vec<OwnedWindow> {
    if pids.is_empty() {
        return Vec::new();
    }
    let mut found = list(pids);
    found.retain(|window| window.width >= MIN_SIDE && window.height >= MIN_SIDE);
    found.sort_by_key(|window| std::cmp::Reverse(u64::from(window.width) * u64::from(window.height)));
    found
}

/// La foto de esa ventana sola, aunque otra la tape. En macOS pide antes el permiso de
/// Grabación de pantalla sin abrir ningún diálogo: sin él, `Error::Permission`.
pub fn capture_owned(id: isize) -> Result<Frame> {
    platform_capture(id)?.ok_or_else(|| Error::Capture("la ventana salió en negro o no se pudo fotografiar".into()))
}

#[cfg(target_os = "macos")]
fn platform_capture(id: isize) -> Result<Option<Frame>> {
    let id = u32::try_from(id).map_err(|_| Error::Capture("id de ventana inválido".into()))?;
    crate::engine::window_only(id)
}

#[cfg(windows)]
fn platform_capture(id: isize) -> Result<Option<Frame>> {
    crate::engine::print_window_visual(id)
}

#[cfg(target_os = "macos")]
fn list(pids: &[u32]) -> Vec<OwnedWindow> {
    use core::ffi::c_void;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::geometry::CGRect;
    use core_graphics::window::{
        self, kCGNullWindowID, kCGWindowBounds, kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly,
        kCGWindowName, kCGWindowNumber, kCGWindowOwnerPID,
    };

    fn number(dict: &CFDictionary, key: CFStringRef) -> Option<i64> {
        let value = dict.find(key as *const c_void)?;
        // SAFETY: esas llaves de Quartz traen un número.
        unsafe { CFNumber::wrap_under_get_rule(*value as _) }.to_i64()
    }

    let Some(info) = window::copy_window_info(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID) else {
        return Vec::new();
    };
    info.iter()
        .filter_map(|item| {
            // SAFETY: cada elemento de la lista es un diccionario de la ventana.
            let dict: CFDictionary = unsafe { CFDictionary::wrap_under_get_rule(*item as _) };
            // SAFETY (las tres llaves): constantes de Quartz.
            let pid = u32::try_from(number(&dict, unsafe { kCGWindowOwnerPID })?).ok()?;
            if !pids.contains(&pid) {
                return None;
            }
            let nested = dict.find(unsafe { kCGWindowBounds } as *const c_void)?;
            // SAFETY: `kCGWindowBounds` es otro diccionario.
            let nested = unsafe { CFDictionary::<CFType, CFType>::wrap_under_get_rule(*nested as _) };
            let bounds = CGRect::from_dict_representation(&nested.to_untyped())?;
            // Sin permiso de Grabación de pantalla, macOS no da los títulos.
            let title = dict
                .find(unsafe { kCGWindowName } as *const c_void)
                // SAFETY: el nombre de la ventana es una cadena.
                .map(|value| unsafe { CFString::wrap_under_get_rule(*value as _) }.to_string())
                .unwrap_or_default();
            Some(OwnedWindow {
                id: isize::try_from(number(&dict, unsafe { kCGWindowNumber })?).ok()?,
                pid,
                title,
                width: bounds.size.width.max(0.0) as u32,
                height: bounds.size.height.max(0.0) as u32,
            })
        })
        .collect()
}

#[cfg(windows)]
fn list(pids: &[u32]) -> Vec<OwnedWindow> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible};

    struct Search<'a> {
        pids: &'a [u32],
        found: Vec<OwnedWindow>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> i32 {
        let search = &mut *(param as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if !search.pids.contains(&pid) || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let Some(bounds) = crate::windows::window_bounds(hwnd as isize) else {
            return 1;
        };
        let mut title = [0u16; 256];
        let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
        search.found.push(OwnedWindow {
            id: hwnd as isize,
            pid,
            title: String::from_utf16_lossy(&title[..length.min(title.len())]),
            width: bounds.width,
            height: bounds.height,
        });
        1
    }

    let mut search = Search { pids, found: Vec::new() };
    // SAFETY: `search` vive durante `EnumWindows` y el callback no retiene el puntero.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_procesos_no_hay_ventanas() {
        assert!(windows_of(&[]).is_empty());
    }

    #[test]
    fn un_proceso_que_no_existe_no_tiene_ventanas() {
        assert!(windows_of(&[u32::MAX]).is_empty());
    }
}
