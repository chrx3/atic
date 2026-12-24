//! Las acciones del celular (dominio `phone`): saber qué celulares hay, mandarles
//! archivos, textos y enlaces, hacerlos sonar, pedirles una foto y leer, contestar o
//! descartar sus avisos. Detrás va lo que `crate::phone` ya sabía hacer; aquí solo se
//! nombra, se valida la entrada y se resuelve el equipo (con «device» jamás se cae en
//! otro celular en silencio).
//!
//! Nada de esto mueve el mouse o el teclado de este PC ni controla pantallas: esas
//! capacidades no se publican como acciones a propósito (ver el plan).

use std::collections::HashMap;
use std::path::PathBuf;

use atic_sync::feature;
use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};

pub(super) fn actions() -> Vec<Action> {
    vec![
        Action {
            id: "phone.status",
            title: "Estado del celular",
            description: "Dice qué celulares están vinculados y cuáles están conectados ahora, con el id y el nombre de cada uno. De los conectados incluye las funciones que anunciaron y qué se puede hacer ahora con cada uno (campo «can»): recibir archivos, dejar un texto en su portapapeles, abrir enlaces, sonar, sacar una foto y mostrar avisos. Úsala primero cuando no sepas qué celular hay ni qué permite, o para sacar el id de un equipo antes de mandarle algo con «device».",
            input: json!({ "type": "object", "properties": {} }),
            risk: Risk::Read,
            available: always_available,
            run: status,
        },
        Action {
            id: "phone.send_file",
            title: "Mandar un archivo al celular",
            description: "Manda un archivo de este PC a un celular: llega a Descargas/Atic del celular, con un aviso para abrirlo. «path» es la ruta absoluta de un archivo que exista en este PC; «device» es opcional (el id de un celular conectado, ver phone.status) y sin él se manda a todos los conectados que saben recibir archivos. El envío sigue en segundo plano: esta acción contesta al tiro con «sending», el nombre y los equipos a los que va, pero el archivo termina de llegar después y el celular avisa al abrirlo; no esperes el archivo abierto con esta respuesta. Úsala para pasarle al celular un documento, una imagen, un APK o cualquier archivo de este PC.",
            input: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Ruta absoluta del archivo en este PC" },
                    "device": { "type": "string", "description": "Id de un celular conectado (opcional; sin él va a todos los que saben recibir archivos)" },
                },
                "required": ["path"],
            }),
            risk: Risk::SendOut,
            available: archivos_disponibles,
            run: send_file,
        },
        Action {
            id: "phone.send_text",
            title: "Mandar un texto al celular",
            description: "Le deja un texto en el portapapeles de un celular conectado, para pegarlo allá (una dirección, un código, un comando…). «text» es el texto tal cual; «device» es opcional (el id de un celular conectado) y sin él va a todos los conectados. Va directo al celular como envío puntual: a propósito no pasa por el portapapeles de este PC ni necesita que el portapapeles compartido de Ajustes esté prendido, pero por eso tampoco queda en el historial compartido de este PC. Devuelve «sent» y los equipos a los que se mandó (sale al canal sin esperar confirmación del celular). No cambia el portapapeles de este PC.",
            input: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "El texto que quedará copiado en el celular" },
                    "device": { "type": "string", "description": "Id de un celular conectado (opcional; sin él va a todos los conectados)" },
                },
                "required": ["text"],
            }),
            risk: Risk::SendOut,
            available: hay_celular,
            run: send_text,
        },
        Action {
            id: "phone.open_url",
            title: "Abrir un enlace en el celular",
            description: "Le manda un enlace web a un celular conectado para que lo abra en su navegador. Solo valen http:// y https:// (los demás se rechazan con un error claro). «device» es opcional (el id de un celular conectado) y sin él va al primero conectado que sabe abrir enlaces. Ojo: Atic Android puede preguntar antes de abrir (un cuadro con el sitio, o una notificación «Enlace de…» si el celular está bloqueado), así que no siempre se abre al tiro. Espera unos segundos la respuesta del celular y devuelve «state»: «opened» (se abrió), «declined» (no se abrió) o «pending» (espera a que el usuario lo toque); con «pending», pregunta después con phone.link_status y no lo des por abierto. Úsala para seguir en el celular algo que está abierto o pegado en este PC.",
            input: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "El enlace http:// o https:// a abrir en el celular" },
                    "device": { "type": "string", "description": "Id de un celular conectado (opcional; sin él va al primero que sabe abrir enlaces)" },
                },
                "required": ["url"],
            }),
            risk: Risk::SendOut,
            available: enlaces_disponibles,
            run: open_url,
        },
        Action {
            id: "phone.link_status",
            title: "Qué pasó con un enlace",
            description: "Dice qué pasó con un enlace que se mandó con phone.open_url: «opened» (se abrió en el celular), «declined» (el usuario no lo abrió) o «pending» (sigue esperando en el cuadro o en una notificación del celular). «url» es el enlace tal como se mandó; «device» es opcional (sin él, el último celular al que se mandó ese enlace). Se recuerda por 24 horas. Úsala cuando phone.open_url devolvió «pending» y necesitas saber si el usuario ya lo abrió.",
            input: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "El enlace tal como se mandó con phone.open_url" },
                    "device": { "type": "string", "description": "Id del celular (opcional; sin él, el último al que se mandó ese enlace)" },
                },
                "required": ["url"],
            }),
            risk: Risk::Read,
            available: always_available,
            run: link_status,
        },
        Action {
            id: "phone.ring",
            title: "Hacer sonar el celular",
            description: "Hace sonar un celular conectado para encontrarlo, o lo calla con «on»: false. «device» es opcional (el id de un celular conectado) y sin él suena el primero conectado que anuncia la función de sonar. «on» vale true por defecto. Devuelve si quedó sonando o en silencio y qué equipo era. Úsala cuando el celular está perdido por ahí y su dueño está en este PC.",
            input: json!({
                "type": "object",
                "properties": {
                    "device": { "type": "string", "description": "Id de un celular conectado (opcional; sin él suena el primero que sabe sonar)" },
                    "on": { "type": "boolean", "description": "true (por defecto) para hacerlo sonar; false para callarlo" },
                },
            }),
            risk: Risk::SendOut,
            available: sonar_disponible,
            run: ring,
        },
        Action {
            id: "phone.take_photo",
            title: "Pedir una foto al celular",
            description: "Le pide a un celular conectado que saque una foto con su cámara. «device» es opcional (el id de un celular conectado) y sin él va al primero conectado que sabe sacar fotos. La foto NO vuelve en esta respuesta: llega al portapapeles de este PC unos segundos después, si el celular la saca (si su dueño la cancela, no llega nada); pégala luego con Ctrl+V o tráela con la herramienta de portapapeles. Es sensible: Atic le pregunta al usuario antes de pedirla. Úsala solo cuando el usuario la pidió o la va a pegar enseguida.",
            input: json!({
                "type": "object",
                "properties": {
                    "device": { "type": "string", "description": "Id de un celular conectado (opcional; sin él va al primero que sabe sacar fotos)" },
                },
            }),
            risk: Risk::Sensitive,
            available: foto_disponible,
            run: take_photo,
        },
        Action {
            id: "phone.notices",
            title: "Ver los avisos del celular",
            description: "Lista los avisos que los celulares conectados tienen a la vista ahora en este PC (los mismos de la bandeja de la pill): app, título, texto, equipo, cuándo llegó y si se puede contestar desde aquí («can_reply»). «limit» recorta cuántos trae (por defecto 20, hasta 50). Cada aviso trae su «device» y su «key»: con esa pareja se contesta (phone.notice_reply) o se descarta (phone.notice_dismiss). Es sensible: Atic le pregunta al usuario antes de leerlos. Úsala para ver qué llegó al celular sin tocarlo: mensajes, llamadas perdidas, correos.",
            input: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Cuántos avisos traer como mucho (por defecto 20, hasta 50)" },
                },
            }),
            risk: Risk::Sensitive,
            available: avisos_disponibles,
            run: notices,
        },
        Action {
            id: "phone.notice_reply",
            title: "Contestar un aviso del celular",
            description: "Contesta un aviso del celular desde este PC, con la respuesta rápida que ofrece su app (WhatsApp, Telegram, Mensajes…). Necesita «device» (el celular), «key» (el aviso, de phone.notices) y «text» (lo que se escribe, tal cual saldrá). Solo vale si ese aviso trae «can_reply»: true; si no, la acción lo dice y no manda nada. El mensaje lo manda el celular, como si lo escribieras ahí. Es sensible: Atic le pregunta al usuario antes. Úsala para contestar un mensaje que llegó al celular teniendo las manos en el PC.",
            input: json!({
                "type": "object",
                "properties": {
                    "device": { "type": "string", "description": "El id del celular dueño del aviso" },
                    "key": { "type": "string", "description": "La clave del aviso, de phone.notices" },
                    "text": { "type": "string", "description": "La respuesta, tal como saldrá en el celular" },
                },
                "required": ["device", "key", "text"],
            }),
            risk: Risk::Sensitive,
            available: avisos_disponibles,
            run: notice_reply,
        },
        Action {
            id: "phone.notice_dismiss",
            title: "Descartar un aviso del celular",
            description: "Descarta un aviso del celular: se va de la bandeja de este PC y también del celular. Necesita «device» (el celular) y «key» (el aviso, de phone.notices). No contesta nada: solo lo quita de los dos lados. Es sensible: Atic le pregunta al usuario antes. Úsala para limpiar avisos ya leídos por otro lado.",
            input: json!({
                "type": "object",
                "properties": {
                    "device": { "type": "string", "description": "El id del celular dueño del aviso" },
                    "key": { "type": "string", "description": "La clave del aviso, de phone.notices" },
                },
                "required": ["device", "key"],
            }),
            risk: Risk::Sensitive,
            available: avisos_disponibles,
            run: notice_dismiss,
        },
    ]
}

