//! Con un shell de verdad (`/bin/sh`), sin nada del perfil de quien corre las pruebas.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::input::{Input, Key};
use super::registry::{Open, Registry, MAX_PER_DEVICE};
use crate::kit::console::{GridSize, Launch};

const PHONE: &str = "celular-a";
const OTHER: &str = "celular-b";

struct Bench {
    registry: Arc<Registry>,
    /// Los avisos que salieron, en orden y por celular.
    pushed: Arc<Mutex<Vec<(String, Value)>>>,
    dir: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.registry.close_all().join();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn bench() -> Bench {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("atic-terminal-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let pushed: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let sink = pushed.clone();
    let registry = Registry::timed(
        Arc::new(move |device: &str, body: &str| {
            sink.lock().unwrap().push((device.to_string(), serde_json::from_str(body).unwrap()));
            true
        }),
        Duration::from_millis(5),
        Duration::from_millis(300),
    );
    Bench { registry: Arc::new(registry), pushed, dir }
}

impl Bench {
    fn asked(&self, device: &str, client_id: &str) -> Open {
        let env = [("ENV", ""), ("PS1", "$ "), ("BASH_SILENCE_DEPRECATION_WARNING", "1")];
        let mut env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        env.push(("HOME".into(), self.dir.display().to_string()));
        Open {
            device: device.into(),
            client_id: client_id.into(),
            folder: self.dir.clone(),
            agent_id: None,
            project_id: Some("1".into()),
            launch: Launch { program: "/bin/sh".into(), args: Vec::new(), cwd: Some(self.dir.clone()), env },
            size: GridSize { cols: 80, rows: 24 },
            generation: self.registry.generation(),
        }
    }

    async fn open(&self, client_id: &str) -> String {
        self.registry.open(self.asked(PHONE, client_id)).await.unwrap().0
    }

    /// Mira la consola como `terminal.watch` y suelta los avisos.
    fn watch(&self, id: &str) -> Value {
        let screen = self.registry.watch(PHONE, Some(id), None).unwrap();
        self.registry.arm(PHONE);
        screen
    }

    fn send(&self, id: &str, seq: u64, input: Input) {
        self.registry.input(PHONE, id, seq, input).unwrap();
    }

    /// Una línea de comando: el texto y Enter.
    fn run(&self, id: &str, seq: &mut u64, line: &str) {
        for input in [Input::Text(line.into()), enter()] {
            *seq += 1;
            self.send(id, *seq, input);
        }
    }

    fn pushes(&self) -> Vec<Value> {
        self.pushed.lock().unwrap().iter().map(|(_, value)| value.clone()).collect()
    }

    /// La pantalla como la armaría el celular: la respuesta de `watch` y los avisos encima.
    fn view(&self, first: &Value) -> Vec<String> {
        let mut rows: Vec<String> = Vec::new();
        for patch in std::iter::once(first.clone()).chain(self.pushes()).filter(|p| p["id"] == first["id"]) {
            if patch["reset"] == true {
                rows = vec![String::new(); patch["rows"].as_u64().unwrap() as usize];
            }
            for line in patch["lines"].as_array().unwrap() {
                rows[line["row"].as_u64().unwrap() as usize] = text_of(&line["runs"]);
            }
        }
        rows
    }

    async fn until_line(&self, first: &Value, wanted: &str) {
        until(|| self.view(first).iter().any(|row| row == wanted), || format!("no salió {wanted:?}: {:#?}", self.view(first))).await;
    }
}

fn text_of(runs: &Value) -> String {
    let mut text = String::new();
    for run in runs.as_array().unwrap() {
        let column = run["c"].as_u64().unwrap() as usize;
        while text.chars().count() < column {
            text.push(' ');
        }
        text.push_str(run["t"].as_str().unwrap());
    }
    text
}

fn enter() -> Input {
    Input::Key(Key { name: "enter".into(), ctrl: false, alt: false, shift: false })
}

async fn until(done: impl Fn() -> bool, why: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "{}", why());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: con señal 0 solo se consulta.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn se_abre_se_teclea_y_se_lee_la_pantalla() {
    let bench = bench();
    let id = bench.open("c1").await;
    let first = bench.watch(&id);
    assert_eq!((first["reset"].as_bool(), first["cols"].as_u64(), first["rows"].as_u64()), (Some(true), Some(80), Some(24)));
    assert_eq!(first["lines"].as_array().unwrap().len(), 24);
    bench.run(&id, &mut 0, "echo $((40+2))xyz");
    bench.until_line(&first, "42xyz").await;
    // Los avisos van con `rev` de a uno y solo traen las filas que cambiaron.
    let revs: Vec<u64> = bench.pushes().iter().map(|p| p["rev"].as_u64().unwrap()).collect();
    let from = first["rev"].as_u64().unwrap() + 1;
    assert_eq!(revs, (from..from + revs.len() as u64).collect::<Vec<_>>());
    assert!(bench.pushes().iter().all(|p| p["reset"] == false && p["lines"].as_array().unwrap().len() < 24));
    let list = bench.registry.list(PHONE);
    let terminal = &list["terminals"][0];
    assert_eq!((terminal["id"].as_str(), terminal["running"].as_bool(), terminal["projectId"].as_str()), (Some(id.as_str()), Some(true), Some("1")));
    assert!(terminal["nextSeq"].as_u64() > Some(1), "{terminal}");
    assert!(terminal.get("exitCode").is_none() && terminal.get("agentId").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn al_cambiar_el_tamano_llega_otra_pantalla_entera() {
    let bench = bench();
    let id = bench.open("c1").await;
    let first = bench.watch(&id);
    bench.registry.resize(PHONE, &id, GridSize { cols: 100, rows: 30 }).unwrap();
    until(|| bench.pushes().iter().any(|p| p["reset"] == true), || "sin pantalla nueva".into()).await;
    let fresh = bench.pushes().into_iter().find(|p| p["reset"] == true).unwrap();
    assert_eq!((fresh["cols"].as_u64(), fresh["rows"].as_u64(), fresh["lines"].as_array().unwrap().len()), (Some(100), Some(30), 30));
    assert!(fresh["epoch"].as_u64() > first["epoch"].as_u64());
    bench.run(&id, &mut 0, "stty size");
    bench.until_line(&first, "30 100").await;
    // Sin nada que cambiar, volver a mirar no cambia el `epoch`.
    let again = bench.watch(&id);
    assert_eq!(again["epoch"], fresh["epoch"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn al_salir_avisa_con_su_codigo() {
    let bench = bench();
    let id = bench.open("c1").await;
    let _first = bench.watch(&id);
    bench.run(&id, &mut 0, "exit 7");
    until(|| bench.pushes().iter().any(|p| p["exitCode"] == 7), || format!("{:#?}", bench.pushes())).await;
    assert_eq!(bench.pushes().last().unwrap()["running"], false);
    let list = bench.registry.list(PHONE);
    assert_eq!((list["terminals"][0]["running"].as_bool(), list["terminals"][0]["exitCode"].as_i64()), (Some(false), Some(7)));
    // Teclear en una que terminó no hace nada, y se puede cerrar.
    bench.send(&id, 3, Input::Text("x".into()));
    bench.registry.close(PHONE, &id).unwrap().join().unwrap();
    assert_eq!(bench.registry.count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn otro_celular_no_entra() {
    let bench = bench();
    let id = bench.open("c1").await;
    let registry = &bench.registry;
    let size = GridSize { cols: 80, rows: 24 };
    let codes = [
        registry.watch(OTHER, Some(&id), None).unwrap_err().code,
        registry.input(OTHER, &id, 1, Input::Text("x".into())).unwrap_err().code,
        registry.ack(OTHER, &id, 1).unwrap_err().code,
        registry.resize(OTHER, &id, size).unwrap_err().code,
        registry.scroll(OTHER, &id, 1, 0, 10).unwrap_err().code,
        registry.close(OTHER, &id).map(|_| ()).unwrap_err().code,
    ];
    assert!(codes.iter().all(|code| code == "not_found"), "{codes:?}");
    assert_eq!(registry.list(OTHER)["terminals"], serde_json::json!([]));
    assert_eq!(registry.count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lo_cruzado_y_repetido_se_escribe_una_vez_y_en_orden() {
    let bench = bench();
    let id = bench.open("c1").await;
    let first = bench.watch(&id);
    bench.send(&id, 2, Input::Text("bc".into()));
    bench.send(&id, 1, Input::Text("echo a".into()));
    bench.send(&id, 1, Input::Text("zz".into()));
    bench.send(&id, 2, Input::Text("zz".into()));
    bench.send(&id, 3, enter());
    bench.until_line(&first, "abc").await;
    // El 4 no llega nunca: pasado el plazo, sigue con lo que hay.
    bench.send(&id, 5, Input::Paste("echo salto$((1+1))".into()));
    bench.send(&id, 6, enter());
    bench.until_line(&first, "salto2").await;
    assert!(!bench.view(&first).iter().any(|row| row.contains("zz")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sin_ack_se_espera_y_despues_llega_como_quedo() {
    let bench = bench();
    let id = bench.open("c1").await;
    let _first = bench.watch(&id);
    // Anota también en un archivo hasta dónde va, para no depender de lo rápido que sea el equipo.
    bench.run(&id, &mut 0, "i=0; while :; do i=$((i+1)); echo tic$i; echo $i > va; sleep 0.02; done");
    let reached = || std::fs::read_to_string(bench.dir.join("va")).ok().and_then(|n| n.trim().parse::<u32>().ok()).unwrap_or(0);
    until(|| bench.pushes().len() >= 31, || format!("{} avisos", bench.pushes().len())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let held = bench.pushes();
    assert_eq!(held.len(), 31);
    let newest = |patch: &Value| {
        let lines = patch["lines"].as_array().unwrap();
        lines.iter().filter_map(|l| text_of(&l["runs"]).strip_prefix("tic")?.parse::<u32>().ok()).max().unwrap_or(0)
    };
    let before = held.iter().map(newest).max().unwrap();
    until(|| reached() > before + 30, || format!("va en {}", reached())).await;
    bench.registry.ack(PHONE, &id, held.last().unwrap()["rev"].as_u64().unwrap()).unwrap();
    until(|| bench.pushes().len() > 31, || "tras el ack no llegó nada".into()).await;
    // Lo intermedio no se manda: lo primero que llega ya va mucho más adelante.
    let after = newest(&bench.pushes()[31]);
    assert!(after > before + 10, "{before} → {after}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn un_reintento_no_abre_dos_y_hay_un_tope_por_celular() {
    let bench = bench();
    let (first, second) = tokio::join!(bench.registry.open(bench.asked(PHONE, "c1")), bench.registry.open(bench.asked(PHONE, "c1")));
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.0, second.0);
    assert!(first.1 != second.1, "una es la nueva y la otra el reintento");
    assert_eq!(bench.registry.count(), 1);
    for n in 2..=MAX_PER_DEVICE {
        bench.open(&format!("c{n}")).await;
    }
    let full = bench.registry.open(bench.asked(PHONE, "otra")).await.unwrap_err();
    assert_eq!(full.code, "not_allowed");
    // El tope es de cada celular.
    bench.registry.open(bench.asked(OTHER, "c1")).await.unwrap();
    assert_eq!(bench.registry.count(), MAX_PER_DEVICE + 1);
    bench.registry.close_device(PHONE).join().unwrap();
    assert_eq!(bench.registry.count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn al_apagar_el_permiso_no_queda_ningun_proceso() {
    let bench = bench();
    let id = bench.open("c1").await;
    let first = bench.watch(&id);
    let mut seq = 0;
    // El shell ignora el SIGHUP, un hijo también y otro queda en segundo plano.
    bench.run(&id, &mut seq, "trap '' HUP");
    // Con `=` al final: un `sh` interactivo toma `!:` como un pedido al historial.
    bench.run(&id, &mut seq, "echo S$$=");
    bench.run(&id, &mut seq, "/bin/sh -c 'trap \"\" HUP; exec sleep 300' & echo A$!=");
    bench.run(&id, &mut seq, "sleep 301 & echo B$!=");
    let pid = |letter: char| {
        bench.view(&first).iter().find_map(|row| row.strip_prefix(letter)?.strip_suffix('=')?.parse::<i32>().ok())
    };
    until(|| "SAB".chars().all(|c| pid(c).is_some()), || format!("{:#?}", bench.view(&first))).await;
    let pids: Vec<i32> = "SAB".chars().filter_map(pid).collect();
    assert!(pids.iter().all(|&pid| alive(pid)));
    // Una apertura que venía en camino desde antes de apagar no queda viva.
    let late = bench.asked(PHONE, "tarde");
    bench.registry.close_all().join().unwrap();
    assert_eq!(bench.registry.count(), 0);
    until(|| !pids.iter().any(|&pid| alive(pid)), || format!("siguen vivos: {:?}", pids.iter().filter(|&&p| alive(p)).collect::<Vec<_>>())).await;
    // Y quien la miraba se entera.
    assert_eq!(bench.pushes().last().unwrap()["running"], false);
    assert_eq!(bench.registry.open(late).await.unwrap_err().code, "not_allowed");
    assert_eq!(bench.registry.count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn la_historia_va_por_paginas_sin_mover_la_vista() {
    let bench = bench();
    let id = bench.open("c1").await;
    let first = bench.watch(&id);
    let mut seq = 0;
    bench.run(&id, &mut seq, "i=0; while [ $i -lt 100 ]; do i=$((i+1)); echo n$i; done; echo fin");
    bench.until_line(&first, "fin").await;
    let epoch = first["epoch"].as_u64().unwrap();
    let number = |line: &Value| text_of(&line["runs"]).strip_prefix('n').and_then(|n| n.parse::<u64>().ok()).unwrap();
    let page = bench.registry.scroll(PHONE, &id, epoch, 0, 10).unwrap();
    let lines = page["lines"].as_array().unwrap();
    assert_eq!(lines.iter().map(|l| l["row"].as_u64().unwrap()).collect::<Vec<_>>(), (1..=10).collect::<Vec<_>>());
    // La 1 es la que está justo sobre la pantalla: hacia arriba los números bajan.
    let top = number(&lines[0]);
    assert!(lines.iter().enumerate().all(|(i, line)| number(line) == top - i as u64));
    assert_eq!(page["next"], 10);
    let older = bench.registry.scroll(PHONE, &id, epoch, 10, 10).unwrap();
    assert_eq!((older["lines"][0]["row"].as_u64(), number(&older["lines"][0])), (Some(11), top - 10));
    let everything = bench.registry.scroll(PHONE, &id, epoch, 0, 100_000).unwrap();
    assert!(everything["next"].is_null());
    assert_eq!(bench.registry.scroll(PHONE, &id, epoch + 1, 0, 10).unwrap_err().code, "conflict");
    // Borrar la historia cambia el `epoch` y llega la pantalla entera.
    bench.run(&id, &mut seq, "printf '\\033[3J'");
    until(|| bench.pushes().iter().any(|p| p["reset"] == true && p["epoch"].as_u64() > Some(epoch)), || format!("{:#?}", bench.pushes())).await;
    assert_eq!(bench.registry.scroll(PHONE, &id, epoch, 0, 10).unwrap_err().code, "conflict");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn las_que_nadie_mira_se_cierran_solas() {
    let bench = bench();
    let watched = bench.open("c1").await;
    bench.open("c2").await;
    let _first = bench.watch(&watched);
    let now = chrono::Utc::now().timestamp_millis();
    let hour = 60 * 60 * 1000;
    assert!(bench.registry.sweep(now + 11 * hour));
    assert_eq!(bench.registry.count(), 2);
    assert!(bench.registry.sweep(now + 13 * hour));
    assert_eq!(bench.registry.count(), 1);
    // Cortada la red deja de mirarse, y desde ahí corre el plazo.
    bench.registry.disconnected(PHONE);
    assert!(!bench.registry.sweep(chrono::Utc::now().timestamp_millis() + 13 * hour));
    assert_eq!(bench.registry.count(), 0);
}
