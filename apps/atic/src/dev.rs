//! `PILL_DEV=1`: una pill de desarrollo al lado de la de siempre.
//!
//! Sin esto la segunda pill ni arranca (`single_instance`). Con esto convive:
//! - Su propio candado y su propio lugar guardado (`home-dev.txt`), que por
//!   omisión es un cuarto del borde y no el centro, donde está la otra.
//! - Sin atajos: ni los registrados ni la rueda ni el dictado (se pelearían
//!   con los de la otra o dispararían dos veces). Se prueba con el mouse.
//! - No guarda lo que copias ni sincroniza el celular: lo hace la otra, y
//!   saldría todo dos veces. Sí lee los mismos datos y el mismo `config.json`.
//! - No se actualiza sola ni toca el inicio con Windows.
//! - Un punto naranjo junto a la cara, para no confundirlas.

use std::sync::OnceLock;

/// Dónde va el notch a lo largo del borde de arriba (0 a 1): al centro, o a
/// un cuarto la de desarrollo, para no quedar encima de la otra. Vale para
/// su lugar por omisión y para adonde vuela al abrir una herramienta.
pub fn notch_share() -> f32 {
    if on() {
        0.25
    } else {
        0.5
    }
}

/// Esta pill es de desarrollo: compilada en debug, con `PILL_DEV` o, en macOS, la `.app` de
/// `scripts/pill-dev-mac.sh` (también con `--release`), que es la pill o su `Atic Code.app`.
pub fn is_dev_build() -> bool {
    #[cfg(target_os = "macos")]
    if matches!(crate::platform::bundle_id().as_deref(), Some("com.ciat.atic.pill" | "com.ciat.atic.pill.code")) {
        return true;
    }
    cfg!(debug_assertions) || on()
}

/// El nombre que usa esta compilación para un archivo que no se comparte entre la instalada y
/// la de desarrollo: `hub.json` o `hub-dev.json`, `code-agent.json` o `code-agent-dev.json`.
pub fn build_file(name: &str) -> String {
    dev_name(name, is_dev_build())
}

fn dev_name(name: &str, dev: bool) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) if dev => format!("{stem}-dev.{extension}"),
        _ => name.to_string(),
    }
}

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PILL_DEV").is_ok_and(|v| !v.is_empty() && v != "0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_de_desarrollo_no_comparte_el_hub_ni_el_agente_de_la_instalada() {
        assert_eq!(dev_name("hub.json", false), "hub.json", "la instalada y los clientes de fuera siguen igual");
        assert_eq!(dev_name("hub.json", true), "hub-dev.json");
        assert_eq!(dev_name("pill-hub.json", true), "pill-hub-dev.json");
        assert_eq!(dev_name("code-agent.json", false), "code-agent.json", "la instalada sigue con su agente");
        assert_eq!(dev_name("code-agent.json", true), "code-agent-dev.json");
    }

    #[test]
    fn prueba_de_la_comprobacion_automatica() {
        assert_eq!(dev_name("notas", true), "notas-dev");
    }
}