/// Si hay al menos un celular conectado.
fn hay_celular() -> Result<(), String> {
    if crate::phone::connected_ids().is_empty() {
        Err("No hay un celular conectado.".to_string())
    } else {
        Ok(())
    }
}

/// Si hay un celular conectado que anunció la función `f` («que» es lo que no podría hacer).
fn hay_con(f: &str, que: &str) -> Result<(), String> {
    let connected = crate::phone::connected_ids();
    if connected.is_empty() {
        return Err("No hay un celular conectado.".to_string());
    }
    if connected.iter().any(|device| tiene(device, f)) {
        Ok(())
    } else {
        Err(format!("Ningún celular conectado puede {que} (función {f})."))
    }
}

fn archivos_disponibles() -> Result<(), String> {
    hay_con(feature::FILES, "recibir archivos")
}

fn enlaces_disponibles() -> Result<(), String> {
    hay_con(feature::LINKS, "abrir enlaces")
}

fn sonar_disponible() -> Result<(), String> {
    hay_con(feature::FIND, "sonar")
}

fn foto_disponible() -> Result<(), String> {
    hay_con(feature::PHOTO, "sacar una foto")
}

fn avisos_disponibles() -> Result<(), String> {
    hay_con(feature::NOTICES, "mostrar avisos")
}

