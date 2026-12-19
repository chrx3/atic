//! `atic_actions`, `atic_run` y `atic_phone_*` contra el hub falso, por stdio
//! (cada test con su propio proceso y su propio `hub.json`, sin pisarse el env).

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};

struct Proceso(std::process::Child);

impl Drop for Proceso {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Cliente {
    _proceso: Proceso,
    stdin: std::process::ChildStdin,
    lector: BufReader<std::process::ChildStdout>,
    siguiente: u64,
}

impl Cliente {
    fn nuevo(hub_json: &std::path::Path, args: &[&str]) -> Self {
        let mut proceso = std::process::Command::new(env!("CARGO_BIN_EXE_atic-mcp"))
            .args(args)
            .env("ATIC_HUB_JSON", hub_json)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = proceso.stdin.take().unwrap();
        let lector = BufReader::new(proceso.stdout.take().unwrap());
        let mut cliente = Cliente {
            _proceso: Proceso(proceso),
            stdin,
            lector,
            siguiente: 1,
        };
        let init = cliente.pedir(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "prueba", "version": "0"}
            }),
        );
        assert!(init.get("result").is_some(), "initialize: {init}");
        cliente
            .stdin
            .write_all(b"{\"jsonrpc\": \"2.0\", \"method\": \"notifications/initialized\"}\n")
            .unwrap();
        cliente.stdin.flush().unwrap();
        cliente
    }

    fn pedir(&mut self, metodo: &str, params: Value) -> Value {
        let id = self.siguiente;
        self.siguiente += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": metodo, "params": params})
        )
        .unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut texto = String::new();
            self.lector.read_line(&mut texto).unwrap();
            assert!(!texto.trim().is_empty(), "el servidor cerró stdout");
            let respuesta: Value = serde_json::from_str(texto.trim()).unwrap();
            if respuesta.get("id") == Some(&json!(id)) {
                return respuesta;
            }
        }
    }

    fn llamar(&mut self, nombre: &str, args: Value) -> Value {
        let respuesta = self.pedir("tools/call", json!({"name": nombre, "arguments": args}));
        respuesta["result"].clone()
    }
}

#[test]
fn las_herramientas_de_acciones_se_publican_por_modo() {
    use atic_mcp::tools::{herramientas, ModoServidor};
    let nombres = |modo| -> Vec<String> {
        herramientas(modo)
            .into_iter()
            .map(|t| t.name.to_string())
            .collect()
    };

    let completo = nombres(ModoServidor::Completo);
    for esperada in [
        "atic_actions",
        "atic_run",
        "atic_phone_send_file",
        "atic_phone_open_url",
        "atic_phone_send_text",
        "atic_phone_ring",
        "atic_phone_status",
    ] {
        assert!(completo.contains(&esperada.to_string()), "falta {esperada} en completo");
    }

    let delegado = nombres(ModoServidor::Delegate);
    assert!(delegado.contains(&"atic_actions".to_string()));
    assert!(delegado.contains(&"atic_run".to_string()));
    assert!(delegado.iter().all(|n| !n.starts_with("atic_phone_")), "phone no va en delegate");
    assert!(delegado.iter().all(|n| !n.starts_with("atic_editor_")), "editor no va en delegate");

    let editor = nombres(ModoServidor::Editor);
    assert!(!editor.contains(&"atic_actions".to_string()));
    assert!(!editor.contains(&"atic_run".to_string()));

    let lista = herramientas(ModoServidor::Completo);
    let acciones = lista.iter().find(|t| t.name == "atic_actions").unwrap();
    let desc = acciones.description.as_deref().unwrap_or("");
    for texto in ["atic_run", "phone.send_file", "phone.open_url", "atic.status"] {
        assert!(desc.contains(texto), "la descripción de atic_actions debe nombrar {texto}");
    }
    let esquema = serde_json::to_value(&acciones.input_schema).unwrap();
    assert_eq!(esquema["additionalProperties"], false);
    for campo in ["domain", "q", "id"] {
        assert!(esquema["properties"].get(campo).is_some(), "falta {campo}: {esquema}");
    }

    let run = lista.iter().find(|t| t.name == "atic_run").unwrap();
    let esquema = serde_json::to_value(&run.input_schema).unwrap();
    assert_eq!(esquema["required"], json!(["id"]));
    assert!(esquema["properties"].get("input").is_some());

    let archivo = lista.iter().find(|t| t.name == "atic_phone_send_file").unwrap();
    let esquema = serde_json::to_value(&archivo.input_schema).unwrap();
    assert_eq!(esquema["required"], json!(["path"]));
    assert!(esquema["properties"].get("device").is_some());
}

