//! El equipo simulado: un segundo computador de mentira, en este mismo Mac,
//! frente a la pill de verdad. Solo se compila con la feature `simulado`
//! (y solo en debug: ver el `compile_error!` en `lib.rs`).
//!
//! Este proceso nunca instala ganchos de mouse ni teclado, nunca inyecta
//! entrada real, nunca captura la pantalla real ni toca el portapapeles
//! real: con la feature, el backend del sistema es [`crate::sys::sim`] y el
//! portapapeles es en memoria, por construcción. Tampoco comparte su
//! «mouse» con nadie (no llama a `share`/`set_share`/`screen_input`):
//! podría mover el mouse real del usuario a través de la pill. Comparte
//! sí su pantalla sintética, si la pill se la pide y se acepta.
//!
//! Cómo se compila y qué comandos hay: `docs/EQUIPO_SIMULADO.md`.

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use atic_capture::h264::ScreenEncoder;
use atic_sync::video::{ScreenInfo, ScreenRequest, ScreenSource, VideoControl, VideoFrame};
use tokio::sync::mpsc as tmpsc;

use crate::board::Content;
use crate::layout::Rect;
use crate::sys;
use crate::Event;
use crate::{EndpointId, Service};

/// Cuántos hilos trabajadores tiene el runtime del servicio. Se conoce a
/// propósito: `red cortar` bloquea exactamente estos N hilos.
const WORKERS: usize = 4;
/// El bitrate con que parte la pantalla sintética.
const BITRATE: u32 = 4_000_000;

// ---------------------------------------------------------------------------
// Argumentos
// ---------------------------------------------------------------------------

/// Qué hacer cuando otro equipo pide ver esta pantalla.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aceptar {
    Preguntar,
    Siempre,
    Nunca,
}

/// Los argumentos de `atic-kvm simular`.
#[derive(Clone, Debug)]
pub struct Args {
    pub nombre: String,
    pub pantalla: (u32, u32),
    pub aceptar: Aceptar,
    pub fps: u32,
}

impl Default for Args {
    fn default() -> Self {
        Self { nombre: "Equipo simulado".into(), pantalla: (1920, 1080), aceptar: Aceptar::Preguntar, fps: 30 }
    }
}

/// Parsea los argumentos que siguen a `simular`; `None` si pidieron ayuda.
pub fn parse_args(args: &[String]) -> Result<Option<Args>> {
    let mut out = Args::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (clave, valor) = match arg.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let siguiente = |i: &mut usize| -> Result<String> {
            if let Some(v) = valor.clone() {
                return Ok(v);
            }
            *i += 1;
            args.get(*i).cloned().with_context(|| format!("falta el valor de {clave}"))
        };
        match clave.as_str() {
            "-h" | "--help" | "ayuda" => return Ok(None),
            "--nombre" => out.nombre = siguiente(&mut i)?,
            "--pantalla" => {
                let v = siguiente(&mut i)?;
                out.pantalla = parse_pantalla(&v).with_context(|| format!("la pantalla «{v}» no se lee (es ANCHOxALTO, como 1920x1080)"))?;
            }
            "--aceptar" => {
                let v = siguiente(&mut i)?;
                out.aceptar = match v.as_str() {
                    "preguntar" => Aceptar::Preguntar,
                    "siempre" => Aceptar::Siempre,
                    "nunca" => Aceptar::Nunca,
                    _ => bail!("--aceptar es preguntar, siempre o nunca (no «{v}»)"),
                };
            }
            "--fps" => {
                let v = siguiente(&mut i)?;
                let fps: u32 = v.parse().with_context(|| format!("los fps «{v}» no son un número"))?;
                out.fps = fps.clamp(1, 60);
            }
            otro => bail!("no conozco esa opción: {otro}\n{USO}"),
        }
        i += 1;
    }
    if out.nombre.trim().is_empty() {
        out.nombre = "Equipo simulado".into();
    }
    Ok(Some(out))
}

/// `1920x1080` → `(1920, 1080)`.
pub fn parse_pantalla(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once(['x', 'X'])?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    (w >= 2 && h >= 2).then_some((w, h))
}

const USO: &str = "Uso: atic-kvm simular [--nombre NOMBRE] [--pantalla 1920x1080] [--aceptar preguntar|siempre|nunca] [--fps 30]";

// ---------------------------------------------------------------------------
// Carpetas propias (nunca las de la pill)
// ---------------------------------------------------------------------------

/// La carpeta del simulado: `ATIC_KVM_DIR`, o `atic-kvm-simulado` dentro de
/// la carpeta de cachés del usuario. Si apunta a la carpeta `kvm` de la
/// pill, es un error: ahí no se mete.
pub fn carpeta_datos() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("ATIC_KVM_DIR") {
        let dir = PathBuf::from(dir);
        if let Some(app) = carpeta_kvm_de_la_pill() {
            if rutas_iguales(&dir, &app) {
                bail!(
                    "ATIC_KVM_DIR apunta a la carpeta de la pill ({}): el simulado no usa los datos de la app. \
                     Borra esa variable o dale otra carpeta.",
                    dir.display()
                );
            }
        }
        std::fs::create_dir_all(&dir)?;
        return Ok(dir);
    }
    let dir = carpeta_cache().join("atic-kvm-simulado");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn carpeta_cache() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
            return PathBuf::from(local);
        }
        home.join("AppData").join("Local")
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Caches")
    } else {
        home.join(".cache")
    }
}

/// La carpeta `kvm` de la pill, calculada sin crear nada (para comparar).
fn carpeta_kvm_de_la_pill() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)?;
    if cfg!(windows) {
        let root = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming"));
        Some(root.join("ciat").join("atic").join("data").join("kvm"))
    } else if cfg!(target_os = "macos") {
        Some(home.join("Library").join("Application Support").join("com.ciat.atic").join("kvm"))
    } else {
        let xdg = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
        let base = xdg.unwrap_or_else(|| home.join(".local").join("share"));
        Some(base.join("atic").join("kvm"))
    }
}

fn rutas_iguales(a: &Path, b: &Path) -> bool {
    normalizar(a) == normalizar(b)
}

