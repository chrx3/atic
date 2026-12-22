//! Lo que la base necesita saber de un texto: cómo se pliega para buscarlo y
//! si es un color (los colores van en la tira, con las imágenes).

/// Un texto más largo que esto no es un color (`COLOR_MAX_LEN` de `colorMath.ts`).
const COLOR_MAX_LEN: usize = 32;

/// Minúsculas y sin tildes, como `clipboardSearch.ts`.
pub fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|ch| match ch {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// Un color escrito como en CSS. El alfa se ignora.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CssColor {
    /// `0xRRGGBB`.
    Rgb(u32),
    /// Tono, saturación y luz, de 0 a 1.
    Hsl(f32, f32, f32),
}

/// `parseCssColor` de `colorMath.ts`: hex de 3, 4, 6 u 8 dígitos (sin `#`
/// solo 6) y `rgb()`/`hsl()` con coma o espacio.
pub fn parse_css_color(raw: &str) -> Option<CssColor> {
    let value = raw.trim();
    if value.is_empty() || value.len() > COLOR_MAX_LEN {
        return None;
    }
    let hex = value.strip_prefix('#').unwrap_or(value);
    if !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        if !value.starts_with('#') && hex.len() != 6 {
            return None;
        }
        let full = match hex.len() {
            3 | 4 => hex[..3].chars().flat_map(|ch| [ch, ch]).collect::<String>(),
            6 | 8 => hex[..6].to_string(),
            _ => return None,
        };
        return u32::from_str_radix(&full, 16).ok().map(CssColor::Rgb);
    }

    let open = value.find('(')?;
    let body = value[open + 1..].strip_suffix(')')?;
    let name = value[..open].trim().to_ascii_lowercase();
    let cut = body.split('/').next().unwrap_or_default();
    let parts: Vec<&str> = if cut.contains(',') {
        cut.split(',').map(str::trim).filter(|p| !p.is_empty()).collect()
    } else {
        cut.split_whitespace().collect()
    };
    if !(parts.len() == 3 || parts.len() == 4) || body.contains('(') {
        return None;
    }
    match name.as_str() {
        "rgb" | "rgba" => {
            let r = channel(parts[0], 255.)?;
            let g = channel(parts[1], 255.)?;
            let b = channel(parts[2], 255.)?;
            Some(CssColor::Rgb(((r.round() as u32) << 16) | ((g.round() as u32) << 8) | b.round() as u32))
        }
        "hsl" | "hsla" => {
            let h: f32 = parts[0].trim_end_matches("deg").parse().ok()?;
            if !h.is_finite() {
                return None;
            }
            let s = channel(parts[1], 1.)?;
            let l = channel(parts[2], 1.)?;
            Some(CssColor::Hsl(h.rem_euclid(360.) / 360., s, l))
        }
        _ => None,
    }
}

/// Un canal: número suelto o porcentaje; `max` es lo que vale el 100 %.
fn channel(raw: &str, max: f32) -> Option<f32> {
    let text = raw.trim();
    let (number, percent) = match text.strip_suffix('%') {
        Some(number) => (number, true),
        None => (text, false),
    };
    let n: f32 = number.parse().ok()?;
    let value = if percent { n / 100. * max } else { n };
    (n.is_finite() && (0.0..=max).contains(&value)).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pliega_tildes_y_mayusculas() {
        assert_eq!(fold("Reunión AÑO"), "reunion ano");
    }

    #[test]
    fn reconoce_colores_y_no_numeros() {
        assert_eq!(parse_css_color("#abc"), Some(CssColor::Rgb(0xaabbcc)));
        assert_eq!(parse_css_color("rgb(212, 168, 75)"), Some(CssColor::Rgb(0xd4a84b)));
        assert!(parse_css_color("hsl(120, 50%, 40%)").is_some());
        assert!(parse_css_color("123").is_none());
        assert!(parse_css_color("rgb(300, 0, 0)").is_none());
    }
}
