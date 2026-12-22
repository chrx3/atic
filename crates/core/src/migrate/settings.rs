//! Los ajustes que sirven en otro equipo. Solo viaja lo que está en estas listas:
//! nada de claves, cuentas, dispositivos, rutas ni posiciones. Se mandan ya
//! filtrados (`ajustes.json`) y se mezclan sobre lo que haya, dejando antes una
//! copia al lado de cada archivo que cambia.
//!
//! Lo que llega no es confiable: un valor de otro tipo haría que la app
//! descarte el archivo entero, así que cada campo se revisa antes de ponerlo.

use serde_json::{json, Map, Value};

use super::data::{read_json, read_source, unreadable};
use super::*;
use crate::Config;

/// Las preferencias de `config.json` que viajan.
const CONFIG: &[&str] = &[
    "language",
    "auto_transcribe_after_recording",
    "live_transcription",
    "live_local_lines",
    "dictation_mode",
    "dictation_polish",
    "agents_always_on_top",
    "clipboard_always_on_top",
    "snippets_always_on_top",
    "system_always_on_top",
    "system_alerts",
    "system_alert_cpu",
    "system_alert_ram",
    "system_alert_seconds",
    "beep_on_start",
    "ui_sounds",
    "sound_recording_start",
    "sound_recording_stop",
    "sound_dictation_start",
    "sound_dictation_done",
    "sound_capture",
    "sound_wheel_tick",
    "record_tracks",
    "transcribe_tracks",
    "meetings_sort",
    "detect_meetings",
    "clipboard_history",
    "launcher_currency",
    "capture_shelf_side",
    "capture_shelf_timeout_seconds",
    "capture_include_cursor",
    "capture_click_action",
    "ui_theme",
    "ui_theme_custom",
    "ui_language",
    "pill_tools",
    "pill_more_tools",
    "pill_lyrics",
    "pill_agent_text",
    "pill_strip_large",
    "agents_shown",
    "coach_seen",
    "coach_off",
];

/// Los atajos viajan solo entre equipos del mismo sistema.
const SHORTCUTS: &[&str] = &[
    "global_shortcut",
    "dictation_shortcut",
    "summon_pill_shortcut",
    "pill_radial_shortcut",
    "clipboard_shortcut",
    "snippets_shortcut",
    "agents_shortcut",
    "screenshot_shortcut",
    "stop_recording_shortcut",
    "board_shortcut",
    "color_shortcut",
    "launcher_shortcut",
    "window_flip_shortcut",
    "code_shortcut",
];

/// Lo que se queda en cada equipo. No se usa para filtrar (solo viaja lo de arriba):
/// está para que un campo nuevo de `Config` obligue a decidir (ver las pruebas).
#[cfg(test)]
const STAYS: &[&str] = &[
    // Motores y modelos: dependen del equipo, de sus claves y de lo descargado.
    "whisper_model",
    "meeting_backend",
    "meeting_groq_model",
    "dictation_whisper_model",
    "dictation_backend",
    "dictation_groq_model",
    "live_engine",
    "live_whisper_model",
    "live_groq_model",
    "summary_backend",
    "summary_model",
    "summary_base_url",
    // Correo, hosts y servidores: cuentas, direcciones y a veces claves.
    "mail_backend",
    "smtp_host",
    "smtp_port",
    "smtp_username",
    "smtp_from",
    "smtp_use_tls",
    "ssh_hosts",
    "agent_mcp_servers",
    // Audio de este equipo.
    "mic_device_id",
    "dictation_mic_device_id",
    "output_device_id",
    "speakers_mode",
    "noise_suppression",
    // Su pantalla y cómo arranca.
    "show_pill",
    "pill_position",
    "agents_bubble_size",
    "menu_bar_mode",
    "overlay_scale",
    "native_pill",
    "autostart",
    "onboarding_done",
    "onboarding_practice_done",
    // Cuánto se conserva, y rutas de sus apps.
    "retention_days",
    "retention_auto_cleanup",
    "capture_retention_hours",
    "clipboard_retention_days",
    "compress_storage",
    "launcher_favorites",
];

/// Cómo se revisa un campo de los archivos de la pill.
#[derive(Clone, Copy)]
enum Shape {
    Bool,
    Number,
    U32,
    ColorOrNull,
    OneOf(&'static [&'static str]),
    Skin,
    CustomColors,
    PhotoBackground,
    Indices,
}