fn normalizar(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        use std::path::Component::*;
        match comp {
            CurDir => {}
            ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    // Si existe, el camino canónico manda (enlaces simbólicos de por medio).
    if let Ok(canon) = abs.canonicalize() {
        return canon;
    }
    out
}

// ---------------------------------------------------------------------------
// Estado compartido entre la tarea de eventos y el intérprete
// ---------------------------------------------------------------------------

struct Estado {
    aceptar: Aceptar,
    /// Permiso para que quien mira controle la pantalla sintética.
    control: bool,
    /// El pedido de pantalla que espera «aceptar»/«rechazar» (modo preguntar).
    pendiente: Option<u64>,
    /// Quiénes están mirando esta pantalla ahora.
    mirando: HashSet<EndpointId>,
    /// La vista abierta con `ver` (soltarla la detiene).
    vista: Option<atic_sync::video::ScreenView>,
    vista_peer: Option<EndpointId>,
    /// El último envío que empezó, en cualquier sentido (para `cancelar`).
    ultimo_envio: Option<u64>,
}

struct Contadores {
    frames: AtomicU64,
    bytes: AtomicU64,
    pts: Mutex<u64>,
    formato: Mutex<Option<(u32, u32)>>,
    ventana: Mutex<(Instant, u64, u64)>,
}

impl Contadores {
    fn new() -> Self {
        Self {
            frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            pts: Mutex::new(0),
            formato: Mutex::new(None),
            ventana: Mutex::new((Instant::now(), 0, 0)),
        }
    }
}

fn aplicar_control(service: &Service, estado: &Arc<Mutex<Estado>>, peer: EndpointId) {
    let on = estado.lock().unwrap_or_else(|e| e.into_inner()).control;
    if on {
        service.set_screen_control(peer, true);
    }
}

fn nombre_de(service: &Service, id: &EndpointId) -> String {
    service.peers().into_iter().find(|(p, _)| p == id).map(|(_, p)| p.name).unwrap_or_else(|| id.fmt_short().to_string())
}

// ---------------------------------------------------------------------------
// Punto de entrada
// ---------------------------------------------------------------------------

/// Corre el equipo simulado. Los argumentos son los que siguen a `simular`
/// (`--nombre`, `--pantalla`, `--aceptar`, `--fps`).
pub async fn run(args: Vec<String>) -> Result<()> {
    let args = args.clone();
    // El servicio vive en su propio runtime multihilo (ver `correr`): este
    // `spawn_blocking` lo saca del runtime que llamó, para que no se aniden.
    tokio::task::spawn_blocking(move || correr(&args)).await?
}

fn correr(args: &[String]) -> Result<()> {
    let Some(args) = parse_args(args)? else {
        println!("{USO}");
        println!("Sin opciones: nombre «Equipo simulado», pantalla 1920x1080, aceptar preguntando, 30 fps.");
        println!("Escribe «ayuda» una vez adentro para ver los comandos.");
        return Ok(());
    };

    let dir = carpeta_datos()?;
    // Los archivos que lleguen van a una carpeta propia, no a Descargas.
    if std::env::var_os("ATIC_KVM_DOWNLOADS").is_none() {
        let descargas = dir.join("descargas");
        std::fs::create_dir_all(&descargas)?;
        std::env::set_var("ATIC_KVM_DOWNLOADS", &descargas);
    }
    sys::sim::set_virtual_screen(args.pantalla.0, args.pantalla.1);

    let config = Arc::new(PantallaConfig { ancho: args.pantalla.0, alto: args.pantalla.1, fps: args.fps, nombre: args.nombre.clone() });
    let estado = Arc::new(Mutex::new(Estado {
        aceptar: args.aceptar,
        control: false,
        pendiente: None,
        mirando: HashSet::new(),
        vista: None,
        vista_peer: None,
        ultimo_envio: None,
    }));

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(WORKERS).enable_all().build().context("no se pudo armar el runtime")?;
    let handle = runtime.handle().clone();

    let (events_tx, events_rx) = tmpsc::unbounded_channel();
    let service = Arc::new(runtime.block_on(Service::start(&dir, args.nombre.clone(), events_tx))?);

    instalar_pantalla(&service, config.clone());

    // Lo que pasa se muestra en frases cortas, desde el runtime del servicio.
    {
        let service = service.clone();
        let estado = estado.clone();
        runtime.spawn(tarea_eventos(service, events_rx, estado));
    }
    // Resumen del cursor virtual (como mucho cada 500 ms) y de teclas y clics.
    {
        let service = service.clone();
        runtime.spawn(tarea_resumen(service));
    }
    // Reconectar solo: cada pocos segundos, mientras no haya sesión.
    {
        let service = service.clone();
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if service.connected().is_empty() {
                    for (peer, _) in service.peers() {
                        if service.connect(peer).await.is_ok() {
                            break;
                        }
                    }
                }
            }
        });
    }
    // Ctrl+C: el cursor vuelve y se sale con código 0.
    {
        let service = service.clone();
        runtime.spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            service.stop();
            tokio::time::sleep(Duration::from_millis(250)).await;
            std::process::exit(0);
        });
    }

    println!("Soy «{}» ({}).", service.name(), service.id());
    println!("Carpeta propia: {} · pantalla virtual {}×{} a {} fps · pedidos de pantalla: {}.", dir.display(), args.pantalla.0, args.pantalla.1, args.fps, aceptar_nombre(args.aceptar));
    println!("Este proceso no toca tu mouse, tu pantalla ni tu portapapeles de verdad: todo es simulado.");
    let vinculados = service.peers();
    if !vinculados.is_empty() {
        println!("Ya estás vinculado con: {}. Me conecto solo si hay sesión.", vinculados.iter().map(|(_, p)| p.name.clone()).collect::<Vec<_>>().join(", "));
    }
    println!("Escribe «ayuda» para ver los comandos, o «salir» para terminar.");

    let lineas = Lineas::spawn();
    let mut interprete = Interprete { service: service.clone(), estado: estado.clone(), lineas, handle };
    interprete.bucle();

    service.set_screen_handler(None);
    {
        let mut estado = estado.lock().unwrap_or_else(|e| e.into_inner());
        estado.vista = None;
        estado.vista_peer = None;
        estado.pendiente = None;
    }
    service.stop();
    std::thread::sleep(Duration::from_millis(300));
    drop(service);
    runtime.shutdown_background();
    Ok(())
}

fn aceptar_nombre(a: Aceptar) -> &'static str {
    match a {
        Aceptar::Preguntar => "preguntar",
        Aceptar::Siempre => "siempre",
        Aceptar::Nunca => "nunca",
    }
}

// ---------------------------------------------------------------------------
// La entrada estándar: un hilo lee líneas, el intérprete las atiende
// ---------------------------------------------------------------------------

struct Lineas {
    rx: Arc<Mutex<mpsc::Receiver<String>>>,
}