/// Si ese celular anunció la función `f`.
fn tiene(device: &str, f: &str) -> bool {
    crate::phone::phone_features(device).iter().any(|x| x == f)
}

/// «Nombre» (id) de un equipo, o solo «id» si no se conoce su nombre.
fn nombre_y_id(device: &str) -> String {
    match crate::phone::device_name(device) {
        Some(name) if name != device => format!("«{name}» ({device})"),
        _ => format!("«{device}»"),
    }
}

/// El id de «device» en la entrada, recortado; `None` si no viene o viene vacío.
fn device_de(input: &Value) -> Option<String> {
    input
        .get("device")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|device| !device.is_empty())
        .map(str::to_string)
}

/// Un campo de texto requerido de la entrada. El registro ya lo revisa, pero la acción
/// no confía solo en eso.
fn campo(input: &Value, nombre: &str) -> Result<String, String> {
    input.get(nombre).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("falta «{nombre}»"))
}

/// El equipo de destino: el de «wanted» si viene (existe y está conectado, y anuncia
/// `f` si se pide), o el primero conectado que anuncia `f`. Con «wanted» jamás se cae
/// en otro equipo en silencio: si no vale, error.
fn resolver_con(wanted: Option<&str>, f: Option<&str>, que: &str) -> Result<String, String> {
    let connected = crate::phone::connected_ids();
    if connected.is_empty() {
        return Err("No hay un celular conectado.".to_string());
    }
    if let Some(wanted) = wanted {
        if !connected.iter().any(|id| id.as_str() == wanted) {
            return Err(format!("El celular {} no está conectado ahora.", nombre_y_id(wanted)));
        }
        if let Some(f) = f {
            if !tiene(wanted, f) {
                return Err(format!("El celular {} no puede {que} (función {f}).", nombre_y_id(wanted)));
            }
        }
        return Ok(wanted.to_string());
    }
    match f {
        Some(f) => connected
            .into_iter()
            .find(|id| tiene(id, f))
            .ok_or_else(|| format!("Ningún celular conectado puede {que} (función {f}).")),
        None => Ok(connected[0].clone()),
    }
}