/// `pill/appearance.json` (`apps/atic/src/appearance.rs`). Una variante que aquí no
/// esté no viaja: la app que no la conoce descartaría el archivo.
const APPEARANCE: &[(&str, Shape)] = &[
    ("glass", Shape::Bool),
    ("rest_tint", Shape::Number),
    ("read_tint", Shape::Number),
    ("cover_hang", Shape::Bool),
    ("windows", Shape::OneOf(&["atic", "expressive", "glass"])),
    ("glass_opacity", Shape::Number),
    ("linked", Shape::Bool),
    ("skin", Shape::Skin),
    ("pill", Shape::OneOf(&["atic", "expressive"])),
    ("custom", Shape::CustomColors),
    ("accent", Shape::ColorOrNull),
    (
        "scheme",
        Shape::OneOf(&["tonal_spot", "expressive", "vibrant", "neutral", "monochrome", "fidelity", "content", "rainbow", "fruit_salad"]),
    ),
    ("contrast", Shape::Number),
    ("skin_fill", Shape::Bool),
    ("pill_theme", Shape::OneOf(&["dark", "light", "system"])),
    ("defaults_rev", Shape::U32),
];

/// `pill/tools.json`: el orden de las herramientas.
const TOOLS: &[(&str, Shape)] = &[("ring", Shape::Indices), ("more", Shape::Indices), ("offered", Shape::Indices)];

/// `pill/photo-style.json`: cómo queda la foto.
const PHOTO_STYLE: &[(&str, Shape)] = &[
    ("background", Shape::PhotoBackground),
    ("padding", Shape::Number),
    ("radius", Shape::Number),
    ("shadow", Shape::Number),
    ("ratio", Shape::OneOf(&["Auto", "Wide", "Classic", "Square", "Portrait", "Vertical"])),
];

/// De `pill/launcher.json`, sin los favoritos ni los recientes (son rutas).
const LAUNCHER: &[(&str, Shape)] = &[("centered", Shape::Bool), ("emoji_tone", Shape::U32)];

const PILL_FILES: &[(&str, &[(&str, Shape)])] =
    &[("appearance.json", APPEARANCE), ("tools.json", TOOLS), ("photo-style.json", PHOTO_STYLE), ("launcher.json", LAUNCHER)];

/// Los colores guardados (`color.rs`): se suman, hasta su tope.
const COLORS_FILE: &str = "colors.json";
const COLORS_MAX: usize = 8;

fn u32_in(value: &Value) -> bool {
    value.as_u64().is_some_and(|n| u32::try_from(n).is_ok())
}

fn angle(value: &Value) -> bool {
    value.as_u64().is_some_and(|n| u16::try_from(n).is_ok())
}

fn fits(shape: Shape, value: &Value) -> bool {
    let gradient = |value: &Value| u32_in(&value["from"]) && u32_in(&value["to"]) && (value["via"].is_null() || u32_in(&value["via"]));
    match shape {
        Shape::Bool => value.is_boolean(),
        Shape::Number => value.is_number(),
        Shape::U32 => u32_in(value),
        Shape::ColorOrNull => value.is_null() || u32_in(value),
        Shape::OneOf(known) => value.as_str().is_some_and(|value| known.contains(&value)),
        Shape::Skin => match value["kind"].as_str() {
            Some("atic") => true,
            Some("solid") => u32_in(&value["color"]),
            Some("gradient") => gradient(value) && (value.get("angle").is_none() || angle(&value["angle"])),
            _ => false,
        },
        Shape::CustomColors => u32_in(&value["color"]) && gradient(value) && angle(&value["angle"]),
        Shape::PhotoBackground => {
            let one = |key: &str| value.as_object().filter(|o| o.len() == 1).and_then(|o| o.get(key));
            value == "None"
                || one("Solid").is_some_and(u32_in)
                || one("Gradient").and_then(Value::as_array).is_some_and(|pair| pair.len() == 2 && pair.iter().all(u32_in))
                || one("Wallpaper").and_then(Value::as_u64).is_some_and(|n| n <= u64::from(u8::MAX))
        }
        Shape::Indices => value.as_array().is_some_and(|list| list.len() <= 100 && list.iter().all(|n| n.as_u64().is_some_and(|n| n < 1_000))),
    }
}