impl Lineas {
    fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("sim-leer".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lock = stdin.lock();
                let mut line = String::new();
                loop {
                    line.clear();
                    match lock.read_line(&mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            let line = line.trim_end_matches(['\n', '\r']).to_string();
                            if tx.send(line).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .ok();
        Self { rx: Arc::new(Mutex::new(rx)) }
    }

    fn siguiente(&self) -> Option<String> {
        self.rx.lock().unwrap_or_else(|e| e.into_inner()).recv().ok()
    }
}

struct Interprete {
    service: Arc<Service>,
    estado: Arc<Mutex<Estado>>,
    lineas: Lineas,
    handle: tokio::runtime::Handle,
}

impl Interprete {
    fn bucle(&mut self) {
        loop {
            let Some(linea) = self.lineas.siguiente() else {
                println!("Se acabó la entrada: salgo.");
                return;
            };
            let linea = linea.trim().to_string();
            if linea.is_empty() {
                continue;
            }
            match self.comando(&linea) {
                Ok(true) => return,
                Ok(false) => {}
                Err(e) => println!("No pude: {e:#}"),
            }
        }
    }

    /// Atiende una línea; `Ok(true)` es salir.
    fn comando(&mut self, linea: &str) -> Result<bool> {
        let (cmd, resto) = match linea.split_once(' ') {
            Some((c, r)) => (c, r.trim()),
            None => (linea, ""),
        };
        match cmd {
            "salir" | "exit" | "quit" => {
                println!("Chao: el cursor vuelve y cierro las sesiones.");
                Ok(true)
            }
            "ayuda" | "help" | "?" => {
                println!("{AYUDA}");
                Ok(false)
            }
            "vincular" => {
                self.vincular(resto)?;
                Ok(false)
            }
            "esperar" => {
                self.service.open_pairing(Duration::from_secs(10 * 60));
                println!("Esperando que la pill se vincule conmigo: en cuanto lo haga te muestro el código que tienes que escribir allá.");
                Ok(false)
            }
            "estado" => {
                self.mostrar_estado();
                Ok(false)
            }
            "control" => {
                let on = match resto.to_ascii_lowercase().as_str() {
                    "si" | "sí" | "on" | "prender" | "true" => true,
                    "no" | "off" | "apagar" | "false" => false,
                    _ => bail!("di «control si» o «control no»"),
                };
                self.estado.lock().unwrap_or_else(|e| e.into_inner()).control = on;
                for (peer, _) in self.service.peers() {
                    self.service.set_screen_control(peer, on);
                }
                println!(
                    "{}",
                    if on {
                        "La pill puede controlar mi pantalla sintética cuando la esté mirando."
                    } else {
                        "La pill ya no puede controlar mi pantalla sintética."
                    }
                );
                Ok(false)
            }
            "aceptar" => {
                self.contestar(true);
                Ok(false)
            }
            "rechazar" => {
                self.contestar(false);
                Ok(false)
            }
            "ver" => {
                self.ver()?;
                Ok(false)
            }
            "pedir" => {
                let what = match resto.to_ascii_lowercase().as_str() {
                    "control" => crate::Access::Control,
                    "portapapeles" => crate::Access::Clipboard,
                    _ => bail!("di «pedir control» o «pedir portapapeles»"),
                };
                let peer = self.service.connected().into_iter().next().context("no hay nadie conectado")?;
                if self.service.ask_access(&peer, what) {
                    println!("Se lo pedí a «{}».", nombre_de(&self.service, &peer));
                } else {
                    println!("Su versión no entiende el pedido.");
                }
                Ok(false)
            }
            "dejar" => {
                let mut estado = self.estado.lock().unwrap_or_else(|e| e.into_inner());
                if estado.vista.take().is_some() {
                    estado.vista_peer = None;
                    println!("Dejé de ver su pantalla.");
                } else {
                    println!("No estoy viendo ninguna pantalla.");
                }
                Ok(false)
            }
            "usar" => {
                let secs: f64 = if resto.is_empty() { 3.0 } else { resto.parse().context("los segundos no son un número")? };
                let dur = duracion(secs)?;
                self.handle.spawn_blocking(move || sys::sim::simular_uso_local(dur));
                println!("Simulo que estoy usando este equipo por {} segundo(s): si la pill me estaba controlando, el cursor vuelve a su equipo.", secs);
                Ok(false)
            }
            "red" => {
                self.red(resto)?;
                Ok(false)
            }
            "copiar" => {
                self.copiar(resto)?;
                Ok(false)
            }
            "pegar" => {
                match self.service.clip().contenido() {
                    Some(Content::Text(text)) => println!("En mi portapapeles virtual: «{}»", recortar(&text, 60)),
                    Some(Content::Image { width, height, .. }) => println!("En mi portapapeles virtual: una imagen de {width}×{height}."),
                    Some(Content::Files(files)) => {
                        println!("En mi portapapeles virtual:");
                        for f in &files {
                            println!("  {}", f.display());
                        }
                    }
                    None => println!("Mi portapapeles virtual está vacío."),
                }
                Ok(false)
            }
            "enviar" => {
                self.enviar(resto)?;
                Ok(false)
            }
            "cancelar" => {
                match self.estado.lock().unwrap_or_else(|e| e.into_inner()).ultimo_envio.take() {
                    Some(xfer) => self.service.cancel_files(xfer),
                    None => println!("No hay ningún envío que cancelar."),
                }
                Ok(false)
            }
            _ => {
                println!("No conozco «{cmd}». Escribe «ayuda».");
                Ok(false)
            }
        }
    }

    fn contestar(&self, accept: bool) {
        let pendiente = self.estado.lock().unwrap_or_else(|e| e.into_inner()).pendiente.take();
        match pendiente {
            Some(ask) => {
                self.service.answer_screen(ask, accept);
                println!("{}", if accept { "Acepté: ya pueden ver mi pantalla sintética." } else { "Rechacé el pedido de ver mi pantalla." });
            }
            None => println!("No hay ningún pedido de pantalla esperando."),
        }
    }

    fn vincular(&self, resto: &str) -> Result<()> {
        let (id, nombre) = if resto.is_empty() {
            println!("Buscando equipos con «atic-kvm» o la pill en la red…");
            let encontrados = self.handle.block_on(self.service.nearby(Duration::from_secs(4)));
            if encontrados.is_empty() {
                bail!("no encontré a nadie en la red. Si la pill no aparece, usa «vincular <id>» con el id que muestra su ventana de vínculos.");
            }
            for (i, (id, name)) in encontrados.iter().enumerate() {
                println!("  {}. {name}  ({})", i + 1, id.fmt_short());
            }
            let elegida = if encontrados.len() == 1 {
                0
            } else {
                print!("¿Con cuál te vinculas? (número): ");
                let _ = std::io::stdout().flush();
                let linea = self.lineas.siguiente().context("se acabó la entrada")?;
                linea.trim().parse::<usize>().ok().filter(|n| (1..=encontrados.len()).contains(n)).context("ese número no vale")? - 1
            };
            encontrados[elegida].clone()
        } else {
            let id: EndpointId = resto.trim().parse().context("ese id no es válido (¿copiaste el completo?)")?;
            (id, "ese equipo".to_string())
        };
        println!("Pidiendo el vínculo a «{nombre}»… Escribe el código que muestra allá (en la pill, en Equipos → vincular):");
        let lineas = self.lineas.rx.clone();
        let peer = self.handle.block_on(self.service.pair(id, async move {
            tokio::task::spawn_blocking(move || -> Result<String> {
                print!("Código: ");
                let _ = std::io::stdout().flush();
                let rx = lineas.lock().unwrap_or_else(|e| e.into_inner());
                let line = rx.recv().map_err(|_| anyhow::anyhow!("se acabó la entrada"))?;
                Ok(line)
            })
            .await?
        }))?;
        // Si hay control prendido, que valga desde ya para este equipo.
        aplicar_control(&self.service, &self.estado, id);
        println!("Vinculado con «{}». Si la pill comparte conmigo, el cursor cruza solo; si no, ábrelo desde Equipos en la pill.", peer.name);
        // Y conecto enseguida (portapapeles y pantalla ya funcionan con la sesión abierta).
        if self.service.connected().is_empty() {
            let _ = self.handle.block_on(self.service.connect(id));
        }
        Ok(())
    }

    fn mostrar_estado(&self) {
        let estado = self.estado.lock().unwrap_or_else(|e| e.into_inner());
        println!("— Estado de «{}» ({}) —", self.service.name(), self.service.id());
        let peers = self.service.peers();
        if peers.is_empty() {
            println!("  Vinculados: ninguno todavía («vincular» o «esperar»).");
        } else {
            println!("  Vinculados:");
            for (id, p) in &peers {
                println!("    · {} ({}, {})", p.name, id.fmt_short(), if self.service.connected().contains(id) { "conectado" } else { "sin sesión" });
                if let Some(q) = self.service.link_quality(id) {
                    let ruta = match q.route {
                        Some(crate::Route::Direct) => "directa",
                        Some(crate::Route::Relay) => "por relay",
                        None => "—",
                    };
                    let rtt = q.rtt_ms.map(|n| format!("{n} ms")).unwrap_or_else(|| "—".into());
                    println!("      ruta {ruta} · latencia {rtt}");
                }
            }
        }
        let ((x, y), aqui, buttons, keys) = sys::sim::estado_cursor();
        println!(
            "  Cursor virtual: ({x:.0}, {y:.0}){}",
            if aqui { ", está aquí" } else { ", está en el otro equipo" }
        );
        if !buttons.is_empty() || !keys.is_empty() {
            println!("  Botones apretados: {:?} · teclas apretadas: {:?}", buttons, keys);
        }
        if estado.mirando.is_empty() {
            println!("  Mirando mi pantalla: nadie.");
        } else {
            for id in &estado.mirando {
                println!("  Mirando mi pantalla: {}.", nombre_de(&self.service, id));
            }
        }
        println!(
            "  Ajustes: pedidos de pantalla «{}» · control de la pill sobre mi pantalla {} · compartiendo mi mouse: nunca (simulado).",
            aceptar_nombre(estado.aceptar),
            if estado.control { "prendido" } else { "apagado" }
        );
        if let Some(peer) = &estado.vista_peer {
            println!("  Viendo la pantalla de {}.", nombre_de(&self.service, peer));
        }
    }

    fn ver(&mut self) -> Result<()> {
        {
            let estado = self.estado.lock().unwrap_or_else(|e| e.into_inner());
            if estado.vista.is_some() {
                bail!("ya estoy viendo una pantalla: «dejar» primero");
            }
        }
        let peer = self
            .service
            .connected()
            .into_iter()
            .next()
            .or_else(|| self.service.peers().into_iter().map(|(id, _)| id).next())
            .context("no hay ningún equipo vinculado: «vincular» o «esperar» primero")?;
        if !self.service.connected().contains(&peer) {
            println!("Conectando con «{}»…", nombre_de(&self.service, &peer));
            self.handle.block_on(self.service.connect(peer))?;
        }
        let contadores = Arc::new(Contadores::new());
        let estado2 = self.estado.clone();
        let adonde = nombre_de(&self.service, &peer);
        let servicio = self.service.clone();
        let view = self.handle.block_on(async move {
            // `watch_screen` necesita el runtime del servicio alrededor.
            let c_ready = contadores.clone();
            let c_frame = contadores.clone();
            let estado_end = estado2.clone();
            let adonde_ready = adonde.clone();
            servicio.watch_screen(
                peer,
                1280,
                None,
                Box::new(move |monitors, current| {
                    let _ = c_ready;
                    println!("«{adonde_ready}» comparte {} pantalla(s); estoy viendo la {current}.", monitors.len());
                }),
                Box::new(move |frame| {
                    contadores_frame(&c_frame, &frame);
                }),
                Box::new(move |reason| {
                    match &reason {
                        Some(r) => println!("La vista terminó: {r}"),
                        None => println!("La vista terminó."),
                    }
                    let mut estado = estado_end.lock().unwrap_or_else(|e| e.into_inner());
                    estado.vista = None;
                    estado.vista_peer = None;
                }),
            )
        });
        match view {
            Some(view) => {
                let mut estado = self.estado.lock().unwrap_or_else(|e| e.into_inner());
                estado.vista = Some(view);
                estado.vista_peer = Some(peer);
                println!("Pedí ver la pantalla de «{}». Acá solo cuento los cuadros; cada 2 segundos te digo cómo va. «dejar» termina.", nombre_de(&self.service, &peer));
                Ok(())
            }
            None => bail!("ese equipo no está vinculado"),
        }
    }

    fn red(&self, resto: &str) -> Result<()> {
        let mut partes = resto.split_whitespace();
        match partes.next() {
            Some("cortar") => {
                let secs: f64 = partes.next().map(|s| s.parse()).transpose().context("los segundos no son un número")?.unwrap_or(10.0);
                let dur = duracion(secs)?;
                let barrera = Arc::new(Barrier::new(WORKERS));
                for _ in 0..WORKERS {
                    let barrera = barrera.clone();
                    // Tareas que bloquean cada trabajador del runtime del
                    // servicio: iroh no contesta nada, como en un corte de red de verdad.
                    self.handle.spawn(async move {
                        barrera.wait();
                        std::thread::sleep(dur);
                    });
                }
                println!("Red cortada en silencio por {} segundo(s): el otro lado vive una caída de verdad.", secs);
                Ok(())
            }
            Some("cerrar") => {
                self.service.stop();
                println!("Sesiones cerradas limpio. Vuelvo a conectar solo en unos segundos si hay equipos vinculados.");
                Ok(())
            }
            _ => bail!("di «red cortar [segundos]» o «red cerrar»"),
        }
    }

    fn copiar(&self, resto: &str) -> Result<()> {
        let (que, detalle) = match resto.split_once(' ') {
            Some((a, b)) => (a, b.trim()),
            None => (resto, ""),
        };
        match que {
            "texto" => {
                if detalle.is_empty() {
                    bail!("di qué texto: copiar texto <texto>");
                }
                self.service.clip().escribir_texto(detalle.to_string())?;
                println!("Puse este texto en mi portapapeles virtual: «{}»", recortar(detalle, 60));
            }
            "imagen" => {
                let (w, h, rgba) = imagen_sintetica();
                self.service.clip().escribir_imagen(w, h, rgba)?;
                println!("Puse una imagen sintética de {w}×{h} en mi portapapeles virtual.");
            }
            "archivo" => {
                if detalle.is_empty() {
                    bail!("di qué archivo: copiar archivo <ruta>");
                }
                let ruta = desquotar(detalle);
                if !ruta.exists() {
                    bail!("esa ruta no existe: {}", ruta.display());
                }
                self.service.clip().escribir_archivos(&[ruta.clone()])?;
                println!("Puse «{}» en mi portapapeles virtual, como si lo hubieras copiado en el Finder.", ruta.display());
            }
            _ => bail!("di «copiar texto <…>», «copiar imagen» o «copiar archivo <ruta>»"),
        }
        Ok(())
    }

    fn enviar(&self, resto: &str) -> Result<()> {
        let paths = parsear_rutas(resto);
        if paths.is_empty() {
            bail!("di qué archivos: enviar <ruta>… (entre comillas si tienen espacios)");
        }
        for p in &paths {
            if !p.exists() {
                bail!("esa ruta no existe: {}", p.display());
            }
        }
        let peer = self
            .service
            .connected()
            .into_iter()
            .next()
            .or_else(|| self.service.peers().into_iter().map(|(id, _)| id).next())
            .context("no hay ningún equipo vinculado: «vincular» o «esperar» primero")?;
        if !self.service.connected().contains(&peer) {
            println!("Conectando con «{}»…", nombre_de(&self.service, &peer));
            self.handle.block_on(self.service.connect(peer))?;
        }
        let servicio = self.service.clone();
        self.handle.block_on(async move {
            servicio.send_files(peer, paths);
        });
        println!("Mandando los archivos a «{}»: quedan en su carpeta de descargas (la mía, si me mandan a mí, es la propia del simulado).", nombre_de(&self.service, &peer));
        Ok(())
    }
}

/// Cuenta un cuadro de `ver` y, como mucho cada 2 segundos, muestra
/// cuadros/segundo, kbps, resolución y la última marca de tiempo.
fn contadores_frame(contadores: &Contadores, frame: &VideoFrame) {
    contadores.frames.fetch_add(1, Ordering::Relaxed);
    contadores.bytes.fetch_add(frame.data.len() as u64, Ordering::Relaxed);
    *contadores.pts.lock().unwrap_or_else(|e| e.into_inner()) = frame.pts_us;
    if let Some(f) = frame.format() {
        *contadores.formato.lock().unwrap_or_else(|e| e.into_inner()) = Some((f.width, f.height));
    }
    let mut ventana = contadores.ventana.lock().unwrap_or_else(|e| e.into_inner());
    let (inicio, frames0, bytes0) = *ventana;
    let ahora = Instant::now();
    let pasaron = ahora.duration_since(inicio);
    if pasaron >= Duration::from_secs(2) {
        let frames = contadores.frames.load(Ordering::Relaxed) - frames0;
        let bytes = contadores.bytes.load(Ordering::Relaxed) - bytes0;
        let pts = *contadores.pts.lock().unwrap_or_else(|e| e.into_inner());
        let formato = (*contadores.formato.lock().unwrap_or_else(|e| e.into_inner()))
            .map(|(w, h)| format!("{w}×{h}"))
            .unwrap_or_else(|| "—".into());
        let secs = pasaron.as_secs_f64().max(0.001);
        println!(
            "viendo: {:.1} cuadros/s · {:.0} kbps · {formato} · última marca {pts} µs",
            frames as f64 / secs,
            bytes as f64 * 8.0 / secs / 1000.0
        );
        *ventana = (ahora, contadores.frames.load(Ordering::Relaxed), contadores.bytes.load(Ordering::Relaxed));
    }
}

/// Los segundos que se escriben a mano: entre 0 y una hora (`NaN` no vale).
fn duracion(secs: f64) -> Result<Duration> {
    if !secs.is_finite() {
        bail!("los segundos no son un número");
    }
    Ok(Duration::from_secs_f64(secs.clamp(0.0, 3600.0)))
}

fn recortar(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn desquotar(s: &str) -> PathBuf {
    let rutas = parsear_rutas(s);
    rutas.into_iter().next().unwrap_or_else(|| PathBuf::from(s))
}

/// Una imagen sintética (degradado) para «copiar imagen», en RGBA.
fn imagen_sintetica() -> (usize, usize, Vec<u8>) {
    let (w, h) = (96usize, 64usize);
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            rgba[i] = ((x * 255) / w) as u8;
            rgba[i + 1] = ((y * 255) / h) as u8;
            rgba[i + 2] = 200;
            rgba[i + 3] = 255;
        }
    }
    (w, h, rgba)
}

/// Parte una línea en rutas, respetando comillas simples y dobles
/// (`enviar "mi foto.png" otra.txt`).
pub fn parsear_rutas(s: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut actual = String::new();
    let mut comilla: Option<char> = None;
    let mut escapada = false;
    let mut alguna = false;
    for c in s.chars() {
        if escapada {
            actual.push(c);
            escapada = false;
            alguna = true;
            continue;
        }
        match comilla {
            Some(q) => {
                if c == q {
                    comilla = None;
                } else {
                    actual.push(c);
                }
                alguna = true;
            }
            None => match c {
                '\'' | '"' => {
                    comilla = Some(c);
                    alguna = true;
                }
                '\\' => escapada = true,
                c if c.is_whitespace() => {
                    if alguna || !actual.is_empty() {
                        out.push(PathBuf::from(std::mem::take(&mut actual)));
                        alguna = false;
                    }
                }
                c => {
                    actual.push(c);
                    alguna = true;
                }
            },
        }
    }
    if alguna || !actual.is_empty() {
        out.push(PathBuf::from(actual));
    }
    out
}

const AYUDA: &str = "Comandos:
  ayuda                        Esta lista
  vincular [id]                Vincularme con la pill (sin id, la busco en la red y te pregunto el código que muestra)
  esperar                      Esperar un vínculo: te muestro el código cuando la pill se vincule conmigo
  estado                       Vinculados, conectados, ruta y latencia, cursor virtual, quién mira y ajustes
  ver                          Pedir ver la pantalla del otro (solo cuento los cuadros, cada 2 s)
  dejar                        Dejar de ver su pantalla
  pedir control|portapapeles   Pedirle a la pill controlar su pantalla (antes de «ver») o el portapapeles
  control si | control no      Si la pill puede controlar mi pantalla sintética cuando la mira (apagado por defecto)
  aceptar / rechazar           Contestar un pedido de ver mi pantalla (solo si --aceptar preguntar)
  usar [segundos]              Simular que el dueño usa este equipo (por defecto 3 s): el cursor vuelve al otro
  red cortar [segundos]        Corte silencioso de red por unos segundos (por defecto 10)
  red cerrar                   Cerrar las sesiones limpio; reconecto solo
  copiar texto <…>             Poner texto en mi portapapeles virtual
  copiar imagen                Poner una imagen sintética en mi portapapeles virtual
  copiar archivo <ruta>        Poner un archivo allí, como si lo copiaras en el Finder
  pegar                          Mostrar lo que hay en mi portapapeles virtual
  enviar <ruta>…               Mandar archivos o carpetas al equipo conectado (comillas si hay espacios)
  cancelar                     Cancelar el último envío, mío o del otro
  salir                        Terminar (el cursor de la pill vuelve)";

// ---------------------------------------------------------------------------
// Pantalla sintética
// ---------------------------------------------------------------------------

/// Lo que describe a las pantallas sintéticas: la pedida con `--pantalla` y
/// una segunda más chica, para probar el selector de la pill.
struct PantallaConfig {
    ancho: u32,
    alto: u32,
    fps: u32,
    nombre: String,
}

fn monitores_sinteticos(cfg: &PantallaConfig) -> Vec<ScreenInfo> {
    let segundo_ancho = ((cfg.ancho / 2).clamp(320, 1280)) & !1;
    let segundo_alto = ((cfg.alto / 2).clamp(240, 720)) & !1;
    vec![
        ScreenInfo { index: 0, width: cfg.ancho, height: cfg.alto, primary: true },
        ScreenInfo { index: 1, width: segundo_ancho, height: segundo_alto, primary: false },
    ]
}

fn area_de(monitors: &[ScreenInfo], index: u32) -> Rect {
    let m = monitors.iter().find(|m| m.index == index).unwrap_or(&monitors[0]);
    Rect { x: 0.0, y: 0.0, w: m.width as f64, h: m.height as f64 }
}

/// Pone el generador de cuadros sintéticos como quien comparte esta pantalla.
fn instalar_pantalla(service: &Arc<Service>, cfg: Arc<PantallaConfig>) {
    let svc = service.clone();
    service.set_screen_handler(Some(Arc::new(move |request: ScreenRequest| -> std::result::Result<ScreenSource, String> {
        let peer: EndpointId = request.device_id.parse().map_err(|_| "quien pide ver no es un equipo".to_string())?;
        let monitors = monitores_sinteticos(&cfg);
        let inicial = if request.monitor.is_some_and(|m| monitors.iter().any(|x| x.index == m)) { request.monitor.unwrap() } else { 0 };
        let (frames_tx, frames) = tmpsc::channel(4);
        let (control_tx, control_rx) = tmpsc::unbounded_channel::<VideoControl>();
        svc.set_screen_area(peer, Some(area_de(&monitors, inicial)));
        let cfg2 = cfg.clone();
        let svc2 = svc.clone();
        std::thread::Builder::new()
            .name("sim-pantalla".into())
            .spawn(move || generar(peer, cfg2, request.max_width, inicial, frames_tx, control_rx, svc2))
            .map_err(|e| e.to_string())?;
        Ok(ScreenSource { frames, control: control_tx, max_bitrate: BITRATE, monitors, monitor: inicial })
    })));
}

/// El hilo que dibuja y codifica la pantalla sintética a 30 (o `--fps`)
/// cuadros por segundo, hasta que quien mira pide parar o se cierra el canal.
fn generar(
    peer: EndpointId,
    cfg: Arc<PantallaConfig>,
    max_width: u32,
    mut monitor: u32,
    frames_tx: tmpsc::Sender<VideoFrame>,
    mut asked: tmpsc::UnboundedReceiver<VideoControl>,
    service: Arc<Service>,
) {
    let monitors = monitores_sinteticos(&cfg);
    let mut encoder = ScreenEncoder::new(max_width, BITRATE, cfg.fps as f32);
    let mut bitrate = BITRATE;
    let started = Instant::now();
    let period = Duration::from_secs_f32(1.0 / cfg.fps.max(1) as f32);
    let mut cuadro: u64 = 0;
    let mut buffer: Vec<u8> = Vec::new();

    'salida: loop {
        let tick = Instant::now();
        loop {
            match asked.try_recv() {
                Ok(VideoControl::RequestKeyframe) => encoder.request_keyframe(),
                Ok(VideoControl::SetBitrate { bps }) => {
                    bitrate = bps;
                    encoder.set_bitrate(bps);
                }
                Ok(VideoControl::SetMonitor { index }) => {
                    if monitors.iter().any(|m| m.index == index) {
                        monitor = index;
                        service.set_screen_area(peer, Some(area_de(&monitors, monitor)));
                        encoder = ScreenEncoder::new(max_width, bitrate.max(1), cfg.fps as f32);
                        cuadro = 0;
                    }
                }
                // Son de la cámara del celular: una pantalla no los recibe.
                Ok(VideoControl::SetLens { .. } | VideoControl::SetTorch { .. } | VideoControl::SetZoom { .. } | VideoControl::SetSize { .. }) => {}
                Ok(VideoControl::Stop) | Err(tmpsc::error::TryRecvError::Disconnected) => break 'salida,
                Err(tmpsc::error::TryRecvError::Empty) => break,
            }
        }
        if frames_tx.capacity() == 0 {
            std::thread::sleep(period);
            continue;
        }
        let info = monitors.iter().find(|m| m.index == monitor).unwrap_or(&monitors[0]);
        let (fx, fy) = fraccion_cursor();
        dibujar_cuadro(&mut buffer, info.width, info.height, cuadro, monitor, &cfg.nombre, fx, fy);
        let pts_us = started.elapsed().as_micros() as u64;
        match encoder.encode(&buffer, info.width, info.height) {
            Ok(out) => {
                for (flags, data) in out {
                    if frames_tx.blocking_send(VideoFrame { flags, pts_us, data }).is_err() {
                        break 'salida;
                    }
                }
            }
            Err(_) => break 'salida,
        }
        cuadro = cuadro.wrapping_add(1);
        if let Some(rest) = period.checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    service.set_screen_area(peer, None);
}

fn fraccion_cursor() -> (f64, f64) {
    let (x, y) = sys::sim::cursor();
    let (w, h) = sys::sim::virtual_screen();
    let fx = if w > 1 { (x / (w - 1) as f64).clamp(0.0, 1.0) } else { 0.5 };
    let fy = if h > 1 { (y / (h - 1) as f64).clamp(0.0, 1.0) } else { 0.5 };
    (fx, fy)
}

/// Dibuja un cuadro BGRA sintético: degradado con barras que se mueven, el
/// nombre y el número de cuadro en una fuente de bits mínima, y el cursor
/// virtual encima, en su posición real.
pub fn dibujar_cuadro(bgra: &mut Vec<u8>, width: u32, height: u32, cuadro: u64, monitor: u32, nombre: &str, fx: f64, fy: f64) {
    let (w, h) = (width as usize, height as usize);
    bgra.resize(w * h * 4, 0);
    let desplazamiento = ((cuadro * 6) % (width.max(1) as u64)) as usize;
    for y in 0..h {
        let ty = if h > 1 { y * 255 / (h - 1) } else { 0 };
        for x in 0..w {
            let barra = ((x + desplazamiento) % 320) < 44;
            let mut b = 210usize.saturating_sub(ty / 2);
            let g = 70 + (x % 256) / 3;
            let mut r = 60 + ty / 2;
            if barra {
                b = b.saturating_sub(70);
                r = r.saturating_sub(20);
            }
            let i = (y * w + x) * 4;
            bgra[i] = b as u8;
            bgra[i + 1] = g as u8;
            bgra[i + 2] = r as u8;
            bgra[i + 3] = 255;
        }
    }
    let titulo = format!("{nombre} {monitor}");
    let linea = format!("CUADRO {cuadro}");
    dibujar_texto(bgra, w, h, 24, 24, 6, &titulo.to_uppercase(), [255, 255, 255]);
    dibujar_texto(bgra, w, h, 24, 24 + 6 * 7, 6, &linea, [255, 230, 150]);
    dibujar_cursor(bgra, w, h, fx, fy);
}

fn dibujar_texto(bgra: &mut [u8], w: usize, h: usize, mut x: usize, y: usize, escala: usize, texto: &str, color: [u8; 3]) {
    for c in texto.chars() {
        let Some(rows) = glifo(c) else {
            x += 4 * escala;
            continue;
        };
        for (fila, bits) in rows.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    for dy in 0..escala {
                        for dx in 0..escala {
                            set_pixel(bgra, w, h, x + col * escala + dx, y + fila * escala + dy, [color[0], color[1], color[2], 255]);
                        }
                    }
                }
            }
        }
        x += 4 * escala;
    }
}

