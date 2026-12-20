//! Acciones de Sistema: estado, volumen, brillo y no dormir (fase F2 de `docs/PLAN_ATIC_CONECTADO.md`).
//!
//! El hilo de Sistema (`system::os::Backend`) se crea en `main.rs` al arrancar la pill y
//! aquí queda registrado en un `OnceLock` para que las acciones le manden comandos y le
//! pidan lecturas desde el hilo del hub. Solo se publican cambios locales y reversibles:
//! bloquear, suspender, cerrar apps o apagar la pantalla no son acciones.

use std::sync::OnceLock;

use serde_json::{json, Value};

use super::{Action, Requester, Risk};
use crate::system::os::{Backend, Cmd, Display, DisplayId, Snapshot, Want};

static BACKEND: OnceLock<Backend> = OnceLock::new();

/// Guarda el hilo de Sistema de la pill para las acciones de Sistema.
pub(super) fn install(backend: Backend) {
    let _ = BACKEND.set(backend);
}

fn handle() -> Result<&'static Backend, String> {
    BACKEND
        .get()
        .ok_or_else(|| "Sistema todavía no está disponible: la pill no registró su hilo de sistema.".to_string())
}

fn disponible() -> Result<(), String> {
    handle().map(|_| ())
}

pub fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "system.status",
            title: "Estado del sistema",
            description: "Lee el estado del equipo ahora: volumen general y si está en silencio (0–100), el brillo de cada pantalla que lo deja cambiar (0–100, y el primero con brillo en «brightness»), si está en modo no dormir («awake», como el café de Sistema), batería si hay, el micrófono silenciado si se sabe, y el uso de CPU y la memoria (usada y total, en bytes). La primera lectura de CPU puede venir en 0 porque mide entre dos muestras; repítela si necesitas un valor representativo. Úsala para revisar el estado antes de cambiar volumen, silencio, brillo o no dormir. No cambia nada.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: disponible,
            run: status,
        },
        Action {
            id: "system.set_volume",
            title: "Cambiar el volumen general",
            description: "Ajusta el volumen general de la salida de audio del PC a «level» de 0 a 100 (porcentaje). Con un nivel mayor que 0 quita el silencio, como hace el control de Sistema. Devuelve el volumen y el silencio tal como quedaron. Úsala para subir o bajar el volumen sin tocar los sliders de Sistema; para silenciar o reactivar sin cambiar el nivel usa system.mute.",
            input: json!({
                "type": "object",
                "properties": {
                    "level": { "type": "integer", "minimum": 0, "maximum": 100, "description": "Volumen general de 0 a 100" },
                },
                "required": ["level"],
            }),
            risk: Risk::Act,
            available: disponible,
            run: set_volume,
        },
        Action {
            id: "system.mute",
            title: "Silenciar o activar el sonido",
            description: "Silencia la salida de audio del PC con «on»: true o la vuelve a activar con «on»: false, sin cambiar el volumen. Devuelve si quedó en silencio («muted»). Úsala para callar el equipo o reactivar el sonido de un golpe.",
            input: json!({
                "type": "object",
                "properties": {
                    "on": { "type": "boolean", "description": "true para silenciar; false para activar el sonido" },
                },
                "required": ["on"],
            }),
            risk: Risk::Act,
            available: disponible,
            run: set_mute,
        },
        Action {
            id: "system.set_brightness",
            title: "Cambiar el brillo de la pantalla",
            description: "Cambia el brillo de la primera pantalla que lo permite (la del notebook o la principal con brillo ajustable) a «level» de 0 a 100 (porcentaje). Devuelve qué pantalla se cambió y el nivel pedido. Úsala para bajar o subir el brillo sin abrir Sistema; si el equipo no tiene ninguna pantalla con brillo ajustable, la acción falla con ese motivo.",
            input: json!({
                "type": "object",
                "properties": {
                    "level": { "type": "integer", "minimum": 0, "maximum": 100, "description": "Brillo de 0 a 100" },
                },
                "required": ["level"],
            }),
            risk: Risk::Act,
            available: disponible,
            run: set_brightness,
        },
        Action {
            id: "system.set_awake",
            title: "Evitar que el equipo se duerma",
            description: "Activa o desactiva el modo no dormir del PC (el «café» de Sistema): con «on»: true evita que el equipo se suspenda y que la pantalla se apague mientras quede puesto; con «on»: false lo suelta. Devuelve si quedó activo («awake»). Úsala durante tareas largas o presentaciones; no suspende ni bloquea el equipo.",
            input: json!({
                "type": "object",
                "properties": {
                    "on": { "type": "boolean", "description": "true para mantener despierto el equipo; false para soltarlo" },
                },
                "required": ["on"],
            }),
            risk: Risk::Act,
            available: disponible,
            run: set_awake,
        },
        Action {
            id: "system.servers",
            title: "Servidores locales de desarrollo",
            description: "Lista los servidores locales que se levantaron para desarrollar y siguen escuchando un puerto en este equipo (Next.js, Vite, Python http.server y otros entornos conocidos), igual que la sección de Rendimiento de Sistema. Cada uno trae pid, ports (los que escucha), label (qué es), project (la carpeta del proyecto si se sabe), age (hace cuántos segundos empezó), connections (abiertas ahora) e idle (levantado hace más de una hora sin ninguna conexión, probablemente olvidado). Solo existe en Windows: en macOS la acción no está disponible y lo dice. Es solo lectura: detenerlos no es una acción, eso se hace desde Sistema.",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: servidores_disponibles,
            run: servers,
        },
    ]
}

