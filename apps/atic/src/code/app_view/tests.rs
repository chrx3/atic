//! El ciclo de vida de una copia: sin aprobación no corre nada, con ella corre, se lee y se
//! cierra. Los de navegador y ventana van con `--ignored`: necesitan uno instalado o pantalla.

use super::*;

/// Las copias y el archivo de aprobaciones son de todo el proceso: de a una.
static LOCK: Mutex<()> = Mutex::new(());

struct Fixture {
    asker: Asker,
}

impl Fixture {
    /// Un proyecto de mentira (sin git) con su `.atic/app.json`.
    fn new(name: &str, app: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("atic-app-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".atic")).unwrap();
        std::fs::write(dir.join(config::CONFIG_FILE), app).unwrap();
        let asker = Asker { key: format!("test-{name}"), parent: None, title: name.into(), cwd: dir, worktree: None };
        Self { asker }
    }

    /// Lo que hace el botón «Aprobar».
    fn approve(&self) {
        let project = config::locate(&self.asker.cwd, None);
        config::trust(&project.repo, &config::load(&project).unwrap()).unwrap();
    }

    fn call(&self, body: Value) -> HubReply {
        serve(&self.asker, body)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.call(json!({ "action": "stop" }));
        close(&self.asker.key);
        let _ = std::fs::remove_dir_all(&self.asker.cwd);
    }
}

#[cfg(unix)]
fn shell_app(kind: &str, script: &str, extra: &str) -> String {
    format!(r#"{{"kind": "{kind}", "run": ["/bin/sh", "-c", "{script}"]{extra}}}"#)
}

#[cfg(unix)]
#[test]
fn sin_aprobacion_no_corre_nada_y_al_cambiar_se_pide_de_nuevo() {
    let _lock = locked(&LOCK);
    let fixture = Fixture::new("aprobar", &shell_app("terminal", "echo hola > corrio; echo listo", ""));
    let mark = fixture.asker.cwd.join("corrio");
    for action in ["start", "screenshot"] {
        let fault = fixture.call(json!({ "action": action })).unwrap_err();
        assert_eq!(fault.code, if action == "start" { "needs_user" } else { "not_found" });
    }
    assert!(!mark.exists());

    fixture.approve();
    let answer = fixture.call(json!({ "action": "start" })).unwrap();
    assert_eq!(answer["status"], "exited");
    assert!(answer["log"].as_str().unwrap().contains("listo"), "{answer}");
    assert!(mark.exists());

    // Otro comando: la aprobación anterior ya no vale.
    std::fs::remove_file(&mark).unwrap();
    std::fs::write(fixture.asker.cwd.join(config::CONFIG_FILE), shell_app("terminal", "echo otro > corrio", "")).unwrap();
    assert_eq!(fixture.call(json!({ "action": "start" })).unwrap_err().code, "needs_user");
    assert!(!mark.exists());
}

#[cfg(unix)]
#[test]
fn una_copia_en_marcha_se_lee_y_se_cierra() {
    let _lock = locked(&LOCK);
    let app = shell_app("terminal", "echo servidor listo; echo ${TMP}; sleep 60", r#", "ready": {"log": "servidor listo"}"#);
    let fixture = Fixture::new("cerrar", &app);
    fixture.approve();
    assert_eq!(fixture.call(json!({ "action": "start" })).unwrap()["status"], "ready");
    let session = session_of(&fixture.asker.key).unwrap();
    let tree = locked(&session.state).tree.clone().unwrap();
    assert!(session.dir.is_dir() && tree.exit().is_none());

    let answer = fixture.call(json!({ "action": "screenshot" })).unwrap();
    assert!(answer["log"].as_str().unwrap().contains("servidor listo"), "{answer}");

    let answer = fixture.call(json!({ "action": "stop" })).unwrap();
    assert_eq!(answer["was_running"], true);
    assert!(tree.exit().is_some() && !session.dir.exists());
    assert_eq!(fixture.call(json!({ "action": "log" })).unwrap_err().code, "not_found");
}

#[cfg(unix)]
#[test]
fn el_turno_de_compilar_dura_hasta_lanzar_run() {
    fn until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "no llegó: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _lock = locked(&LOCK);
    let fixture = Fixture::new(
        "turno",
        r#"{"kind": "terminal", "build": ["/bin/sh", "-c", "sleep 1"], "run": ["/bin/sh", "-c", "echo listo; sleep 60"], "ready": {"log": "listo"}}"#,
    );
    fixture.approve();
    let session = open(&fixture.asker, None, true).unwrap();
    until("compilando", || session.phase() == Phase::Building && session.log.contains_since(0, "$ "));
    // Con la salida tomada, la copia queda justo antes de lanzar `run`.
    let held = session.log.hold();
    until("por lanzar", || session.phase() == Phase::Starting);
    std::thread::sleep(Duration::from_millis(200));
    assert!(BUILDING.try_lock().is_err(), "el turno se soltó antes de lanzar `run`");
    drop(held);
    assert_eq!(session.wait(WAIT), Phase::Ready);
    until("turno libre", || BUILDING.try_lock().is_ok());
}

#[cfg(unix)]
#[test]
fn un_puerto_ya_atendido_no_se_toca() {
    let _lock = locked(&LOCK);
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let fixture = Fixture::new("puerto", &shell_app("web", "echo x > corrio; sleep 60", &format!(r#", "ready": {{"port": {port}}}"#)));
    fixture.approve();
    let fault = fixture.call(json!({ "action": "start" })).unwrap_err();
    assert!(fault.message.contains(&port.to_string()), "{}", fault.message);
    assert!(!fixture.asker.cwd.join("corrio").exists());
}

#[test]
fn el_pedido_no_admite_campos_de_mas() {
    for body in [json!({ "action": "click" }), json!({ "action": "start", "approve": true }), json!({})] {
        let asker = Asker { key: "test-forma".into(), parent: None, title: String::new(), cwd: std::env::temp_dir(), worktree: None };
        assert_eq!(serve(&asker, body).unwrap_err().code, "bad_request");
    }
}

/// Necesita `python3` y un Chromium (o `ATIC_BROWSER`).
#[test]
#[ignore = "abre un navegador sin ventana"]
fn una_web_se_fotografia_en_claro_y_oscuro() {
    let _lock = locked(&LOCK);
    let fixture = Fixture::new(
        "web",
        r#"{"kind": "web", "run": "python3 -I -m http.server ${PORT} --bind 127.0.0.1",
            "variants": [{"name": "claro", "colorScheme": "light"}, {"name": "oscuro", "colorScheme": "dark"}]}"#,
    );
    let page = "<meta name=color-scheme content='light dark'><style>body{background:#fff}@media(prefers-color-scheme:dark){body{background:#000}}</style>";
    std::fs::write(fixture.asker.cwd.join("index.html"), page).unwrap();
    fixture.approve();
    assert_eq!(fixture.call(json!({ "action": "start" })).unwrap()["status"], "ready");
    for (variant, light) in [("claro", true), ("oscuro", false)] {
        let answer = fixture.call(json!({ "action": "screenshot", "variant": variant, "width": 400, "height": 300 })).unwrap();
        let path = PathBuf::from(answer["capture"].as_str().unwrap());
        let image = image::open(&path).unwrap().to_rgb8();
        assert_eq!(image.get_pixel(5, 5)[0] > 128, light, "{variant}: {}", path.display());
        assert_eq!(answer["images"][0]["mime"], "image/png");
        assert!(captures(&fixture.asker.key).contains(&path));
    }
}

/// Lista la ventana de un proceso propio y la intenta fotografiar. Compila una app mínima con
/// `swiftc`, que aparece sin activarse (no roba el foco).
#[cfg(target_os = "macos")]
#[test]
#[ignore = "abre una ventana de prueba"]
fn la_ventana_de_la_copia_se_encuentra() {
    let _lock = locked(&LOCK);
    let source = r#"import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSWindow(contentRect: NSRect(x: 40, y: 40, width: 320, height: 200), styleMask: [.titled], backing: .buffered, defer: false)
window.backgroundColor = .systemTeal
window.orderFrontRegardless()
app.run()
"#;
    let fixture = Fixture::new(
        "ventana",
        r#"{"kind": "desktop", "build": "swiftc -o ${TMP}/ventana main.swift", "run": "${TMP}/ventana", "ready": {"window": true}}"#,
    );
    std::fs::write(fixture.asker.cwd.join("main.swift"), source).unwrap();
    fixture.approve();
    let mut answer = fixture.call(json!({ "action": "start" })).unwrap();
    let session = session_of(&fixture.asker.key).unwrap();
    for _ in 0..4 {
        if !session.phase().pending() {
            break;
        }
        session.wait(WAIT);
        answer = status_of(&session, &session.phase());
    }
    assert_eq!(session.phase(), Phase::Ready, "{answer}");
    let tree = locked(&session.state).tree.clone().unwrap();
    let windows = atic_capture::windows::windows_of(&tree.pids());
    assert_eq!(windows.len(), 1, "{windows:?}");
    match fixture.call(json!({ "action": "screenshot" })) {
        Ok(answer) => println!("captura: {}", answer["capture"]),
        // Sin el permiso de Grabación de pantalla, el error tiene que decirlo.
        Err(fault) => assert!(fault.message.contains("Grabación de pantalla"), "{}", fault.message),
    }
}