fn set_pixel(bgra: &mut [u8], w: usize, h: usize, x: usize, y: usize, px: [u8; 4]) {
    if x < w && y < h {
        let i = (y * w + x) * 4;
        if i + 3 < bgra.len() {
            bgra[i..i + 4].copy_from_slice(&px);
        }
    }
}

/// Una flecha sencilla en `(fx, fy)`: contorno negro y relleno blanco.
fn dibujar_cursor(bgra: &mut [u8], w: usize, h: usize, fx: f64, fy: f64) {
    if w == 0 || h == 0 {
        return;
    }
    let cx = (fx.clamp(0.0, 1.0) * (w - 1) as f64) as usize;
    let cy = (fy.clamp(0.0, 1.0) * (h - 1) as f64) as usize;
    let dentro = |dx: isize, dy: isize| dy >= 0 && dy < 26 && dx >= 0 && dx <= dy / 2 + (if dy > 18 { 3 } else { 0 });
    for dy in -2isize..28 {
        for dx in -2isize..16 {
            if !dentro(dx, dy) && !(dx >= -1 && dy >= -1 && dentro(dx + 1, dy + 1)) {
                continue;
            }
            let Some(px) = cx.checked_add_signed(dx) else { continue };
            let Some(py) = cy.checked_add_signed(dy) else { continue };
            let borde = !dentro(dx, dy);
            set_pixel(bgra, w, h, px, py, if borde { [0, 0, 0, 255] } else { [255, 255, 255, 255] });
        }
    }
}