#[test]
fn atic_actions_lista_y_busca_con_schema_segun_cantidad() {
    let (_port, hub_json, _pedidos) = common::arrancar_con_pedidos();
    let mut cliente = Cliente::nuevo(&hub_json, &["--host", "cursor"]);

    let todas = cliente.llamar("atic_actions", json!({}));
    assert_eq!(todas["isError"], false, "{todas}");
    let texto = todas["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("phone.send_file"));
    assert!(texto.contains("send_out"));
    assert!(texto.contains("riesgo read"));
    assert!(texto.contains("no disponible: No hay celular conectado"));
    assert!(texto.contains("clipboard.recent"));
    assert!(!texto.contains("input:"), "7 acciones: sin schemas: {texto}");

    let una = cliente.llamar("atic_actions", json!({"id": "phone.send_file"}));
    let texto = una["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("Mandar un archivo al celular"));
    assert!(texto.contains("\"path\""), "schema de la acción concreta: {texto}");
    assert!(!texto.contains("phone.open_url"));

    let phone = cliente.llamar("atic_actions", json!({"domain": "phone"}));
    let texto = phone["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("phone.status"));
    assert!(!texto.contains("atic.status"), "domain phone filtra: {texto}");
    assert!(texto.contains("input:"), "5 acciones: con schemas: {texto}");

    let url = cliente.llamar("atic_actions", json!({"q": "enlace"}));
    let texto = url["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("phone.open_url"));
    assert!(!texto.contains("phone.ring"));
}

#[test]
fn atic_run_devuelve_el_result_y_errores_como_herramienta() {
    let (_port, hub_json, pedidos) = common::arrancar_con_pedidos();
    let mut cliente = Cliente::nuevo(&hub_json, &["--host", "cursor"]);

    let ok = cliente.llamar("atic_run", json!({"id": "phone.status", "input": {}}));
    assert_eq!(ok["isError"], false, "{ok}");
    assert_eq!(
        ok["content"][0]["text"].as_str().unwrap(),
        r#"{"connected":true,"device":"cel-1"}"#
    );
    let (ruta, cuerpo) = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ruta, "/v1/actions/run");
    assert_eq!(cuerpo, json!({"id": "phone.status", "input": {}}));

    let no_existe = cliente.llamar("atic_run", json!({"id": "nope.nada"}));
    assert_eq!(no_existe["isError"], true, "{no_existe}");
    let texto = no_existe["content"][0]["text"].as_str().unwrap();
    assert!(
        texto.contains("not_found") && texto.contains("atic_actions"),
        "not_found sugiere atic_actions: {texto}"
    );
    let (_, cuerpo) = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(cuerpo["input"], json!({}), "sin input se manda objeto vacío");

    let no_disponible =
        cliente.llamar("atic_run", json!({"id": "phone.send_text", "input": {"text": "hola"}}));
    assert_eq!(no_disponible["isError"], true, "{no_disponible}");
    let texto = no_disponible["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("No hay celular conectado"), "{texto}");
    assert!(texto.contains("unavailable"), "{texto}");
    let _ = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();

    let negada = cliente.llamar("atic_run", json!({"id": "test.denied"}));
    assert_eq!(negada["isError"], true, "{negada}");
    let texto = negada["content"][0]["text"].as_str().unwrap();
    assert!(texto.contains("usuario no permitió"), "{texto}");
    let _ = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn atic_run_devuelve_las_imagenes_del_result_como_imagenes() {
    let (_port, hub_json, pedidos) = common::arrancar_con_pedidos();
    let mut cliente = Cliente::nuevo(&hub_json, &["--host", "cursor"]);

    let r = cliente.llamar("atic_run", json!({"id": "test.images"}));
    assert_eq!(r["isError"], false, "{r}");
    let contenido = r["content"].as_array().unwrap();
    // Texto del resultado, y por imagen: la imagen y, si trae, su caption.
    assert_eq!(contenido.len(), 4, "{r}");
    assert_eq!(contenido[0]["type"], "text");
    let texto = contenido[0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(texto).unwrap(), json!({"path": "/tmp/captura.png"}));
    assert!(!texto.contains("AAAA") && !texto.contains("images"), "sin el base64 en el texto: {texto}");
    assert_eq!(contenido[1]["type"], "image");
    assert_eq!(contenido[1]["data"], "AAAA");
    assert_eq!(contenido[1]["mimeType"], "image/jpeg");
    assert_eq!(contenido[2]["type"], "text");
    assert_eq!(contenido[2]["text"], "1.5 s");
    assert_eq!(contenido[3]["type"], "image");
    assert_eq!(contenido[3]["data"], "BBBB");
    assert_eq!(contenido[3]["mimeType"], "image/png");
    let (ruta, cuerpo) = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ruta, "/v1/actions/run");
    assert_eq!(cuerpo["id"], "test.images");
}

#[test]
fn atic_phone_send_file_ejecuta_la_accion_del_celular() {
    let (_port, hub_json, pedidos) = common::arrancar_con_pedidos();
    let mut cliente = Cliente::nuevo(&hub_json, &["--host", "cursor"]);

    let r = cliente.llamar(
        "atic_phone_send_file",
        json!({"path": "/tmp/foto.jpg", "device": "cel-1"}),
    );
    assert_eq!(r["isError"], false, "{r}");
    let resultado: Value =
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(resultado, json!({"sent": true, "path": "/tmp/foto.jpg"}));
    let (ruta, cuerpo) = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ruta, "/v1/actions/run");
    assert_eq!(
        cuerpo,
        json!({"id": "phone.send_file", "input": {"path": "/tmp/foto.jpg", "device": "cel-1"}})
    );

    let estado = cliente.llamar("atic_phone_status", json!({}));
    assert_eq!(estado["isError"], false, "{estado}");
    assert!(estado["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("connected"));
    let (ruta, cuerpo) = pedidos.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(ruta, "/v1/actions/run");
    assert_eq!(cuerpo, json!({"id": "phone.status", "input": {}}));
}

#[test]
fn code_closed_contesta_el_mismo_copy_de_hub_ausente() {
    let (_port, hub_json, _pedidos) = common::arrancar_con_pedidos();
    let mut cliente = Cliente::nuevo(&hub_json, &["--host", "cursor"]);
    let r = cliente.llamar("atic_cancel", json!({"session": "code_closed"}));
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(r["content"][0]["text"], atic_mcp::hub_client::HUB_MISSING);

    let fallo = atic_mcp::hub_client::HubFallo::Error(atic_mcp::payload::HubError {
        code: "code_closed".into(),
        message: "Atic Code no está abierto: ábrelo para delegar.".into(),
        data: None,
    });
    assert_eq!(fallo.mensaje(), atic_mcp::hub_client::HUB_MISSING);
}
