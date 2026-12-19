//! Hub de mentira para los tests: un `TcpListener` en un hilo que responde
//! JSON fijo por ruta, más un `hub.json` temporal al que apunta `ATIC_HUB_JSON`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};

fn acciones_falsas() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({"id":"phone.send_file","title":"Mandar un archivo al celular","description":"Envía un archivo del PC al celular emparejado.","input":{"type":"object","properties":{"path":{"type":"string"},"device":{"type":"string"}},"required":["path"]},"risk":"send_out","available":true,"reason":null}),
        json!({"id":"phone.open_url","title":"Abrir un enlace en el celular","description":"Abre un enlace en el navegador del celular.","input":{"type":"object","properties":{"url":{"type":"string"},"device":{"type":"string"}},"required":["url"]},"risk":"send_out","available":true,"reason":null}),
        json!({"id":"phone.send_text","title":"Mandar un texto al celular","description":"Manda un texto al celular emparejado.","input":{"type":"object","properties":{"text":{"type":"string"},"device":{"type":"string"}},"required":["text"]},"risk":"send_out","available":false,"reason":"No hay celular conectado."}),
        json!({"id":"phone.ring","title":"Hacer sonar el celular","description":"Hace sonar el celular emparejado.","input":{"type":"object","properties":{"device":{"type":"string"},"on":{"type":"boolean"}}},"risk":"send_out","available":true,"reason":null}),
        json!({"id":"phone.status","title":"Estado del celular","description":"Muestra el estado del celular emparejado.","input":{"type":"object","properties":{}},"risk":"read","available":true,"reason":null}),
        json!({"id":"atic.status","title":"Estado de Atic","description":"Estado general de Atic.","input":{"type":"object","properties":{}},"risk":"read","available":true,"reason":null}),
        json!({"id":"clipboard.recent","title":"Clipboard reciente","description":"Lo último copiado.","input":{"type":"object","properties":{}},"risk":"read","available":false,"reason":"El clipboard está apagado en Ajustes."}),
    ]
}

/// Filtra el catálogo falso según `domain` y `q` de la query.
fn catalogo_falso(ruta: &str) -> serde_json::Value {
    let mut acciones = acciones_falsas();
    if let Some((_, query)) = ruta.split_once('?') {
        for par in query.split('&') {
            let Some((clave, valor)) = par.split_once('=') else { continue };
            let valor = valor.replace('+', " ").to_lowercase();
            match clave {
                "domain" => acciones.retain(|a| {
                    a["id"].as_str().unwrap_or("").starts_with(&format!("{valor}."))
                }),
                "q" => acciones.retain(|a| {
                    let texto = format!(
                        "{} {} {}",
                        a["id"].as_str().unwrap_or(""),
                        a["title"].as_str().unwrap_or(""),
                        a["description"].as_str().unwrap_or("")
                    )
                    .to_lowercase();
                    texto.contains(&valor)
                }),
                _ => {}
            }
        }
    }
    serde_json::json!({ "actions": acciones })
}