/// Fuente de bits mínima (3×5): dígitos y las letras que usan las etiquetas.
fn glifo(c: char) -> Option<[u8; 5]> {
    Some(match c {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' | 'S' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        'A' => [0b111, 0b101, 0b111, 0b101, 0b101],
        'C' => [0b111, 0b100, 0b100, 0b100, 0b111],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b111, 0b100, 0b111],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b101, 0b111, 0b111, 0b111, 0b101],
        'O' => [0b111, 0b101, 0b101, 0b101, 0b111],
        'P' => [0b111, 0b101, 0b111, 0b100, 0b100],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        ' ' => [0; 5],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Avisos: eventos del servicio y resumen del cursor
// ---------------------------------------------------------------------------

async fn tarea_eventos(service: Arc<Service>, mut rx: tmpsc::UnboundedReceiver<Event>, estado: Arc<Mutex<Estado>>) {
    let mut acercamiento_at = Instant::now() - Duration::from_secs(1);
    let mut acercamientos: u64 = 0;
    let mut progreso_at = Instant::now() - Duration::from_secs(2);
    let mut ultimo_acerca: String;
    while let Some(event) = rx.recv().await {
        match event {
            Event::PairCode { name, code } => {
                println!();
                println!("  «{name}» quiere vincularse conmigo. El código que tienes que escribir allá es:  {code}");
                println!();
            }
            Event::Paired { id, name } => {
                println!("Vinculado con «{name}».");
                aplicar_control(&service, &estado, id);
            }
            Event::PairFailed { reason } => println!("No se vinculó: {reason}"),
            Event::Connected { id, name } => {
                println!("«{name}» conectado.");
                aplicar_control(&service, &estado, id);
            }
            Event::Disconnected { name, .. } => println!("«{name}» se desconectó."),
            Event::PeerLayout { id, side, .. } => println!("«{}» está {} de mí (lo eligieron allá).", nombre_de(&service, &id), lado_nombre(side)),
            Event::Layout3Changed { doc } => println!("El orden de pantallas cambió (rev {}).", doc.rev),
            Event::PeerShares { id, side } => {
                println!("«{}» comparte su mouse y teclado conmigo, que estoy {}. Si mueve su cursor a este borde, cruza a mi pantalla virtual.", nombre_de(&service, &id), lado_nombre(side));
            }
            Event::Away { name, .. } => println!("→ el cursor está en «{name}»"),
            Event::Home => println!("← el cursor volvió a este equipo"),
            Event::Returned { name, reason, .. } => println!("← el cursor volvió de «{name}»: {}", motivo_nombre(reason)),
            Event::Reclaimed { name, .. } => println!("← usé este equipo: el cursor de «{name}» se fue"),
            Event::Crossed { .. } => {}
            Event::Controlled { name, on, .. } => {
                println!("{}", if on { format!("→ «{name}» está usando este equipo") } else { format!("← «{name}» dejó de usar este equipo") });
            }
            Event::Clipboard { name, image, .. } => println!("{} copiada en «{name}» llegó a mi portapapeles virtual.", if image { "Imagen" } else { "Texto" }),
            Event::ClipboardTooBig { kind, size } => println!("Lo copiado ({} de {size} bytes) pasa del tope: no se comparte.", match kind { crate::ClipKind::Text => "texto", crate::ClipKind::Image => "imagen", crate::ClipKind::Files => "archivos" }),
            Event::FilesSending { xfer, name, count, bytes, .. } => {
                estado.lock().unwrap_or_else(|e| e.into_inner()).ultimo_envio = Some(xfer);
                println!("→ mandando {count} archivo(s) ({bytes} bytes) a «{name}»");
            }
            Event::FilesReceived { name, paths, purpose, .. } => {
                let donde = if purpose == crate::files::Purpose::Clipboard { "a mi carpeta del portapapeles" } else { "a mi carpeta de descargas del simulado" };
                println!("← de «{name}» llegaron {} {donde}:", paths.len());
                for p in &paths {
                    println!("   {}", p.display());
                }
            }
            Event::FilesSent { name, count, .. } => println!("→ {count} archivo(s) llegaron a «{name}»"),
            Event::FilesFailed { reason, .. } => println!("No se pudieron pasar los archivos: {reason}"),
            Event::FilesIncoming { xfer, name, count, bytes, .. } => {
                estado.lock().unwrap_or_else(|e| e.into_inner()).ultimo_envio = Some(xfer);
                println!("← de «{name}» vienen {count} archivo(s) ({bytes} bytes)");
            }
            Event::FilesProgress { outgoing, have, total, bps, .. } => {
                // Como mucho una línea por segundo, y siempre la del final.
                if progreso_at.elapsed() >= Duration::from_secs(1) || have >= total {
                    progreso_at = Instant::now();
                    let parte = if total > 0 { have as f64 * 100.0 / total as f64 } else { 100.0 };
                    println!("{} {parte:.0} % ({have} de {total} bytes, {:.1} MB/s)", if outgoing { "→" } else { "←" }, bps as f64 / 1_000_000.0);
                }
            }
            Event::FilesPaused { outgoing, .. } => println!("{} en pausa: sigue cuando vuelva la conexión.", if outgoing { "→ envío" } else { "← recepción" }),
            Event::FilesCancelled { outgoing, by_peer, .. } => {
                println!("{} cancelado {}.", if outgoing { "→ envío" } else { "← recepción" }, if by_peer { "por el otro equipo" } else { "aquí" });
            }
            Event::ClipHistory { .. } => {}
            Event::ClipDelivered { seq, id } => println!("Lo copiado (n.º {seq}) llegó a «{}».", nombre_de(&service, &id)),
            // El simulado nunca arrastra archivos: no hay ganchos de mouse.
            Event::DragArmed { .. } | Event::DragDisarmed => {}
            // El simulado no pasa reuniones.
            Event::Migrate { .. } | Event::MigrateItemReceived { .. } | Event::MigrateProgress { .. } | Event::MigrateItemSent { .. } | Event::MigrateItemFailed { .. } => {}
            Event::Error(e) => println!("{e}"),
            Event::ScreenAsked { ask, id, name } => {
                let modo = estado.lock().unwrap_or_else(|e| e.into_inner()).aceptar;
                match modo {
                    Aceptar::Siempre => {
                        service.answer_screen(ask, true);
                        println!("«{name}» pide ver mi pantalla sintética: acepté (--aceptar siempre).");
                    }
                    Aceptar::Nunca => {
                        service.answer_screen(ask, false);
                        println!("«{name}» pide ver mi pantalla sintética: rechacé (--aceptar nunca).");
                    }
                    Aceptar::Preguntar => {
                        estado.lock().unwrap_or_else(|e| e.into_inner()).pendiente = Some(ask);
                        println!("«{name}» pide ver mi pantalla sintética. Escribe «aceptar» o «rechazar».");
                    }
                }
                let _ = id;
            }
            Event::ScreenAskGone { ask } => {
                let mut estado = estado.lock().unwrap_or_else(|e| e.into_inner());
                if estado.pendiente == Some(ask) {
                    estado.pendiente = None;
                    println!("Ese pedido de ver mi pantalla ya no espera respuesta.");
                }
            }
            Event::ScreenWatched { id, name, on, .. } => {
                let mut estado = estado.lock().unwrap_or_else(|e| e.into_inner());
                if on {
                    estado.mirando.insert(id);
                } else {
                    estado.mirando.remove(&id);
                }
                println!("{}", if on { format!("→ «{name}» está viendo mi pantalla sintética") } else { format!("← «{name}» dejó de ver mi pantalla") });
            }
            Event::AccessAsked { name, what, .. } => println!("«{name}» pide permiso: {what:?}."),
            Event::ScreenControl { id, state } => println!("«{}» dice que su pantalla se puede controlar: {}.", nombre_de(&service, &id), estado_control_nombre(state)),
            Event::ScreenControlledBy { name, state, .. } => println!("«{name}» controla mi pantalla sintética: {}.", estado_control_nombre(state)),
            Event::Approach { id, side, along, near } => {
                acercamientos += 1;
                ultimo_acerca = format!("«{}» se acerca por {} ({along:.2})", nombre_de(&service, &id), lado_nombre(side));
                let _ = near;
                if acercamiento_at.elapsed() >= Duration::from_millis(500) {
                    println!("{ultimo_acerca} ({acercamientos} aviso(s) en este rato)");
                    acercamiento_at = Instant::now();
                    acercamientos = 0;
                }
            }
            Event::Blocked { name, reason, here, .. } => match (reason, here) {
                (Some(reason), true) => println!("el sistema no deja mover el cursor aquí ({reason:?}); en el simulado no debería pasar"),
                (Some(reason), false) => println!("«{name}»: el sistema no deja mover el mouse allá ({reason:?})"),
                (None, _) => println!("el mouse vuelve a moverse"),
            },
        }
    }
}

async fn tarea_resumen(_service: Arc<Service>) {
    let mut cursor_visto = sys::sim::movimientos();
    let mut aviso_at = Instant::now() - Duration::from_secs(1);
    let mut botones: Vec<crate::proto::Button> = Vec::new();
    let mut teclas: Vec<u16> = Vec::new();
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let ((x, y), _aqui, botones_now, teclas_now) = sys::sim::estado_cursor();
        if botones_now != botones || teclas_now != teclas {
            if teclas_now != teclas {
                println!("teclas: {:?}", teclas_now);
            }
            if botones_now != botones {
                println!("botones: {:?}", botones_now);
            }
            botones = botones_now;
            teclas = teclas_now;
        }
        let movs = sys::sim::movimientos();
        if movs != cursor_visto && aviso_at.elapsed() >= Duration::from_millis(500) {
            println!("cursor virtual en ({x:.0}, {y:.0})");
            aviso_at = Instant::now();
            cursor_visto = movs;
        } else if movs == cursor_visto {
            cursor_visto = movs;
        }
    }
}

