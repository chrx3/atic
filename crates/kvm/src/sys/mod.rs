//! Lo que depende del sistema, con el mismo contrato en cada uno:
//!
//! - Para recibir: [`screens`], [`cursor`], [`move_to`], [`button`],
//!   [`wheel`] y [`key`] inyectan como si fueran un mouse y un teclado propios.
//! - Para mandar: [`start_capture`] instala el gancho que le pasa cada evento
//!   a [`crate::source::Grab`]; [`hold_cursor`] deja quieto el cursor mientras
//!   está en el otro y [`release_cursor`] lo devuelve.
//!
//! En los tests todo esto no hace nada: no mueve el cursor de quien los corre.

#[cfg(all(target_os = "macos", not(test), not(feature = "simulado")))]
mod macos;
#[cfg(all(target_os = "macos", not(test), not(feature = "simulado")))]
pub use macos::*;

#[cfg(all(windows, not(test), not(feature = "simulado")))]
mod windows;
#[cfg(all(windows, not(test), not(feature = "simulado")))]
pub use self::windows::*;

// El backend simulado (feature `simulado`, solo desarrollo): reemplaza en
// compilación a los de arriba, que ni se compilan con ella. El módulo se
// compila también en los tests (sin la feature) para probar este backend
// en sí, pero sin la feature no se usa como el backend del servicio.
#[cfg(any(feature = "simulado", test))]
pub mod sim;
#[cfg(feature = "simulado")]
pub use sim::{button, can_inject, cursor, dragged_files, hold_cursor, input_blocked, key, move_to, prepare, release_cursor, screens, set_target_edge, start_capture, wheel, PARK_INSET};

#[cfg(all(any(test, not(any(target_os = "macos", windows))), not(feature = "simulado")))]
mod none {
    use std::sync::Arc;

    use crate::layout::Screens;
    use crate::proto::Button;
    use crate::source::Grab;

    pub const PARK_INSET: f64 = 0.0;

    pub fn prepare() {}
    pub fn screens() -> Screens {
        Screens::default()
    }
    pub fn cursor() -> (f64, f64) {
        (0.0, 0.0)
    }
    pub fn move_to(_x: f64, _y: f64, _dx: f64, _dy: f64) {}
    pub fn button(_button: Button, _down: bool) {}
    pub fn wheel(_dx: f32, _dy: f32) {}
    pub fn key(_hid: u16, _down: bool, _repeat: bool) {}
    pub fn input_blocked() -> Option<crate::proto::Blocked> {
        None
    }
    pub fn can_inject() -> bool {
        true
    }
    pub fn start_capture(_grab: Arc<Grab>) -> anyhow::Result<()> {
        // En los tests se hace como que se instaló; fuera de ellos, este sistema no puede.
        if cfg!(test) {
            Ok(())
        } else {
            anyhow::bail!("este sistema no puede compartir su mouse y teclado")
        }
    }
    pub fn dragged_files() -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// El borde por donde un arrastre de archivos de este equipo puede salir hacia el que lo controla.
    pub fn set_target_edge(_edge: Option<(crate::layout::Side, Screens)>) {}
    pub fn hold_cursor(_x: f64, _y: f64) {}
    pub fn release_cursor(_x: f64, _y: f64) {}
}
#[cfg(all(any(test, not(any(target_os = "macos", windows))), not(feature = "simulado")))]
pub use none::*;

mod trail;
pub use trail::{aim, aim_to};

/// La coordenada normalizada (0 a 65535) con que `SendInput` absoluto cae justo en el píxel
/// `p` de un escritorio de `size` píxeles que empieza en `origin`.
///
/// Windows convierte esa coordenada a píxel truncando (`n * size / 65536`), así que la
/// inversa exacta es el techo de `p * 65536 / size`. Antes se usaba `p / (size - 1) * 65535`
/// redondeado, que no es su inversa: con 1080 de alto, pedir el píxel 2 daba 121, que Windows
/// lleva al 1. Como el cursor se vuelve a leer en cada movimiento, los pasos de 1 px se
/// perdían (el cursor se trababa contra el borde de arriba).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn absolute_coordinate(p: f64, origin: f64, size: f64) -> i32 {
    let size = (size.round() as i64).max(2);
    let pixel = ((p - origin).round() as i64).clamp(0, size - 1);
    ((pixel * 65536 + size - 1) / size).clamp(0, 65535) as i32
}

#[cfg(test)]
mod tests {
    use super::absolute_coordinate;

    /// Cómo Windows vuelve a pasar la coordenada normalizada a píxel.
    fn windows_pixel(normalized: i32, size: i64) -> i64 {
        normalized as i64 * size / 65536
    }

    #[test]
    fn cada_pixel_cae_justo_donde_se_pidio() {
        // Alturas y anchos comunes de escritorios, de laptops a varios monitores.
        for size in [768, 864, 900, 1080, 1200, 1440, 1600, 1920, 2160, 2560, 3000, 3840, 5760] {
            for pixel in 0..size {
                let n = absolute_coordinate(pixel as f64, 0.0, size as f64);
                assert!((0..=65535).contains(&n), "size={size} pixel={pixel}: {n}");
                assert_eq!(windows_pixel(n, size), pixel, "size={size} pixel={pixel} normalizado={n}");
            }
        }
    }

    #[test]
    fn el_origen_negativo_y_los_extremos_se_sujetan() {
        // Un escritorio que empieza en -1080 (otro monitor arriba): el píxel -1080 es el 0.
        assert_eq!(absolute_coordinate(-1080.0, -1080.0, 2160.0), 0);
        assert_eq!(windows_pixel(absolute_coordinate(0.0, -1080.0, 2160.0), 2160), 1080);
        // Fuera del escritorio se sujeta al primer y al último píxel.
        assert_eq!(absolute_coordinate(-50.0, 0.0, 1080.0), 0);
        assert_eq!(windows_pixel(absolute_coordinate(5000.0, 0.0, 1080.0), 1080), 1079);
    }

    #[test]
    fn el_caso_que_trababa_el_borde_de_arriba() {
        // Con 1080 de alto, el píxel 2 antes daba 121 y Windows lo llevaba al 1.
        let n = absolute_coordinate(2.0, 0.0, 1080.0);
        assert_eq!(windows_pixel(n, 1080), 2);
        assert_eq!(windows_pixel(121, 1080), 1);
    }
}