/// Como [`resolver_con`], pero tomando «device» de la entrada.
fn resolver(input: &Value, f: Option<&str>, que: &str) -> Result<String, String> {
    resolver_con(device_de(input).as_deref(), f, que)
}

/// Los equipos de destino cuando la acción va a todos si no se dice cuál: el de
/// «device» si viene (validado como en [`resolver_con`]), o todos los conectados que
/// anuncian `f` (todos los conectados si `f` es `None`).
fn resolver_todos(input: &Value, f: Option<&str>, que: &str) -> Result<Vec<String>, String> {
    if let Some(wanted) = device_de(input) {
        return Ok(vec![resolver_con(Some(&wanted), f, que)?]);
    }
    let connected = crate::phone::connected_ids();
    if connected.is_empty() {
        return Err("No hay un celular conectado.".to_string());
    }
    let targets: Vec<String> = connected.into_iter().filter(|device| f.is_none_or(|f| tiene(device, f))).collect();
    if targets.is_empty() {
        return match f {
            Some(f) => Err(format!("Ningún celular conectado puede {que} (función {f}).")),
            None => Err("No hay un celular conectado.".to_string()),
        };
    }
    Ok(targets)
}

fn status(_: Value, _: &Requester) -> Result<Value, String> {
    let estado = crate::phone::status();
    let devices: Vec<DeviceStat> = estado
        .devices
        .iter()
        .map(|(id, name, connected)| DeviceStat {
            id: id.clone(),
            name: name.clone(),
            connected: *connected,
            features: if *connected { crate::phone::phone_features(id) } else { Vec::new() },
        })
        .collect();
    Ok(status_json(&devices, estado.clipboard))
}

/// Un celular vinculado, tal como lo ve `phone.status` (con sus funciones anunciadas
/// solo si está conectado).
struct DeviceStat {
    id: String,
    name: String,
    connected: bool,
    features: Vec<String>,
}

/// La respuesta de `phone.status` a partir de los equipos: quién está y qué se puede
/// hacer ahora con cada uno. Puro a propósito, para probarlo sin un celular de verdad.
fn status_json(devices: &[DeviceStat], clipboard_shared: bool) -> Value {
    let list: Vec<Value> = devices
        .iter()
        .map(|device| {
            let features = if device.connected { device.features.clone() } else { Vec::new() };
            json!({
                "id": device.id,
                "name": device.name,
                "connected": device.connected,
                "features": features,
                "can": can_json(device.connected, &features),
            })
        })
        .collect();
    json!({
        "devices": list,
        "connected": devices.iter().any(|device| device.connected),
        "clipboard_shared": clipboard_shared,
    })
}

/// Qué se puede hacer ahora con un equipo, por las funciones que anunció. «text» no
/// pide función: cualquier celular conectado recibe un texto en su portapapeles.
fn can_json(connected: bool, features: &[String]) -> Value {
    let tiene = |f: &str| connected && features.iter().any(|x| x == f);
    json!({
        "files": tiene(feature::FILES),
        "text": connected,
        "links": tiene(feature::LINKS),
        "ring": tiene(feature::FIND),
        "photo": tiene(feature::PHOTO),
        "notices": tiene(feature::NOTICES),
    })
}

fn send_file(input: Value, _: &Requester) -> Result<Value, String> {
    let raw = campo(&input, "path")?;
    let path = validate_file_path(&raw)?;
    // La ruta real, sin enlaces simbólicos: es la que se revisa y la que se manda.
    let path = std::fs::canonicalize(&path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("El archivo no existe en este PC: «{}».", path.display()),
        _ => format!("No se pudo revisar el archivo «{}»: {error}", path.display()),
    })?;
    if is_atic_secret(&path) {
        return Err("Ese archivo guarda las llaves con que los agentes hablan con Atic: no se manda a ningún lado.".to_string());
    }
    let meta = std::fs::metadata(&path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("El archivo no existe en este PC: «{}».", path.display()),
        _ => format!("No se pudo revisar el archivo «{}»: {error}", path.display()),
    })?;
    if !meta.is_file() {
        return Err(format!("«{}» no es un archivo (es una carpeta u otra cosa): manda la ruta de un archivo.", path.display()));
    }
    if meta.len() > atic_sync::MAX_FILE_BYTES {
        return Err("El archivo es demasiado grande para mandarlo al celular (el tope de Atic es 2 GiB).".to_string());
    }
    let targets = resolver_todos(&input, Some(feature::FILES), "recibir archivos")?;
    let mut recipients = Vec::new();
    for device in &targets {
        if crate::phone::send_file_to(path.clone(), device) {
            recipients.push(device.clone());
        }
    }
    if recipients.is_empty() {
        return Err("No se pudo empezar el envío a ningún celular (¿siguen conectados?).".to_string());
    }
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(json!({ "sending": true, "file": file, "devices": recipients }))
}