fn lado_nombre(side: crate::layout::Side) -> &'static str {
    match side {
        crate::layout::Side::Left => "a la izquierda",
        crate::layout::Side::Right => "a la derecha",
        crate::layout::Side::Top => "arriba",
        crate::layout::Side::Bottom => "abajo",
    }
}

fn motivo_nombre(reason: crate::ReturnReason) -> &'static str {
    match reason {
        crate::ReturnReason::LocalUse => "alguien está usando ese equipo",
        crate::ReturnReason::Busy => "ese equipo se está usando ahora",
        crate::ReturnReason::Blocked => "ese equipo no podía mover el mouse",
        crate::ReturnReason::ConnectionLost => "se perdió la conexión",
        crate::ReturnReason::Shortcut => "Ctrl+Alt+Esc",
        crate::ReturnReason::Shake => "sacudiste el mouse",
        crate::ReturnReason::Button => "apretaste «Volver»",
    }
}

fn estado_control_nombre(state: crate::ControlState) -> &'static str {
    match state {
        crate::ControlState::On => "prendido",
        crate::ControlState::Paused => "en pausa",
        crate::ControlState::Off => "apagado",
        crate::ControlState::Other => "apagado",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Side;
    use crate::proto::Button as Btn;
    use crate::Share;

    #[test]
    fn las_rutas_respetan_las_comillas() {
        // `parsear_rutas` recibe solo la cola que sigue a `enviar`.
        let rutas = parsear_rutas(r#""mi foto.png" carpeta/con\ espacios/a.txt simple.txt"#);
        assert_eq!(rutas.len(), 3, "{rutas:?}");
        assert_eq!(rutas[0], PathBuf::from("mi foto.png"));
        assert_eq!(rutas[1], PathBuf::from("carpeta/con espacios/a.txt"));
        assert_eq!(rutas[2], PathBuf::from("simple.txt"));

        let rutas = parsear_rutas("'una sola' \"otra mas\" ");
        assert_eq!(rutas, vec![PathBuf::from("una sola"), PathBuf::from("otra mas")]);
    }

    #[test]
    fn la_pantalla_y_el_modo_se_leen() {
        assert_eq!(parse_pantalla("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_pantalla("800X600"), Some((800, 600)));
        assert_eq!(parse_pantalla("sin medida"), None);
        assert_eq!(parse_pantalla("0x10"), None);

        let args = parse_args(&["--nombre".into(), "Otro".into(), "--pantalla=1280x720".into(), "--aceptar".into(), "siempre".into(), "--fps".into(), "99".into()]).unwrap().unwrap();
        assert_eq!(args.nombre, "Otro");
        assert_eq!(args.pantalla, (1280, 720));
        assert_eq!(args.aceptar, Aceptar::Siempre);
        assert_eq!(args.fps, 60, "los fps se sujetan a 60");
    }

    #[test]
    fn un_cuadro_sintetico_codifica_y_se_decodifica_a_su_medida() {
        use atic_capture::h264::out;
        let mut bgra = Vec::new();
        dibujar_cuadro(&mut bgra, 640, 360, 42, 1, "Equipo simulado", 0.25, 0.75);
        assert_eq!(bgra.len(), 640 * 360 * 4);

        let mut encoder = ScreenEncoder::new(320, 1_000_000, 30.0);
        let salida = encoder.encode(&bgra, 640, 360).unwrap();
        assert!(salida.iter().any(|(f, _)| *f == out::FORMAT), "debe salir el FORMAT: {:?}", salida.iter().map(|(f, _)| *f).collect::<Vec<_>>());
        let formato = salida.iter().find(|(f, _)| *f & out::FORMAT != 0).unwrap();
        assert_eq!(String::from_utf8(formato.1.clone()).unwrap(), r#"{"width":320,"height":180,"rotation":0}"#);
        let clave = salida.iter().find(|(f, _)| *f & out::KEY != 0).expect("un keyframe");
        assert_ne!(clave.0 & out::CONFIG, 0, "el keyframe lleva CONFIG");

        let mut decoder = atic_capture::h264::Decoder::new().unwrap();
        let frame = decoder.decode(&clave.1).unwrap().expect("un cuadro decodificado");
        assert_eq!((frame.width, frame.height), (320, 180));
        assert_eq!(frame.bgra.len(), 320 * 180 * 4);
    }

    type Rx = tmpsc::UnboundedReceiver<Event>;

    async fn next(rx: &mut Rx, what: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.expect("no llegó a tiempo").unwrap();
            if what(&event) {
                return event;
            }
        }
    }

    /// El aviso de llegada puede adelantarse a que lo copiado quede aplicado:
    /// se espera hasta que el portapapeles en memoria tenga el texto.
    async fn esperar_contenido(service: &Service, texto: &str) -> Option<Content> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let contenido = service.clip().contenido();
            if contenido == Some(Content::Text(texto.to_string())) {
                return contenido;
            }
            assert!(Instant::now() < deadline, "nunca llegó «{texto}»: hay {:?}", contenido);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn esperar_cursor(x: f64, y: f64) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (cx, cy) = sys::sim::cursor();
            if (cx - x).abs() < 1.0 && (cy - y).abs() < 1.0 {
                return;
            }
            assert!(Instant::now() < deadline, "el cursor no llegó a ({x}, {y}): está en ({cx}, {cy})");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Extremo a extremo, con dos `Service` reales por loopback: uno hace de
    /// pill (comparte) y el otro lleva instalada la pantalla sintética.
    /// Todo el estado de `sys::sim` va bajo el candado del módulo.
    #[tokio::test]
    async fn extremo_a_extremo_con_el_equipo_simulado() {
        use atic_sync::video::flags;
        use crate::files::Purpose;
        use crate::layout::Rect;

        let _candado = sys::sim::candado().lock().unwrap_or_else(|e| e.into_inner());
        sys::sim::reiniciar();

        let base = std::env::temp_dir().join(format!("atic-kvm-sim-e2e-{}", std::process::id()));
        let descargas = base.join("descargas");
        std::fs::create_dir_all(&descargas).unwrap();
        let _descargas = crate::service::tests::ARCHIVOS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("ATIC_KVM_DOWNLOADS", &descargas);

        let (pill_tx, mut pill_rx) = tmpsc::unbounded_channel();
        let (sim_tx, mut sim_rx) = tmpsc::unbounded_channel();
        let pill = Arc::new(Service::start(&base.join("pill"), "Pill".into(), pill_tx).await.unwrap());
        let sim = Arc::new(Service::start(&base.join("sim"), "Equipo simulado".into(), sim_tx).await.unwrap());
        pill.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([sim.node().endpoint.addr()]));
        sim.node().endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([pill.node().endpoint.addr()]));

        // La pill se vincula con el simulado, que abrió el vínculo.
        sim.open_pairing(Duration::from_secs(60));
        let (code_tx, code_rx) = tokio::sync::oneshot::channel::<String>();
        let shown = tokio::spawn(async move {
            let Event::PairCode { code, .. } = next(&mut sim_rx, |e| matches!(e, Event::PairCode { .. })).await else { unreachable!() };
            code_tx.send(code).unwrap();
            sim_rx
        });
        let peer = pill.pair(sim.id(), async move { Ok(code_rx.await?) }).await.unwrap();
        assert_eq!(peer.name, "Equipo simulado");
        let mut sim_rx = shown.await.unwrap();
        next(&mut sim_rx, |e| matches!(e, Event::Paired { .. })).await;

        // La pantalla sintética queda instalada en el simulado.
        instalar_pantalla(&sim, Arc::new(PantallaConfig { ancho: 1920, alto: 1080, fps: 30, nombre: "Equipo simulado".into() }));

        // La pill comparte con el simulado (a su derecha) y quedan conectados.
        pill.share(Some(Share { peer: sim.id(), side: Side::Right })).unwrap();
        next(&mut pill_rx, |e| matches!(e, Event::Connected { .. })).await;
        next(&mut sim_rx, |e| matches!(e, Event::Connected { .. })).await;

        // --- Texto en ambos sentidos, por el portapapeles en memoria.
        pill.clip().escribir_texto("hola desde la pill".into()).unwrap();
        next(&mut sim_rx, |e| matches!(e, Event::Clipboard { image: false, .. })).await;
        assert_eq!(esperar_contenido(&sim, "hola desde la pill").await, Some(Content::Text("hola desde la pill".into())));

        sim.clip().escribir_texto("hola desde el simulado".into()).unwrap();
        next(&mut pill_rx, |e| matches!(e, Event::Clipboard { image: false, .. })).await;
        assert_eq!(esperar_contenido(&pill, "hola desde el simulado").await, Some(Content::Text("hola desde el simulado".into())));

        // --- Archivos por el portapapeles, en ambos sentidos.
        let origen = base.join("origen");
        std::fs::create_dir_all(&origen).unwrap();
        let archivo_pill = origen.join("de-la-pill.txt");
        std::fs::write(&archivo_pill, "contenido de la pill").unwrap();
        pill.clip().escribir_archivos(std::slice::from_ref(&archivo_pill)).unwrap();
        let Event::FilesReceived { paths, .. } = next(&mut sim_rx, |e| matches!(e, Event::FilesReceived { purpose: Purpose::Clipboard, .. })).await else { unreachable!() };
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "contenido de la pill");

        let archivo_sim = origen.join("del-simulado.txt");
        std::fs::write(&archivo_sim, "contenido del simulado").unwrap();
        sim.clip().escribir_archivos(std::slice::from_ref(&archivo_sim)).unwrap();
        let Event::FilesReceived { paths, .. } = next(&mut pill_rx, |e| matches!(e, Event::FilesReceived { purpose: Purpose::Clipboard, .. })).await else { unreachable!() };
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "contenido del simulado");

        // --- Ver la pantalla sintética: primero rechazada.
        let (end_tx, mut ended) = tmpsc::unbounded_channel::<Option<String>>();
        let vista_rechazada = pill
            .watch_screen(
                sim.id(),
                640,
                None,
                Box::new(|_, _| {}),
                Box::new(|_| {}),
                Box::new(move |reason| {
                    let _ = end_tx.send(reason);
                }),
            )
            .expect("el simulado está vinculado");
        let Event::ScreenAsked { ask, .. } = next(&mut sim_rx, |e| matches!(e, Event::ScreenAsked { .. })).await else { unreachable!() };
        sim.answer_screen(ask, false);
        let reason = tokio::time::timeout(Duration::from_secs(20), ended.recv()).await.expect("no llegó a tiempo").unwrap();
        assert!(reason.as_deref().is_some_and(|r| r.contains("No aceptaron")), "{reason:?}");
        drop(vista_rechazada);

        // --- Ver la pantalla sintética: aceptada, con dos monitores y control.
        let (frames_tx, mut frames_rx) = tmpsc::unbounded_channel::<VideoFrame>();
        let (ready_tx, mut ready_rx) = tmpsc::unbounded_channel::<(Vec<ScreenInfo>, u32)>();
        let (end_tx, mut ended) = tmpsc::unbounded_channel::<Option<String>>();
        let vista = pill
            .watch_screen(
                sim.id(),
                640,
                None,
                Box::new(move |m, c| {
                    let _ = ready_tx.send((m, c));
                }),
                Box::new(move |f| {
                    let _ = frames_tx.send(f);
                }),
                Box::new(move |r| {
                    let _ = end_tx.send(r);
                }),
            )
            .expect("el simulado está vinculado");
        let Event::ScreenAsked { ask, .. } = next(&mut sim_rx, |e| matches!(e, Event::ScreenAsked { .. })).await else { unreachable!() };
        sim.answer_screen(ask, true);
        let (monitores, actual) = tokio::time::timeout(Duration::from_secs(20), ready_rx.recv()).await.expect("sin monitores").unwrap();
        assert_eq!(monitores.len(), 2, "dos monitores sintéticos");
        assert_eq!(actual, 0);

        // FORMAT y un keyframe con CONFIG, decodificables a 640×360.
        let mut decoder = atic_capture::h264::Decoder::new().unwrap();
        let mut visto_formato = false;
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(20), frames_rx.recv()).await.expect("sin cuadros").unwrap();
            if frame.flags & flags::FORMAT != 0 {
                visto_formato = true;
                assert_eq!(frame.format().map(|f| (f.width, f.height)), Some((640, 360)));
            }
            if frame.flags & (flags::KEY | flags::CONFIG) == (flags::KEY | flags::CONFIG) {
                let dec = decoder.decode(&frame.data).unwrap().expect("cuadro");
                assert_eq!((dec.width, dec.height), (640, 360));
                break;
            }
        }
        assert!(visto_formato);

        // Control: el simulado da permiso y pone el área (ya la puso el
        // generador); la entrada de la pill mueve el cursor virtual.
        sim.set_screen_control(pill.id(), true);
        sim.set_screen_area(pill.id(), Some(Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 }));
        next(&mut pill_rx, |e| matches!(e, Event::ScreenControl { state: crate::ControlState::On, .. })).await;
        assert!(pill.screen_input(&sim.id(), crate::ScreenInput::PointerAt { x: 0.5, y: 0.5 }));
        esperar_cursor(960.0, 540.0).await;
        assert!(pill.screen_input(&sim.id(), crate::ScreenInput::Button { button: Btn::Left, down: true }));
        {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if sys::sim::estado_cursor().2 == vec![Btn::Left] {
                    break;
                }
                assert!(Instant::now() < deadline, "el clic no quedó como estado observable: {:?}", sys::sim::estado_cursor());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        assert!(pill.screen_input(&sim.id(), crate::ScreenInput::Button { button: Btn::Left, down: false }));

        sim.stop_screen(None);
        let ended_reason = tokio::time::timeout(Duration::from_secs(20), ended.recv()).await.expect("sin fin de vista").unwrap();
        assert_eq!(ended_reason, None);
        drop(vista);

        // --- Cruce del cursor desde el lado de la pill.
        let grabs = sys::sim::grabs();
        assert!(!grabs.is_empty(), "la pill debió registrar su gancho al compartir");
        let grab_pill = grabs[0].clone();
        use crate::source::Verdict;
        assert_eq!(grab_pill.on_move(1919.0, 540.0, 5.0, 0.0, true), Verdict::Swallow);
        assert!(grab_pill.is_remote());
        next(&mut sim_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        esperar_cursor(0.0, 540.0).await;

        // Se mueve el cursor virtual con lo que manda la pill...
        assert_eq!(grab_pill.on_move(1919.0, 540.0, 20.0, 0.0, true), Verdict::Swallow);
        esperar_cursor(20.0, 540.0).await;

        // ...y vuelve por el borde (empujar hacia la izquierda en el borde).
        for _ in 0..6 {
            grab_pill.on_move(1919.0, 540.0, -10.0, 0.0, true);
            tokio::time::sleep(Duration::from_millis(60)).await;
            if !grab_pill.is_remote() {
                break;
            }
        }
        assert!(!grab_pill.is_remote(), "el cursor debió volver por el borde");
        next(&mut pill_rx, |e| matches!(e, Event::Home)).await;

        // --- «El dueño usa su equipo»: el cursor vuelve con LocalUse.
        assert_eq!(grab_pill.on_move(1919.0, 540.0, 5.0, 0.0, true), Verdict::Swallow);
        assert!(grab_pill.is_remote());
        next(&mut sim_rx, |e| matches!(e, Event::Controlled { on: true, .. })).await;
        // Dar tiempo a que el servicio prenda la vigilancia de uso local.
        tokio::time::sleep(Duration::from_millis(300)).await;
        // En el mismo hilo de la prueba: bloquea el runtime un rato, pero el
        // aviso de uso local es síncrono y el `Yield` se procesa al volver.
        sys::sim::simular_uso_local(Duration::from_millis(900));
        let Event::Returned { reason, .. } = next(&mut pill_rx, |e| matches!(e, Event::Returned { reason: crate::ReturnReason::LocalUse, .. })).await else { unreachable!() };
        assert_eq!(reason, crate::ReturnReason::LocalUse);
        assert!(!grab_pill.is_remote());

        pill.stop();
        sim.stop();
        let _ = std::fs::remove_dir_all(&base);
    }
}