fn is_hex_color(value: &Value) -> bool {
    value.as_str().and_then(|v| v.strip_prefix('#')).is_some_and(|d| d.len() == 6 && d.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Las claves de `from` que están en `keys`.
fn pick<'a>(from: &Value, keys: impl Iterator<Item = &'a str>) -> Map<String, Value> {
    keys.filter_map(|key| Some((key.to_string(), from.get(key)?.clone()))).collect()
}

fn pill_dir(dirs: &AppDirs) -> PathBuf {
    dirs.data_dir().join("pill")
}

/// Los ajustes que viajan, ya filtrados; `None` si no hay ninguno.
pub(super) fn snapshot(dirs: &AppDirs) -> Result<Option<Vec<u8>>> {
    let config = read_source(&dirs.config_path())
        .filter(crate::config::file_parses)
        .map(|value| pick(&value, CONFIG.iter().chain(SHORTCUTS).copied()))
        .unwrap_or_default();
    let mut pill = Map::new();
    for (name, fields) in PILL_FILES {
        let Some(value) = read_source(&pill_dir(dirs).join(name)) else {
            continue;
        };
        let kept = pick(&value, fields.iter().map(|(key, _)| *key));
        if !kept.is_empty() {
            pill.insert(name.to_string(), kept.into());
        }
    }
    if let Some(Value::Array(colors)) = read_source(&pill_dir(dirs).join(COLORS_FILE)) {
        let colors: Vec<Value> = colors.into_iter().filter(is_hex_color).take(COLORS_MAX).collect();
        if !colors.is_empty() {
            pill.insert(COLORS_FILE.to_string(), colors.into());
        }
    }
    if config.is_empty() && pill.is_empty() {
        return Ok(None);
    }
    let all = json!({ "os": std::env::consts::OS, "config": config, "pill": pill });
    Ok(Some(serde_json::to_vec_pretty(&all)?))
}

/// Un archivo que cambia: dónde está y cómo queda.
struct Change {
    path: PathBuf,
    value: Value,
}

/// Los colores de aquí y, detrás, los que llegan y faltan.
fn merged_colors(have: &[Value], incoming: &Value) -> Vec<Value> {
    let mut all = have.to_vec();
    let extra = incoming.as_array().map(Vec::as_slice).unwrap_or_default();
    for color in extra.iter().filter(|color| is_hex_color(color)) {
        let new = !all.iter().any(|c| c.as_str().zip(color.as_str()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)));
        if new && all.len() < COLORS_MAX {
            all.push(color.clone());
        }
    }
    all
}

fn config_change(dirs: &AppDirs, incoming: &Value) -> Result<Option<Change>> {
    let path = dirs.config_path();
    let mut merged = match read_json(&path)? {
        Some(value) if value.is_object() && crate::config::file_parses(&value) => value,
        Some(_) => return Err(unreadable(&path)),
        // Sin archivo, desde los de fábrica: con solo lo que llega, Atic daría por
        // hecha la primera vez.
        None => serde_json::to_value(Config::default())?,
    };
    let same_os = incoming["os"] == std::env::consts::OS;
    let shortcuts = if same_os { SHORTCUTS } else { &[] };
    let mut changed = false;
    for key in CONFIG.iter().chain(shortcuts) {
        let Some(value) = incoming["config"].get(*key).filter(|value| !value.is_null()) else {
            continue;
        };
        if merged.get(*key) == Some(value) {
            continue;
        }
        let mut candidate = merged.clone();
        candidate[*key] = value.clone();
        if crate::config::file_parses(&candidate) {
            merged = candidate;
            changed = true;
        }
    }
    Ok(changed.then_some(Change { path, value: merged }))
}

fn pill_change(dirs: &AppDirs, name: &str, fields: &[(&str, Shape)], incoming: &Value) -> Result<Option<Change>> {
    let path = pill_dir(dirs).join(name);
    let mut merged = match read_json(&path)? {
        Some(value) if value.is_object() => value,
        Some(_) => return Err(unreadable(&path)),
        None => json!({}),
    };
    let mut changed = false;
    for &(key, shape) in fields {
        let Some(value) = incoming.get(key).filter(|value| fits(shape, value)) else {
            continue;
        };
        let here = merged.get(key);
        let value = match (name, key) {
            // Marcas de lo ya aplicado: no retroceden.
            ("appearance.json", "defaults_rev") if here.and_then(Value::as_u64) >= value.as_u64() => continue,
            ("appearance.json", "linked") if here == Some(&Value::Bool(true)) => continue,
            ("tools.json", "offered") => {
                let mut all = here.and_then(Value::as_array).cloned().unwrap_or_default();
                for tool in value.as_array().into_iter().flatten() {
                    if !all.contains(tool) {
                        all.push(tool.clone());
                    }
                }
                all.into()
            }
            _ => value.clone(),
        };
        if here != Some(&value) {
            merged[key] = value;
            changed = true;
        }
    }
    // Sin `ring` ni `more` la pill no lee `tools.json`.
    if name == "tools.json" && !(merged["ring"].is_array() && merged["more"].is_array()) {
        return Ok(None);
    }
    Ok(changed.then_some(Change { path, value: merged }))
}