/// ¿Es uno de los archivos con los tokens del hub (`hub.json`, `hub-sessions.json` y los de la
/// de desarrollo)? Con ellos cualquiera podría hablarle a Atic como un agente suyo.
fn is_atic_secret(path: &std::path::Path) -> bool {
    let Some(hub) = atic_core::AppDirs::new().ok().map(|dirs| dirs.hub_path()) else {
        return false;
    };
    ["hub.json", "hub-sessions.json", "hub-dev.json", "hub-sessions-dev.json"]
        .map(|name| hub.with_file_name(name))
        .iter()
        .filter_map(|secret| std::fs::canonicalize(secret).ok())
        .any(|secret| secret == path)
}

/// La forma de la ruta nomás (absoluta y con nombre de archivo): lo que hay en el disco
/// lo revisa quien corre la acción. Puro a propósito, para probarlo sin tocar archivos.
fn validate_file_path(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(format!("La ruta debe ser absoluta (en este PC): «{}».", path.display()));
    }
    if path.file_name().is_none() {
        return Err(format!("La ruta no nombra un archivo: «{}».", path.display()));
    }
    Ok(path)
}

fn send_text(input: Value, _: &Requester) -> Result<Value, String> {
    let text = campo(&input, "text")?;
    if text.trim().is_empty() {
        return Err("El texto está vacío: escribe lo que quieras dejar copiado en el celular.".to_string());
    }
    if text.len() > atic_sync::MAX_CLIP_BYTES {
        return Err("El texto es demasiado largo para mandarlo al celular (el tope es 64 KiB).".to_string());
    }
    let targets = resolver_todos(&input, None, "")?;
    let mut sent = Vec::new();
    for device in &targets {
        if crate::phone::send_text(device, &text) {
            sent.push(device.clone());
        }
    }
    if sent.is_empty() {
        return Err("No se pudo mandar el texto a ningún celular (¿siguen conectados?).".to_string());
    }
    Ok(json!({ "sent": true, "devices": sent }))
}

/// El enlace tal como podrá abrirse: recortado y solo si es web. Puro a propósito.
fn validate_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if atic_sync::is_web_url(url) {
        Ok(url.to_string())
    } else {
        Err("El enlace no es una URL web válida: solo se abren http:// o https://, sin espacios.".to_string())
    }
}