/// Los servidores locales solo se listan en Windows (así los lee Sistema);
/// en macOS no hay lista que mostrar y la acción lo dice en el catálogo.
fn servidores_disponibles() -> Result<(), String> {
    #[cfg(windows)]
    {
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("Los servidores locales de desarrollo solo se listan en Windows por ahora.".to_string())
    }
}

fn status(_: Value, _: &Requester) -> Result<Value, String> {
    let backend = handle()?;
    let snapshot = leer(backend, Want { vitals: true, ..Default::default() })?;
    Ok(status_json(&snapshot))
}

/// Lo que se espera al hilo de Sistema: si se traba (WMI, DDC/CI, CoreAudio), la conexión
/// del hub no queda colgada.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Lee el estado del hilo del sistema, esperando la respuesta hasta `READ_TIMEOUT`.
fn leer(backend: &Backend, want: Want) -> Result<Snapshot, String> {
    let pending = backend.read(want);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("action-system".into())
        .spawn(move || {
            let _ = tx.send(futures::executor::block_on(pending));
        })
        .map_err(|_| "No se pudo consultar el hilo de Sistema.".to_string())?;
    match rx.recv_timeout(READ_TIMEOUT) {
        Ok(Ok(snapshot)) => Ok(snapshot),
        _ => Err("El hilo de Sistema no respondió a tiempo.".to_string()),
    }
}

/// El estado para `system.status`. Puro a propósito, para probarlo sin tocar el SO.
fn status_json(s: &Snapshot) -> Value {
    let displays: Vec<Value> = s
        .displays
        .iter()
        .map(|display| {
            json!({
                "id": display_id(&display.id),
                "name": display.name,
                "primary": display.primary,
                "brightness": display.brightness.map(percent_of),
            })
        })
        .collect();
    let brightness = s.displays.iter().find_map(|display| display.brightness).map(percent_of);
    let battery = s.battery.map(|(percent, plugged)| json!({ "percent": percent, "plugged": plugged }));
    let vitals = s.vitals.as_ref();
    json!({
        "volume": percent_of(s.volume),
        "muted": s.muted,
        "brightness": brightness,
        "displays": displays,
        "awake": s.awake,
        "battery": battery,
        "mic_muted": s.mic_muted,
        "cpu_percent": vitals.map(|v| (f64::from(v.cpu.clamp(0.0, 100.0)) * 10.0).round() / 10.0),
        "ram_used_bytes": vitals.map(|v| v.ram_used),
        "ram_total_bytes": vitals.map(|v| v.ram_total),
    })
}

fn percent_of(value: f32) -> i64 {
    (value.clamp(0.0, 1.0) * 100.0).round() as i64
}

fn display_id(id: &DisplayId) -> Value {
    match id {
        DisplayId::Internal => json!("internal"),
        DisplayId::Monitor(monitor) => json!(*monitor),
    }
}

fn set_volume(input: Value, _: &Requester) -> Result<Value, String> {
    let backend = handle()?;
    let level = level_de(&input, "level")?;
    backend.send(Cmd::Volume(level as f32 / 100.0));
    // Como el control de Sistema: subir el volumen quita el silencio.
    if level > 0 {
        backend.send(Cmd::Mute(false));
    }
    let snapshot = leer(backend, Want::default())?;
    Ok(json!({ "volume": percent_of(snapshot.volume), "muted": snapshot.muted }))
}

