//! Las teclas del visor de pantalla como códigos HID (página 0x07), para
//! mandarlas al otro computador con [`atic_kvm::ScreenInput::Key`]: viaja la
//! posición física de la tecla, no el carácter que produce.
//!
//! Límites conocidos:
//!
//! - Se manda la posición según la distribución US: si el equipo que mira y
//!   el que comparte usan distribuciones distintas, un signo puede salir
//!   otro (`;` acá puede ser `ñ` allá). Las letras y los números coinciden en
//!   casi todas.
//! - Las letras con tilde o la «ñ» no tienen HID en esta tabla: se pierden
//!   (no llega nada). Tampoco el teclado numérico ni las teclas multimedia.
//! - Los atajos que captura el sistema del que mira nunca llegan a la
//!   ventana: ⌘Tab, ⌘Espacio, la tecla Windows y Ctrl+Alt+Supr se los queda
//!   el sistema operativo local, igual que en cualquier app.
//!
//! Los modificadores no van por [`hid_for_key`] (no tienen nombre de tecla en
//! `keystroke.key`): van aparte, con [`modifier_hids`], desde
//! `on_modifiers_changed` del visor. Acá se mandan solo los izquierdos.

/// El código HID (página 0x07) de la tecla que nombra GPUI en
/// `Keystroke.key` («a»..«z», «0»..«9», «enter», «escape», «backspace»,
/// «tab», «space», «left»/«right»/«up»/«down», «home», «end», «pageup»,
/// «pagedown», «delete», «f1»..«f12» y los signos US). `None` si esa tecla
/// no viaja (con tilde, «ñ», teclado numérico, modificadores: esos van por
/// [`modifier_hids`]).
pub fn hid_for_key(key: &str) -> Option<u16> {
    match key {
        "enter" => Some(0x28),
        "escape" => Some(0x29),
        "backspace" => Some(0x2A),
        "tab" => Some(0x2B),
        "space" | " " => Some(0x2C),
        "-" => Some(0x2D),
        "=" => Some(0x2E),
        "[" => Some(0x2F),
        "]" => Some(0x30),
        "\\" => Some(0x31),
        // El 0x32 es el «#» de los teclados ISO: en US no existe.
        ";" => Some(0x33),
        "'" => Some(0x34),
        "`" => Some(0x35),
        "," => Some(0x36),
        "." => Some(0x37),
        "/" => Some(0x38),
        "home" => Some(0x4A),
        "pageup" => Some(0x4B),
        "delete" => Some(0x4C),
        "end" => Some(0x4D),
        "pagedown" => Some(0x4E),
        "right" => Some(0x4F),
        "left" => Some(0x50),
        "down" => Some(0x51),
        "up" => Some(0x52),
        _ => {
            let mut chars = key.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return match ch {
                    'a'..='z' => Some(0x04 + ch as u16 - 'a' as u16),
                    'A'..='Z' => Some(0x04 + ch as u16 - 'A' as u16),
                    '1'..='9' => Some(0x1E + ch as u16 - '1' as u16),
                    '0' => Some(0x27),
                    _ => None,
                };
            }
            let n = key.strip_prefix('f').and_then(|rest| rest.parse::<u16>().ok()).filter(|n| (1..=12).contains(n))?;
            Some(0x3A + n - 1)
        }
    }
}

/// Los modificadores apretados de `m`, como HID izquierdos en orden fijo:
/// Ctrl (0xE0), Mayús (0xE1), Alt (0xE2) y ⌘/Windows (0xE3). La tecla
/// Función de GPUI no viaja.
pub fn modifier_hids(m: &gpui::Modifiers) -> Vec<u16> {
    let mut hids = Vec::with_capacity(4);
    if m.control {
        hids.push(0xE0);
    }
    if m.shift {
        hids.push(0xE1);
    }
    if m.alt {
        hids.push(0xE2);
    }
    if m.platform {
        hids.push(0xE3);
    }
    hids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_letras_y_los_numeros_siguen_el_orden_hid() {
        assert_eq!(hid_for_key("a"), Some(0x04));
        assert_eq!(hid_for_key("m"), Some(0x10));
        assert_eq!(hid_for_key("z"), Some(0x1D));
        assert_eq!(hid_for_key("1"), Some(0x1E));
        assert_eq!(hid_for_key("5"), Some(0x22));
        assert_eq!(hid_for_key("9"), Some(0x26));
        assert_eq!(hid_for_key("0"), Some(0x27));
    }

    #[test]
    fn las_especiales_y_los_signos_us() {
        assert_eq!(hid_for_key("enter"), Some(0x28));
        assert_eq!(hid_for_key("escape"), Some(0x29));
        assert_eq!(hid_for_key("backspace"), Some(0x2A));
        assert_eq!(hid_for_key("tab"), Some(0x2B));
        assert_eq!(hid_for_key("space"), Some(0x2C));
        assert_eq!(hid_for_key("-"), Some(0x2D));
        assert_eq!(hid_for_key("="), Some(0x2E));
        assert_eq!(hid_for_key("["), Some(0x2F));
        assert_eq!(hid_for_key("]"), Some(0x30));
        assert_eq!(hid_for_key("\\"), Some(0x31));
        assert_eq!(hid_for_key(";"), Some(0x33));
        assert_eq!(hid_for_key("'"), Some(0x34));
        assert_eq!(hid_for_key("`"), Some(0x35));
        assert_eq!(hid_for_key(","), Some(0x36));
        assert_eq!(hid_for_key("."), Some(0x37));
        assert_eq!(hid_for_key("/"), Some(0x38));
    }

    #[test]
    fn las_de_navegacion_y_las_de_funcion() {
        assert_eq!(hid_for_key("home"), Some(0x4A));
        assert_eq!(hid_for_key("pageup"), Some(0x4B));
        assert_eq!(hid_for_key("delete"), Some(0x4C));
        assert_eq!(hid_for_key("end"), Some(0x4D));
        assert_eq!(hid_for_key("pagedown"), Some(0x4E));
        assert_eq!(hid_for_key("right"), Some(0x4F));
        assert_eq!(hid_for_key("left"), Some(0x50));
        assert_eq!(hid_for_key("down"), Some(0x51));
        assert_eq!(hid_for_key("up"), Some(0x52));
        assert_eq!(hid_for_key("f1"), Some(0x3A));
        assert_eq!(hid_for_key("f12"), Some(0x45));
    }

    #[test]
    fn lo_que_no_viaja_no_tiene_hid() {
        // Con tilde o «ñ» no hay posición US; las de función pasan de F12 no existen.
        for key in ["ñ", "á", "é", "f13", "f0", "media", ""] {
            assert_eq!(hid_for_key(key), None, "{key}");
        }
    }

    #[test]
    fn los_modificadores_salen_izquierdos_y_en_orden() {
        let none = gpui::Modifiers::default();
        assert!(modifier_hids(&none).is_empty());
        let shift = gpui::Modifiers { shift: true, ..Default::default() };
        assert_eq!(modifier_hids(&shift), vec![0xE1]);
        let all = gpui::Modifiers { control: true, shift: true, alt: true, platform: true, ..Default::default() };
        assert_eq!(modifier_hids(&all), vec![0xE0, 0xE1, 0xE2, 0xE3]);
        // La tecla Función no se manda.
        let function = gpui::Modifiers { function: true, ..Default::default() };
        assert!(modifier_hids(&function).is_empty());
    }
}