fn open_url(input: Value, _: &Requester) -> Result<Value, String> {
    let url = validate_url(&campo(&input, "url")?)?;
    let device = resolver(&input, Some(feature::LINKS), "abrir enlaces")?;
    if !crate::phone::open_on_phone_for(&device, &url) {
        return Err(format!("No se pudo mandar el enlace al celular {}.", nombre_y_id(&device)));
    }
    // Abriendo sin preguntar, el celular contesta al tiro; si pregunta, queda pendiente.
    let deadline = std::time::Instant::now() + LINK_WAIT;
    let mut opened = None;
    while std::time::Instant::now() < deadline {
        if let Some((_, Some(result))) = crate::phone::link_result(Some(&device), &url) {
            opened = Some(result);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let mut out = link_json(&device, &url, opened);
    out["sent"] = json!(true);
    Ok(out)
}

/// Lo que `phone.open_url` espera a que el celular cuente si abrió el enlace.
const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// El estado de un enlace mandado, como lo lee un agente. Puro a propósito.
fn link_json(device: &str, url: &str, opened: Option<bool>) -> Value {
    let (state, note) = match opened {
        Some(true) => ("opened", "El celular abrió el enlace."),
        Some(false) => ("declined", "El enlace no se abrió en el celular (el usuario no lo abrió o falló el navegador)."),
        None => (
            "pending",
            "El celular pregunta antes de abrir (un cuadro o una notificación «Enlace de…»): espera a que el usuario lo toque. No lo des por abierto; pregunta con phone.link_status.",
        ),
    };
    json!({ "device": device, "url": url, "state": state, "note": note })
}

fn link_status(input: Value, _: &Requester) -> Result<Value, String> {
    let url = campo(&input, "url")?;
    let wanted = input.get("device").and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty());
    match crate::phone::link_result(wanted, &url) {
        Some((device, opened)) => Ok(link_json(&device, url.trim(), opened)),
        None => Err(format!("No hay registro de que se haya mandado «{}» a un celular en las últimas 24 horas: mándalo con phone.open_url.", url.trim())),
    }
}

fn ring(input: Value, _: &Requester) -> Result<Value, String> {
    let on = input.get("on").and_then(Value::as_bool).unwrap_or(true);
    let device = resolver(&input, Some(feature::FIND), "sonar")?;
    if !crate::phone::ring_phone(&device, on) {
        return Err(format!("No se pudo hacer sonar el celular {}.", nombre_y_id(&device)));
    }
    Ok(json!({ "ringing": on, "device": device }))
}

fn take_photo(input: Value, _: &Requester) -> Result<Value, String> {
    let device = resolver(&input, Some(feature::PHOTO), "sacar una foto")?;
    if !crate::phone::take_photo_from(&device) {
        return Err(format!("No se le pudo pedir la foto al celular {}.", nombre_y_id(&device)));
    }
    Ok(json!({
        "asked": true,
        "device": device,
        "note": "La foto llega al portapapeles de este PC cuando el celular la saque; esta acción no espera a que salga.",
    }))
}

/// Cuántos avisos se traen: «limit» si viene (positivo, hasta 50) o 20 por defecto.
fn clamp_limit(limit: Option<i64>) -> Result<usize, String> {
    match limit {
        None => Ok(20),
        Some(n) if n <= 0 => Err("«limit» debe ser un número positivo de avisos a traer.".to_string()),
        Some(n) => Ok(n.min(50) as usize),
    }
}

fn notices(input: Value, _: &Requester) -> Result<Value, String> {
    let limit = clamp_limit(input.get("limit").and_then(Value::as_i64))?;
    let alerts = crate::phone::alerts();
    let mut names: HashMap<String, String> = HashMap::new();
    for alert in &alerts {
        if let crate::phone::Alert::Notice { device, .. } = alert {
            names.entry(device.clone()).or_insert_with(|| crate::phone::device_name(device).unwrap_or_else(|| device.clone()));
        }
    }
    Ok(json!({ "notices": notices_json(&alerts, limit, &names) }))
}

/// Los avisos (no las llamadas ni los pedidos de acceso) como JSON, con el nombre de
/// cada equipo, hasta `limit`. Puro a propósito: recibe los nombres ya resueltos.
fn notices_json(alerts: &[crate::phone::Alert], limit: usize, names: &HashMap<String, String>) -> Vec<Value> {
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    for alert in alerts {
        let crate::phone::Alert::Notice { device, key, app, title, text, at_ms, can_reply, .. } = alert else {
            continue;
        };
        out.push(json!({
            "device": device,
            "device_name": names.get(device).cloned().unwrap_or_else(|| device.clone()),
            "key": key,
            "app": app,
            "title": title,
            "text": text,
            "at_ms": at_ms,
            "can_reply": can_reply,
        }));
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn notice_reply(input: Value, _: &Requester) -> Result<Value, String> {
    let wanted = campo(&input, "device")?;
    let device = resolver_con(Some(&wanted), Some(feature::NOTICES), "contestar avisos")?;
    let key = campo(&input, "key")?.trim().to_string();
    if key.is_empty() {
        return Err("«key» está vacía: usa la clave que trae el aviso en phone.notices.".to_string());
    }
    let text = campo(&input, "text")?;
    if text.trim().is_empty() {
        return Err("La respuesta está vacía: escribe lo que quieres contestar.".to_string());
    }
    let can_reply = crate::phone::alerts().iter().find_map(|alert| match alert {
        crate::phone::Alert::Notice { device: d, key: k, can_reply, .. } if d == &device && k == &key => Some(*can_reply),
        _ => None,
    });
    match can_reply {
        None => {
            return Err(format!(
                "Ese aviso ya no está a la vista en este PC (clave «{key}» en {}): revísalo con phone.notices.",
                nombre_y_id(&device)
            ))
        }
        Some(false) => return Err("Ese aviso no se puede contestar desde aquí: su app no ofrece respuesta rápida (mira «can_reply» en phone.notices).".to_string()),
        Some(true) => {}
    }
    if !crate::phone::notice_reply(&device, &key, &text) {
        return Err(format!("El celular {} no recibió la respuesta.", nombre_y_id(&device)));
    }
    Ok(json!({ "replied": true, "device": device, "key": key }))
}

fn notice_dismiss(input: Value, _: &Requester) -> Result<Value, String> {
    let wanted = campo(&input, "device")?;
    let device = resolver_con(Some(&wanted), Some(feature::NOTICES), "descartar avisos")?;
    let key = campo(&input, "key")?.trim().to_string();
    if key.is_empty() {
        return Err("«key» está vacía: usa la clave que trae el aviso en phone.notices.".to_string());
    }
    let present = crate::phone::alerts().iter().any(|alert| matches!(alert, crate::phone::Alert::Notice { device: d, key: k, .. } if d == &device && k == &key));
    if !present {
        return Err(format!("Ese aviso ya no está a la vista en este PC (clave «{key}» en {}): revísalo con phone.notices.", nombre_y_id(&device)));
    }
    if !crate::phone::notice_dismiss(&device, &key) {
        return Err(format!("El celular {} no recibió el pedido de descartar el aviso.", nombre_y_id(&device)));
    }
    Ok(json!({ "dismissed": true, "device": device, "key": key }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_estado_de_un_enlace_se_lee_claro() {
        assert_eq!(link_json("d1", "https://a.cl", Some(true))["state"], json!("opened"));
        assert_eq!(link_json("d1", "https://a.cl", Some(false))["state"], json!("declined"));
        let pending = link_json("d1", "https://a.cl", None);
        assert_eq!(pending["state"], json!("pending"));
        assert!(pending["note"].as_str().unwrap().contains("phone.link_status"));
    }

    #[test]
    fn las_acciones_con_sus_riesgos() {
        let actions = actions();
        let ids: Vec<(&str, Risk)> = actions.iter().map(|action| (action.id, action.risk)).collect();
        assert_eq!(
            ids,
            vec![
                ("phone.status", Risk::Read),
                ("phone.send_file", Risk::SendOut),
                ("phone.send_text", Risk::SendOut),
                ("phone.open_url", Risk::SendOut),
                ("phone.link_status", Risk::Read),
                ("phone.ring", Risk::SendOut),
                ("phone.take_photo", Risk::Sensitive),
                ("phone.notices", Risk::Sensitive),
                ("phone.notice_reply", Risk::Sensitive),
                ("phone.notice_dismiss", Risk::Sensitive),
            ]
        );
        for action in &actions {
            assert!(action.input.is_object(), "{}", action.id);
            assert!(!action.title.is_empty(), "{}", action.id);
            assert!(!action.description.is_empty(), "{}", action.id);
        }
    }

    #[test]
    fn solo_valen_enlaces_web() {
        assert_eq!(validate_url("https://atic.app/precios?x=1#y").unwrap(), "https://atic.app/precios?x=1#y");
        // Los bordes se recortan antes de revisar.
        assert_eq!(validate_url("  http://192.168.1.4:8080  ").unwrap(), "http://192.168.1.4:8080");
        for url in ["", "https://", "file:///etc/passwd", "javascript:alert(1)", "www.atic.app", "https://a.com/con espacio", "ftp://a.com"] {
            assert!(validate_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn la_ruta_debe_ser_absoluta_y_nombrar_un_archivo() {
        for path in ["", "nota.txt", "docs/nota.txt", "./nota.txt", "../nota.txt"] {
            assert!(validate_file_path(path).is_err(), "{path}");
        }
        // `/` no nombra un archivo (y en Windows tampoco es absoluta): en los dos lados es error.
        assert!(validate_file_path("/").is_err());
        assert!(validate_file_path("//").is_err());
        let absolute = std::env::temp_dir().join("nota.txt");
        assert_eq!(validate_file_path(&absolute.to_string_lossy()).unwrap(), absolute);
    }

    #[test]
    fn el_status_dice_que_se_puede_hacer_con_cada_equipo() {
        let devices = vec![
            DeviceStat {
                id: "equipo-1".into(),
                name: "Galaxy S24".into(),
                connected: true,
                features: vec![feature::FILES.into(), feature::LINKS.into(), feature::FIND.into()],
            },
            DeviceStat { id: "equipo-2".into(), name: "Pixel".into(), connected: true, features: Vec::new() },
            DeviceStat { id: "equipo-3".into(), name: "Viejo".into(), connected: false, features: vec![feature::FILES.into()] },
        ];
        let status = status_json(&devices, true);
        assert_eq!(status["connected"], json!(true));
        assert_eq!(status["clipboard_shared"], json!(true));
        let list = status["devices"].as_array().unwrap();
        assert_eq!(list.len(), 3);
        // El conectado que anunció files/links/find: eso puede, lo demás no.
        assert_eq!(list[0]["id"], json!("equipo-1"));
        assert_eq!(list[0]["name"], json!("Galaxy S24"));
        assert_eq!(list[0]["features"], json!([feature::FILES, feature::LINKS, feature::FIND]));
        assert_eq!(
            list[0]["can"],
            json!({ "files": true, "text": true, "links": true, "ring": true, "photo": false, "notices": false })
        );
        // Conectado sin funciones anunciadas: solo texto, que no pide función.
        assert_eq!(
            list[1]["can"],
            json!({ "files": false, "text": true, "links": false, "ring": false, "photo": false, "notices": false })
        );
        // Desconectado: sin funciones a la vista y nada que hacer ahora.
        assert_eq!(list[2]["connected"], json!(false));
        assert_eq!(list[2]["features"], json!([]));
        assert_eq!(
            list[2]["can"],
            json!({ "files": false, "text": false, "links": false, "ring": false, "photo": false, "notices": false })
        );
        // Sin equipos: nadie conectado, pero el estado se puede afirmar igual.
        let empty = status_json(&[], false);
        assert_eq!(empty["connected"], json!(false));
        assert_eq!(empty["clipboard_shared"], json!(false));
        assert!(empty["devices"].as_array().unwrap().is_empty());
    }

    #[test]
    fn el_limite_de_avisos_tiene_piso_y_techo() {
        assert_eq!(clamp_limit(None).unwrap(), 20);
        assert_eq!(clamp_limit(Some(1)).unwrap(), 1);
        assert_eq!(clamp_limit(Some(50)).unwrap(), 50);
        assert_eq!(clamp_limit(Some(1000)).unwrap(), 50);
        assert!(clamp_limit(Some(0)).is_err());
        assert!(clamp_limit(Some(-3)).is_err());
    }

    #[test]
    fn los_avisos_salen_con_su_equipo_y_sin_las_llamadas() {
        let avisos = vec![
            crate::phone::Alert::Notice {
                device: "equipo-1".into(),
                key: "0|com.whatsapp|1".into(),
                app: "com.whatsapp".into(),
                title: "Ana".into(),
                text: "¿Vienes?".into(),
                at_ms: 111,
                can_reply: true,
                icon: None,
            },
            crate::phone::Alert::Call { device: "equipo-1".into(), name: "Ana".into(), incoming: true, since_ms: None, can_answer: true, can_hang_up: true },
            crate::phone::Alert::Notice {
                device: "equipo-2".into(),
                key: "0|com.banco|2".into(),
                app: "com.banco".into(),
                title: "Banco".into(),
                text: "Tu código es 123".into(),
                at_ms: 222,
                can_reply: false,
                icon: None,
            },
        ];
        let mut names = HashMap::new();
        names.insert("equipo-1".to_string(), "Galaxy S24".to_string());
        let list = notices_json(&avisos, 20, &names);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["device"], json!("equipo-1"));
        assert_eq!(list[0]["device_name"], json!("Galaxy S24"));
        assert_eq!(list[0]["key"], json!("0|com.whatsapp|1"));
        assert_eq!(list[0]["app"], json!("com.whatsapp"));
        assert_eq!(list[0]["title"], json!("Ana"));
        assert_eq!(list[0]["text"], json!("¿Vienes?"));
        assert_eq!(list[0]["at_ms"], json!(111));
        assert_eq!(list[0]["can_reply"], json!(true));
        // Sin nombre conocido en el mapa: se muestra el id, no se inventa otro.
        assert_eq!(list[1]["device_name"], json!("equipo-2"));
        assert_eq!(list[1]["can_reply"], json!(false));
        assert_eq!(notices_json(&avisos, 1, &names).len(), 1);
        assert!(notices_json(&avisos, 0, &names).is_empty());
    }
}