fn set_mute(input: Value, _: &Requester) -> Result<Value, String> {
    let backend = handle()?;
    let on = bool_de(&input, "on")?;
    backend.send(Cmd::Mute(on));
    let snapshot = leer(backend, Want::default())?;
    Ok(json!({ "muted": snapshot.muted }))
}

fn set_brightness(input: Value, _: &Requester) -> Result<Value, String> {
    let backend = handle()?;
    let level = level_de(&input, "level")?;
    let snapshot = leer(backend, Want { displays: true, ..Default::default() })?;
    let Some(display) = pick_display(&snapshot.displays) else {
        return Err("Este equipo no tiene una pantalla con brillo ajustable.".to_string());
    };
    backend.send(Cmd::Brightness(display.id, level as f32 / 100.0));
    Ok(json!({
        "display": display_id(&display.id),
        "name": display.name.as_str(),
        "level": level,
    }))
}

/// La pantalla a la que `system.set_brightness` le cambia el brillo: la primera con brillo
/// ajustable, como el slider principal de Sistema. Puro a propósito.
fn pick_display(displays: &[Display]) -> Option<&Display> {
    displays.iter().find(|display| display.brightness.is_some())
}

fn set_awake(input: Value, _: &Requester) -> Result<Value, String> {
    let backend = handle()?;
    let on = bool_de(&input, "on")?;
    backend.send(Cmd::Awake(on));
    let snapshot = leer(backend, Want::default())?;
    Ok(json!({ "awake": snapshot.awake }))
}

/// Un servidor local como JSON. Puro a propósito, para probarlo sin tocar el SO.
fn server_json(server: &crate::system::servers::Server) -> Value {
    json!({
        "pid": server.pid,
        "ports": server.ports,
        "label": server.label,
        "project": server.project,
        "age": server.age,
        "connections": server.connections,
        "idle": server.idle(),
        "title": server.title(),
    })
}

fn servers(_: Value, _: &Requester) -> Result<Value, String> {
    // En macOS el registro ya la marcó no disponible; esto cubre la llamada directa.
    servidores_disponibles()?;
    let servers: Vec<Value> = crate::system::servers::list().iter().map(server_json).collect();
    Ok(json!({ "servers": servers }))
}

/// Un porcentaje entero de 0 a 100.
fn level_de(input: &Value, nombre: &str) -> Result<u8, String> {
    let Some(raw) = input.get(nombre) else {
        return Err(format!("falta «{nombre}»"));
    };
    let Some(value) = raw.as_i64() else {
        return Err(format!("«{nombre}» debe ser un número entero entre 0 y 100."));
    };
    if !(0..=100).contains(&value) {
        return Err(format!("«{nombre}» debe estar entre 0 y 100 (llegó {value})."));
    }
    Ok(value as u8)
}