/// Respuestas fijas por `(método, ruta)`.
pub fn responder(metodo: &str, ruta: &str, cuerpo: &[u8]) -> (u16, String) {
    let base = ruta.split('?').next().unwrap_or(ruta);
    let pedido: serde_json::Value = serde_json::from_slice(cuerpo).unwrap_or_default();
    if pedido.get("session").and_then(|s| s.as_str()) == Some("code_closed") {
        return (
            403,
            r#"{"error":{"code":"code_closed","message":"Atic Code no está abierto: ábrelo para delegar."}}"#
                .to_string(),
        );
    }
    let json = match (metodo, base) {
        ("GET", "/v1/actions") => catalogo_falso(ruta).to_string(),
        ("POST", "/v1/actions/run") => {
            let id = pedido["id"].as_str().unwrap_or("");
            let input = &pedido["input"];
            return match id {
                "test.images" => (
                    200,
                    serde_json::json!({"id": id, "ok": true, "result": {
                        "path": "/tmp/captura.png",
                        "images": [
                            {"mime": "image/jpeg", "data": "AAAA", "caption": "1.5 s"},
                            {"mime": "image/png", "data": "BBBB"}
                        ]
                    }})
                    .to_string(),
                ),
                "phone.status" | "phone.send_file" | "phone.open_url" | "phone.ring" => {
                    let result = match id {
                        "phone.status" => serde_json::json!({"connected": true, "device": "cel-1"}),
                        "phone.send_file" => {
                            serde_json::json!({"sent": true, "path": input["path"]})
                        }
                        "phone.open_url" => serde_json::json!({"opened": input["url"]}),
                        _ => serde_json::json!({"ringing": input["on"].as_bool().unwrap_or(true)}),
                    };
                    (
                        200,
                        serde_json::json!({"id": id, "ok": true, "result": result}).to_string(),
                    )
                }
                "phone.send_text" => (
                    409,
                    r#"{"error":{"code":"unavailable","message":"No hay celular conectado."}}"#
                        .to_string(),
                ),
                "test.denied" => (
                    403,
                    r#"{"error":{"code":"denied","message":"El usuario no permitió la acción."}}"#
                        .to_string(),
                ),
                _ => (
                    404,
                    serde_json::json!({"error":{"code":"not_found","message":format!("No existe la acción «{id}».")}})
                        .to_string(),
                ),
            };
        }
        ("GET", "/v1/health") => r#"{"version":"0.0.0-test","pid":1}"#.to_string(),
        ("GET", "/v1/agents") => r#"{"agents":[
            {"id":"claude-code","name":"Claude Code","available":true,"blurb":"Planes."},
            {"id":"codex","name":"Codex","available":true,"blurb":"Parches."},
            {"id":"cursor","name":"Cursor","available":false,"blurb":"Aplica."},
            {"id":"opencode","name":"OpenCode","available":false,"blurb":"Liviano."}
        ]}"#
        .to_string(),
        ("GET", "/v1/sessions") => r#"{"sessions":[]}"#.to_string(),
        ("POST", "/v1/delegate" | "/v1/prompt") if pedido["mode"] != "wait" => r#"{"session":"s1","backend":"codex","status":"running","text":"","hint":"Termina tu turno; el resultado te llega solo cuando termine.","elapsed_s":0}"#.to_string(),
        ("POST", "/v1/delegate") => r#"{"session":"s1","backend":"codex","status":"timeout","text":"parcial","hint":"Termina tu turno; el resultado te llega solo cuando termine.","elapsed_s":50}"#.to_string(),
        ("POST", "/v1/prompt") => r#"{"session":"s1","backend":"codex","status":"done","text":"hola","hint":null,"elapsed_s":3}"#.to_string(),
        ("POST", "/v1/wait") => r#"{"session":"s1","backend":"codex","status":"done","text":"hola","hint":null,"elapsed_s":3}"#.to_string(),
        ("POST", "/v1/spawn") => r#"{"session":"s9"}"#.to_string(),
        ("POST", "/v1/cancel") => r#"{"session":"s1","status":"cancel_requested"}"#.to_string(),
        ("POST", "/v1/close") => r#"{"session":"s1","status":"closed"}"#.to_string(),
        _ => {
            let _ = cuerpo;
            return (404, r#"{"error":{"code":"bad_request","message":"Ruta desconocida."}}"#.to_string());
        }
    };
    let _ = cuerpo;
    (200, json)
}

/// Levanta el hub falso y entrega los POST recibidos para comprobar el contrato.
pub fn arrancar_con_pedidos() -> (u16, std::path::PathBuf, std::sync::mpsc::Receiver<(String, serde_json::Value)>) {
    let (envio, pedidos) = std::sync::mpsc::channel();
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let envio = envio.clone();
            std::thread::spawn(move || {
                let mut lector = BufReader::new(&conn);
                let mut primera = String::new();
                if lector.read_line(&mut primera).is_err() {
                    return;
                }
                let partes: Vec<&str> = primera.trim_end().splitn(3, ' ').collect();
                let (metodo, ruta) = if partes.len() == 3 {
                    (partes[0].to_string(), partes[1].to_string())
                } else {
                    ("".to_string(), "".to_string())
                };
                let mut largo = 0usize;
                loop {
                    let mut linea = String::new();
                    if lector.read_line(&mut linea).is_err() {
                        return;
                    }
                    if linea.trim_end().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = linea.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            largo = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut cuerpo = vec![0u8; largo.min(1024 * 1024)];
                if !cuerpo.is_empty() {
                    let _ = lector.read_exact(&mut cuerpo);
                }
                if metodo == "POST" {
                    let _ = envio.send((ruta.clone(), serde_json::from_slice(&cuerpo).unwrap()));
                }
                let (codigo, json) = responder(&metodo, &ruta, &cuerpo);
                let razon = if codigo == 200 { "OK" } else { "Error" };
                let resp = format!(
                    "HTTP/1.1 {codigo} {razon}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                let _ = (&conn).write_all(resp.as_bytes());
            });
        }
    });
    // `hub.json` temporal para este puerto.
    let dir = std::env::temp_dir().join(format!("atic-mcp-test-{n}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let ruta = dir.join("hub.json");
    std::fs::write(
        &ruta,
        format!(r#"{{"port":{port},"token":"t{n}","pid":1,"version":"0.0.0-test"}}"#),
    )
    .unwrap();
    (port, ruta, pedidos)
}