fn colors_change(dirs: &AppDirs, incoming: &Value) -> Result<Option<Change>> {
    let path = pill_dir(dirs).join(COLORS_FILE);
    let have = match read_json(&path)? {
        Some(Value::Array(colors)) => colors,
        Some(_) => return Err(unreadable(&path)),
        None => Vec::new(),
    };
    let all = merged_colors(&have, incoming);
    Ok((all.len() > have.len()).then(|| Change { path, value: all.into() }))
}

/// La copia de antes de cambiarlo, al lado, sin pisar otra.
fn backup_beside(path: &Path) -> Result<Option<PathBuf>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("ajustes");
    let mut copy = path.with_file_name(format!("{name}.antes-de-traspaso"));
    let mut n = 1;
    while copy.exists() {
        n += 1;
        copy = path.with_file_name(format!("{name}.antes-de-traspaso-{n}"));
    }
    crate::write_atomic(&copy, &bytes)?;
    Ok(Some(copy))
}

pub(super) fn import(dirs: &AppDirs, incoming: &Value) -> Result<Imported> {
    // Primero se revisa todo; recién después se escribe.
    let mut changes = Vec::new();
    changes.extend(config_change(dirs, incoming)?);
    for (name, fields) in PILL_FILES {
        changes.extend(pill_change(dirs, name, fields, &incoming["pill"][*name])?);
    }
    changes.extend(colors_change(dirs, &incoming["pill"][COLORS_FILE])?);
    if changes.is_empty() {
        return Ok(Imported::AlreadyThere);
    }
    let mut copies = Vec::new();
    for change in &changes {
        copies.push(backup_beside(&change.path)?);
    }
    for (done, change) in changes.iter().enumerate() {
        let written = serde_json::to_string_pretty(&change.value)
            .map_err(Error::from)
            .and_then(|raw| Ok(crate::write_atomic_str(&change.path, &raw)?));
        if let Err(error) = written {
            // Nada a medias: lo ya escrito vuelve a como estaba.
            for (change, copy) in changes.iter().zip(&copies).take(done) {
                let restored = match copy {
                    Some(copy) => std::fs::read(copy).and_then(|bytes| crate::write_atomic(&change.path, &bytes)),
                    None => std::fs::remove_file(&change.path),
                };
                if let Err(error) = restored {
                    tracing::warn!(%error, path = %change.path.display(), "no se pudo devolver el ajuste anterior");
                }
            }
            return Err(error);
        }
    }
    Ok(Imported::Completed)
}

/// Al guardar encima de una copia: lo de ahora, más lo que la copia tenía y aquí no está.
pub(super) fn fold(before: Value, mut now: Value) -> Value {
    fn keep(now: &mut Value, before: &Value) {
        let (Some(now), Some(before)) = (now.as_object_mut(), before.as_object()) else {
            return;
        };
        for (key, value) in before {
            now.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    // Atajos de otro sistema no se mezclan con los de este.
    let mut old_config = before["config"].clone();
    if before["os"] != now["os"] {
        if let Some(config) = old_config.as_object_mut() {
            config.retain(|key, _| !SHORTCUTS.contains(&key.as_str()));
        }
    }
    keep(&mut now["config"], &old_config);
    let colors = merged_colors(now["pill"][COLORS_FILE].as_array().map(Vec::as_slice).unwrap_or_default(), &before["pill"][COLORS_FILE]);
    for (name, _) in PILL_FILES {
        if let Some(value) = now["pill"].get_mut(*name) {
            keep(value, &before["pill"][*name]);
        }
    }
    keep(&mut now["pill"], &before["pill"]);
    if !colors.is_empty() {
        now["pill"][COLORS_FILE] = colors.into();
    }
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_campo_de_config_esta_decidido() {
        let config = serde_json::to_value(Config::default()).unwrap();
        let fields: HashSet<&str> = config.as_object().unwrap().keys().map(String::as_str).collect();
        let lists = [CONFIG, SHORTCUTS, STAYS].concat();
        let decided: HashSet<&str> = lists.iter().copied().collect();
        assert_eq!(decided.len(), lists.len(), "un campo está en dos listas");
        let undecided: Vec<_> = fields.difference(&decided).collect();
        assert!(undecided.is_empty(), "decide si viajan a otro equipo: {undecided:?}");
        let gone: Vec<_> = decided.difference(&fields).collect();
        assert!(gone.is_empty(), "ya no son de Config: {gone:?}");
    }
}