fn bool_de(input: &Value, nombre: &str) -> Result<bool, String> {
    input
        .get(nombre)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("falta «{nombre}» (true o false)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::os::{Mode, Vitals};

    fn display(id: DisplayId, name: &str, primary: bool, brightness: Option<f32>) -> Display {
        Display {
            id,
            name: name.into(),
            primary,
            brightness,
            device: "1".into(),
            mode: Some(Mode { width: 1512, height: 982, hz: 60, hidpi: true, key: 1 }),
            modes: Vec::new(),
        }
    }

    #[test]
    fn las_seis_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("system.status", Risk::Read),
                ("system.set_volume", Risk::Act),
                ("system.mute", Risk::Act),
                ("system.set_brightness", Risk::Act),
                ("system.set_awake", Risk::Act),
                ("system.servers", Risk::Read),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
    }

    #[test]
    fn los_porcentajes_son_enteros_de_cero_a_cien() {
        assert_eq!(level_de(&json!({ "level": 0 }), "level").unwrap(), 0);
        assert_eq!(level_de(&json!({ "level": 55 }), "level").unwrap(), 55);
        assert_eq!(level_de(&json!({ "level": 100 }), "level").unwrap(), 100);
        assert!(level_de(&json!({ "level": -1 }), "level").is_err());
        assert!(level_de(&json!({ "level": 101 }), "level").is_err());
        assert!(level_de(&json!({ "level": "50" }), "level").is_err());
        assert!(level_de(&json!({}), "level").is_err());
    }

    #[test]
    fn el_bool_se_exige() {
        assert!(bool_de(&json!({ "on": true }), "on").unwrap());
        assert!(!bool_de(&json!({ "on": false }), "on").unwrap());
        assert!(bool_de(&json!({ "on": "true" }), "on").is_err());
        assert!(bool_de(&json!({}), "on").is_err());
    }

    #[test]
    fn el_status_resume_volumen_brillo_y_vitals() {
        let snapshot = Snapshot {
            volume: 0.42,
            muted: true,
            battery: Some((80, true)),
            awake: true,
            displays: vec![
                display(DisplayId::Internal, "Pantalla del Mac", true, Some(0.65)),
                display(DisplayId::Monitor(7), "Externa", false, None),
            ],
            mic_muted: Some(false),
            vitals: Some(Vitals { cpu: 12.34, ram_used: 1024, ram_total: 4096, ..Default::default() }),
            ..Default::default()
        };
        let value = status_json(&snapshot);
        assert_eq!(value["volume"], json!(42));
        assert_eq!(value["muted"], json!(true));
        assert_eq!(value["brightness"], json!(65));
        assert_eq!(value["awake"], json!(true));
        assert_eq!(value["battery"], json!({ "percent": 80, "plugged": true }));
        assert_eq!(value["mic_muted"], json!(false));
        assert_eq!(value["cpu_percent"], json!(12.3));
        assert_eq!(value["ram_used_bytes"], json!(1024));
        assert_eq!(value["ram_total_bytes"], json!(4096));
        let displays = value["displays"].as_array().unwrap();
        assert_eq!(displays.len(), 2);
        assert_eq!(displays[0]["id"], json!("internal"));
        assert_eq!(displays[0]["brightness"], json!(65));
        assert_eq!(displays[1]["id"], json!(7));
        assert_eq!(displays[1]["brightness"], Value::Null);
    }

    #[test]
    fn sin_vitals_ni_bateria_los_campos_quedan_vacios() {
        let value = status_json(&Snapshot::default());
        assert_eq!(value["volume"], json!(0));
        assert_eq!(value["brightness"], Value::Null);
        assert_eq!(value["battery"], Value::Null);
        assert_eq!(value["cpu_percent"], Value::Null);
        assert_eq!(value["ram_total_bytes"], Value::Null);
        assert!(value["displays"].as_array().unwrap().is_empty());
    }

    #[test]
    fn el_brillo_va_a_la_primera_pantalla_que_lo_permite() {
        let displays = vec![
            display(DisplayId::Monitor(3), "Externa", false, None),
            display(DisplayId::Internal, "Interna", true, Some(0.5)),
        ];
        let chosen = pick_display(&displays).unwrap();
        assert_eq!(chosen.id, DisplayId::Internal);
        assert!(pick_display(&displays[..1]).is_none());
    }

    #[test]
    fn un_servidor_sale_con_sus_puertos_y_su_edad() {
        use crate::system::servers::Server;
        let server = Server {
            pid: 1234,
            ports: vec![3000, 3001],
            label: "Next.js".into(),
            project: Some("tienda".into()),
            age: Some(2 * 3600),
            connections: 0,
        };
        let out = server_json(&server);
        assert_eq!(out["pid"], json!(1234));
        assert_eq!(out["ports"], json!([3000, 3001]));
        assert_eq!(out["label"], json!("Next.js"));
        assert_eq!(out["project"], json!("tienda"));
        assert_eq!(out["age"], json!(7200));
        assert_eq!(out["connections"], json!(0));
        // Más de una hora sin conexiones: olvidado.
        assert_eq!(out["idle"], json!(true));
        assert_eq!(out["title"], json!("Next.js · tienda"));

        // Sin proyecto ni edad conocida: null, no un texto vacío.
        let bare = Server { project: None, age: None, connections: 2, ..server };
        let out = server_json(&bare);
        assert_eq!(out["project"], Value::Null);
        assert_eq!(out["age"], Value::Null);
        assert_eq!(out["idle"], json!(false));
        assert_eq!(out["title"], json!("Next.js"));
    }

    #[test]
    fn los_servidores_solo_existen_en_windows() {
        let action = actions().into_iter().find(|action| action.id == "system.servers").unwrap();
        assert_eq!(action.risk, Risk::Read);
        if cfg!(windows) {
            assert!((action.available)().is_ok());
        } else {
            assert!((action.available)().unwrap_err().contains("Windows"));
        }
    }
}
