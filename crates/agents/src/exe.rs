//! Encontrar el ejecutable de un agente.
//!
//! # Por qué esto existe
//!
//! `Command::new("opencode")` falla en Windows con «program not found», y
//! `Command::new("claude")` funciona. La diferencia no es el PATH: es que
//! `claude` se instala como `claude.exe` y `opencode` como un **shim de npm**
//! —`opencode.cmd` y `opencode.ps1`, sin `.exe` al lado—. Windows resuelve eso
//! consultando `PATHEXT`, pero `CreateProcess` (y por lo tanto `Command`) solo
//! agrega `.exe` por su cuenta. El que consulta `PATHEXT` es el intérprete de
//! comandos, no el sistema.
//!
//! Comprobado en esta máquina:
//!
//! ```text
//! claude   -> C:\Users\…\.local\bin\claude.exe          (anda solo)
//! codex    -> C:\…\Programs\OpenAI\Codex\bin\codex.exe   (anda solo)
//! opencode -> C:\Users\…\AppData\Roaming\npm\opencode.cmd (no lo encuentra)
//! ```
//!
//! # Qué NO se acepta
//!
//! `.ps1` y `.vbs` aparecen en `PATHEXT` y **no** son lanzables por
//! `CreateProcess`: necesitan que alguien los interprete. Devolverlos daría el
//! mismo «program not found» un paso más tarde, así que se filtran acá y no se
//! descubre el problema al arrancar la sesión.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Extensiones que `Command` sabe lanzar en Windows.
///
/// `.bat` y `.cmd` van porque Rust los enruta por el intérprete desde 1.77,
/// con el escapado que arregló BatBadBut. El orden importa: un `.exe` real
/// siempre gana sobre el shim que lo envuelve.
#[cfg(windows)]
const LANZABLES: [&str; 4] = [".exe", ".com", ".cmd", ".bat"];

/// La ruta con la que lanzar `program`, o `None` si no está en el PATH.
///
/// Un nombre que ya trae separador se toma como ruta y no se busca: quien lo
/// escribió sabía dónde estaba.
pub fn resolve(program: &str) -> Option<PathBuf> {
    resolve_all(program).into_iter().next()
}

/// Todas las rutas candidatas para `program`, en orden de preferencia y sin
/// duplicados.
///
/// Quien solo necesita «el primero que anda» (un Node que puede estar roto)
/// las recorre probando cada una, en vez de rendirse con la primera.
pub fn resolve_all(program: &str) -> Vec<PathBuf> {
    let mut out = resolve_all_with(
        program,
        &search_dirs(),
        &exts_from_env(),
        SIN_EXTENSION_SIRVE,
        |p| p.is_file(),
    );
    #[cfg(target_os = "macos")]
    if let Some(standalone) = preferred_standalone(program) {
        if !out.contains(&standalone) {
            out.insert(0, standalone);
        }
    }
    out
}

/// Instalación standalone que le gana al PATH.
///
/// OpenCode v2 se instala con el script oficial en `~/.opencode/bin` y puede
/// convivir con el shim npm de v1 (Homebrew, nvm). Cuando están los dos, la
/// standalone es la que Atic tiene que usar: v2 es la que el usuario eligió
/// al instalar y trae su propio `opencode mcp add`.
#[cfg(target_os = "macos")]
fn preferred_standalone(program: &str) -> Option<PathBuf> {
    if program != "opencode" {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let candidate = home.join(".opencode").join("bin").join("opencode");
    candidate.is_file().then_some(candidate)
}

/// Dónde buscar: el PATH del proceso y, en Windows, el fresco del registro.
///
/// El env del proceso queda congelado al arrancar; un instalador que agrega
/// su carpeta al PATH del registro después (agy, claude, grok…) no se vería
/// hasta reiniciar Atic. Se relee por llamada: `cli_on_path` corre poco.
///
/// En macOS una app abierta desde Finder hereda el PATH mínimo del sistema, así
/// que además se suman las carpetas donde instaladores y gestores de paquetes
/// dejan los CLIs (Homebrew, `~/.local/bin`, `~/.opencode/bin`…).
pub fn search_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        merge_path_dirs(merge_path_dirs(dirs_from_env(), dirs_from_registry()), windows_known_dirs())
    }
    #[cfg(target_os = "macos")]
    {
        merge_path_dirs(merge_path_dirs(dirs_from_env(), login_shell_dirs()), macos_user_dirs())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        dirs_from_env()
    }
}

/// Carpetas de usuario donde los CLIs de agentes suelen quedar en macOS.
///
/// No se filtra por existencia: agregar una carpeta que no está es inofensivo
/// (el resolve prueba archivos), y evita releer el disco en cada búsqueda.
#[cfg(target_os = "macos")]
fn macos_user_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [
            ".local/bin",
            ".opencode/bin",
            ".cargo/bin",
            ".bun/bin",
            ".volta/bin",
            "Library/pnpm",
            // El Node que instala Atic Code sin Homebrew (`agent_setup.rs`): sin
            // permisos de administrador, y con `npm -g` que escribe ahí mismo.
            ".local/node/bin",
        ] {
            out.push(home.join(rel));
        }
        // nvm instala cada versión de Node en su propia carpeta; sus globales
        // (claude, codex…) viven ahí. Se recorren todas: no cuesta nada y así
        // no importa cuál esté activa en la shell del usuario.
        if let Ok(versions) = std::fs::read_dir(home.join(".nvm/versions/node")) {
            for version in versions.flatten() {
                out.push(version.path().join("bin"));
            }
        }
        // fnm guarda cada versión en `node-versions/<versión>/installation/bin`:
        // se recorren igual, en sus dos ubicaciones habituales.
        for root in [
            home.join("Library/Application Support/fnm/node-versions"),
            home.join(".local/share/fnm/node-versions"),
        ] {
            if let Ok(versions) = std::fs::read_dir(root) {
                for version in versions.flatten() {
                    out.push(version.path().join("installation").join("bin"));
                }
            }
        }
    }
    for dir in [
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
    ] {
        out.push(PathBuf::from(dir));
    }
    out
}

/// Deja el PATH del proceso con las carpetas de usuario en macOS.
///
/// Una app abierta desde Finder hereda `/usr/bin:/bin:/usr/sbin:/sbin`; sin
/// esto no encuentra `claude`, `codex` ni el resto de los CLIs. Se arma una
/// sola vez al arrancar (antes de crear hilos) y todos los hijos lo heredan:
/// PTY, sesiones ACP, discovery y chequeos de cupo.
#[cfg(target_os = "macos")]
pub fn ensure_user_path_on_process() {
    if let Some(path) = joined_user_path() {
        // SAFETY: se llama al principio de `run`, antes de que la app cree
        // hilos; nadie más está leyendo el entorno.
        std::env::set_var("PATH", path);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn ensure_user_path_on_process() {}

/// Carpetas donde quedan Node y los CLIs en Windows aunque el PATH (ni el del
/// registro) las tenga todavía: el instalador de Node (winget o el `.msi`), el
/// Node que instala Atic Code sin winget, los globales de `npm` y los
/// instaladores nativos (`claude`, `grok`).
///
/// Con esto `npm`, `codex.cmd` y compañía se encuentran apenas se instalan,
/// aunque el instalador no haya avisado del PATH nuevo.
#[cfg(windows)]
fn windows_known_dirs() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut out = Vec::new();
    if let Some(dir) = var("ProgramFiles") {
        out.push(dir.join("nodejs"));
    }
    if let Some(dir) = var("LOCALAPPDATA") {
        out.push(dir.join("Programs").join("atic-node"));
        // El instalador nativo de Codex deja el CLI en su propia `bin`.
        out.push(dir.join("Programs").join("OpenAI").join("Codex").join("bin"));
    }
    if let Some(dir) = var("APPDATA") {
        out.push(dir.join("npm"));
    }
    if let Some(dir) = var("USERPROFILE") {
        out.push(dir.join(".local").join("bin"));
        out.push(dir.join(".grok").join("bin"));
        // El instalador standalone de OpenCode v2: no siempre queda en el PATH.
        out.push(dir.join(".opencode").join("bin"));
    }
    // nvm-windows deja cada versión en su propia carpeta (`vX.Y.Z`, con el
    // `node.exe` adentro): se recorren todas como en macOS.
    if let Some(root) = var("APPDATA").map(|dir| dir.join("nvm")) {
        if let Ok(versions) = std::fs::read_dir(&root) {
            for version in versions.flatten() {
                let dir = version.path();
                if dir.is_dir() {
                    out.push(dir);
                }
            }
        }
    }
    // Solo las que existen: van también al PATH de los hijos, que tiene tope.
    out.retain(|dir| dir.is_dir());
    out
}

/// Vuelve a leer el PATH fresco del sistema y deja al día el caché y (en
/// Windows) el entorno del proceso, sin reiniciar Atic.
///
/// Es lo que hay que llamar cada vez que se abre una consola nueva y cada vez
/// que se re-detectan agentes: lo instalado con Atic abierta aparece sin
/// cerrar nada. Devuelve el PATH calculado, para quien lo necesite directo
/// (una consola nueva). En macOS no toca el entorno: cambiarlo con hilos
/// andando no es seguro ahí, y lo que se lanza lleva el PATH con
/// [`apply_fresh_path`].
///
/// También deja al día el caché de [`cached_path_var`]: la próxima consola o
/// agente que se abra después de instalar algo ya lleva el PATH nuevo. Lee el
/// registro y el disco: va fuera del hilo de la interfaz, salvo al abrir una
/// consola (que lo necesita fresco sí o sí y ya es una acción del usuario).
pub fn refresh_path() -> Option<OsString> {
    let started = Instant::now();
    let path = merged_path_var();
    #[cfg(windows)]
    if let Some(path) = &path {
        // En Windows `set_var` es seguro con hilos: std lo serializa y el sistema
        // guarda el entorno con su propio candado.
        std::env::set_var("PATH", path);
    }
    path_cache().store(started, path.clone(), false);
    path
}

/// Pone al día el PATH de este proceso con el del registro (Windows), sin
/// reiniciar Atic: lo que se instaló con Atic abierta (Node, `npm`, un CLI)
/// queda a la vista de todo lo que se lance después, también de lo que no pasa
/// por [`apply_fresh_path`]. Equivale a [`refresh_path`] sin devolver nada.
pub fn refresh_process_path() {
    refresh_path();
}

/// Olvida el PATH guardado: la próxima [`cached_path_var`] lo vuelve a leer
/// en segundo plano. Las consolas nuevas no lo necesitan (usan
/// [`refresh_path`]), pero quien re-detecta agentes sin abrir nada sí.
pub fn invalidate_path_cache() {
    path_cache().invalidate();
}

/// Cuánto vale el PATH guardado antes de volver a leerlo en segundo plano.
const PATH_CACHE_TTL: Duration = Duration::from_secs(5);

/// El último [`merged_path_var`] calculado, para quien no puede esperar a leer
/// el registro y el disco (una carpeta de red lenta en el PATH congelaría la
/// interfaz).
struct PathCache {
    /// Cuándo empezó el cálculo y lo que dio.
    value: Option<(Instant, Option<OsString>)>,
    /// Hay un recálculo en segundo plano andando.
    refreshing: bool,
}

impl PathCache {
    const fn new() -> Self {
        Self { value: None, refreshing: false }
    }

    /// Lo último calculado y si hay que lanzar un recálculo: si no hay valor o
    /// ya venció, y no hay otro en curso. Si toca, queda marcado en curso.
    fn take(&mut self, now: Instant) -> (Option<OsString>, bool) {
        let stale = match &self.value {
            None => true,
            Some((at, _)) => now.saturating_duration_since(*at) >= PATH_CACHE_TTL,
        };
        let refresh = stale && !self.refreshing;
        if refresh {
            self.refreshing = true;
        }
        (self.value.as_ref().and_then(|(_, path)| path.clone()), refresh)
    }

    /// Olvida lo guardado: la próxima lectura vuelve a leer el sistema.
    fn invalidate(&mut self) {
        self.value = None;
    }

    /// Guarda un cálculo que empezó en `started`. Uno que empezó antes que el
    /// guardado no lo pisa: pudo leer el registro antes de que terminara una
    /// instalación.
    fn store(&mut self, started: Instant, path: Option<OsString>, background: bool) {
        if background {
            self.refreshing = false;
        }
        if self.value.as_ref().is_some_and(|(at, _)| *at > started) {
            return;
        }
        self.value = Some((started, path));
    }
}

static PATH_CACHE: Mutex<PathCache> = Mutex::new(PathCache::new());

fn path_cache() -> std::sync::MutexGuard<'static, PathCache> {
    PATH_CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// [`merged_path_var`] sin bloquear, para el hilo de la interfaz: devuelve lo
/// último calculado y, si venció, lo recalcula en otro hilo para la próxima.
///
/// Mientras no haya un primer cálculo devuelve `None` y el hijo hereda el PATH
/// del proceso; [`warm_path_cache`] lo adelanta al arrancar.
pub fn cached_path_var() -> Option<OsString> {
    let (path, refresh) = path_cache().take(Instant::now());
    if refresh {
        let spawned = std::thread::Builder::new()
            .name("atic-path".into())
            .spawn(|| {
                let started = Instant::now();
                let path = merged_path_var();
                path_cache().store(started, path, true);
            });
        if spawned.is_err() {
            path_cache().refreshing = false;
        }
    }
    path
}

/// Hace el primer cálculo de [`cached_path_var`] en segundo plano, al arrancar.
pub fn warm_path_cache() {
    let _ = cached_path_var();
}

/// Le da a un proceso hijo el PATH fresco ([`merged_path_var`]): el del registro
/// en Windows y las carpetas de usuario en macOS. Así un CLI de npm encuentra
/// `node` aunque Node se haya instalado con Atic abierta.
pub fn apply_fresh_path(command: &mut std::process::Command) {
    if let Some(path) = merged_path_var() {
        command.env("PATH", path);
    }
}

/// Una herramienta que viene junto a `node` (`npm`, `npx`): en su misma carpeta
/// (`npm.cmd` en Windows). No depende del PATH: el instalador de Node las deja
/// siempre ahí, y en PowerShell un `npm` pelado puede caer en `npm.ps1`, que la
/// política de scripts bloquea.
pub fn beside_node(node: &Path, tool: &str) -> Option<PathBuf> {
    let dir = node.parent()?;
    let name = if cfg!(windows) { format!("{tool}.cmd") } else { tool.to_string() };
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

/// Corre `tool` con un argumento (p. ej. `node -v`) y devuelve su salida.
///
/// Dice si un ejecutable encontrado de verdad arranca: un Node con una
/// librería rota (el `dyld` de macOS tras actualizar Homebrew) sale con código
/// distinto de cero antes de decir nada. Si no termina en `timeout`, se mata
/// al hijo y se dice que no responde.
pub fn probe_run(tool: &Path, arg: &str, timeout: Duration) -> Result<String, String> {
    let mut command = std::process::Command::new(tool);
    command
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} no responde a {arg}", tool.display()));
            }
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(first_stderr_line(&out.stderr))
    }
}

/// La primera línea del stderr, recortada: lo que cabe en un aviso (un `dyld`
/// entero no).
fn first_stderr_line(stderr: &[u8]) -> String {
    let line = String::from_utf8_lossy(stderr)
        .lines()
        .next()
        .unwrap_or("terminó con código distinto de cero")
        .trim()
        .to_string();
    const TOPE: usize = 240;
    if line.chars().count() > TOPE {
        format!("{}…", line.chars().take(TOPE).collect::<String>())
    } else {
        line
    }
}

/// El PATH del proceso más las carpetas de usuario de macOS.
#[cfg(target_os = "macos")]
fn joined_user_path() -> Option<std::ffi::OsString> {
    join_no_vacio(merge_path_dirs(merge_path_dirs(dirs_from_env(), login_shell_dirs()), macos_user_dirs()))
}

/// Hace cuánto vale lo último que dijo el shell de inicio de sesión.
#[cfg(target_os = "macos")]
const LOGIN_SHELL_TTL: Duration = Duration::from_secs(60);

/// Cuánto se espera al shell de inicio de sesión al preguntarle su PATH.
#[cfg(target_os = "macos")]
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_millis(1200);

/// Lo último que dijo el shell de inicio de sesión y cuándo.
#[cfg(target_os = "macos")]
static LOGIN_SHELL_CACHE: Mutex<(Option<Instant>, Vec<PathBuf>)> = Mutex::new((None, Vec::new()));

/// Las carpetas del PATH del shell de inicio de sesión del usuario.
///
/// Una app abierta desde el Finder hereda el PATH mínimo del sistema, y el de
/// la terminal del usuario (Homebrew, nvm, fnm…) solo lo sabe su shell. Se
/// pregunta con `$SHELL -l -c 'echo $PATH'` y lo último vale 60 s: si el shell
/// se demora (un `nvm` lento, p. ej.), se devuelven las carpetas ya sabidas y
/// se reintenta en segundo plano, sin frenar la consola que se está abriendo.
#[cfg(target_os = "macos")]
fn login_shell_dirs() -> Vec<PathBuf> {
    let stale = LOGIN_SHELL_CACHE
        .lock()
        .map(|cache| cache.0.is_none_or(|at| at.elapsed() >= LOGIN_SHELL_TTL))
        .unwrap_or(true);
    if stale {
        let _ = std::thread::Builder::new().name("atic-login-shell".into()).spawn(refresh_login_shell_cache);
    }
    LOGIN_SHELL_CACHE.lock().map(|cache| cache.1.clone()).unwrap_or_default()
}

/// Pregunta al shell y guarda lo que dijo (o la hora del intento, si no dijo
/// nada: no se reintenta en bucle una shell rota).
#[cfg(target_os = "macos")]
fn refresh_login_shell_cache() {
    let dirs = read_login_shell_path(LOGIN_SHELL_TIMEOUT);
    if let Ok(mut cache) = LOGIN_SHELL_CACHE.lock() {
        cache.0 = Some(Instant::now());
        if !dirs.is_empty() {
            cache.1 = dirs;
        }
    }
}

/// El PATH que dice `$SHELL -l`, con un tiempo máximo corto: pasado el plazo
/// se mata el hijo y se devuelve vacío.
#[cfg(target_os = "macos")]
fn read_login_shell_path(timeout: Duration) -> Vec<PathBuf> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".to_string());
    let mut child = match std::process::Command::new(&shell)
        .args(["-l", "-c", "echo $PATH"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Vec::new(),
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let line = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string();
    split_path_line(&line, ':', false)
}

/// El PATH fusionado como valor de variable, para el env de las consolas PTY.
/// `None` = nada que fusionar: el hijo hereda el PATH tal cual.
/// Cuánto puede medir el PATH que se le pasa a una consola.
///
/// `cmd` no expande `%PATH%` más allá de ~8 KB: devuelve vacío, y entonces no
/// resuelve ni un comando. El tope deja aire para el resto del bloque.
#[cfg(windows)]
const MAX_PATH_VAR: usize = 7000;

/// El PATH fusionado como valor de variable, para el env de las consolas PTY.
/// `None` = nada que fusionar: el hijo hereda el PATH tal cual.
pub fn merged_path_var() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        elegir_path(dirs_from_env(), merge_path_dirs(dirs_from_registry(), windows_known_dirs()))
    }
    #[cfg(target_os = "macos")]
    {
        joined_user_path()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// Con qué PATH arrancar la consola.
///
/// Normalmente el del proceso más lo que el registro traiga de nuevo. Pero en
/// dev el del proceso viene envenenado: `cargo run` mete en él **un
/// `rustc-link-search` por cada subcarpeta** del árbol CMake de
/// `whisper-rs-sys`, y la fusión pasa del límite que `cmd` sabe expandir. El
/// hijo se queda entonces con un PATH cortado a media ruta, lleno de carpetas
/// de build y sin ninguna de las que sirven: `agy`, `cursor-agent`, `grok`…
///
/// Cuando eso pasa se usa el del registro a secas, que es exactamente lo que
/// tendría una terminal recién abierta, en vez de entregar uno truncado.
#[cfg(windows)]
fn elegir_path(proceso: Vec<PathBuf>, registro: Vec<PathBuf>) -> Option<std::ffi::OsString> {
    let fusionado = join_no_vacio(merge_path_dirs(proceso, registro.clone()));
    match fusionado {
        Some(v) if v.len() <= MAX_PATH_VAR => Some(v),
        // Demasiado largo, o nada que ofrecer: el del registro.
        _ => join_no_vacio(registro),
    }
}

/// `join_paths` de una lista vacía devuelve `Ok("")`, y poner el PATH vacío es
/// peor que no tocarlo: adentro no resuelve nada.
#[cfg(any(windows, target_os = "macos"))]
fn join_no_vacio(dirs: Vec<PathBuf>) -> Option<std::ffi::OsString> {
    if dirs.is_empty() {
        return None;
    }
    std::env::join_paths(dirs).ok().filter(|v| !v.is_empty())
}

/// ¿Un archivo sin extensión puede ejecutarse?
///
/// En Unix sí, y es lo normal. En Windows **no**, y esa diferencia importa
/// más de lo que parece: npm instala TRES archivos al lado —`opencode`
/// (guion de shell, sin extensión), `opencode.cmd` y `opencode.ps1`—. Aceptar
/// el primero devuelve una ruta que existe, no es ejecutable, y falla recién
/// al lanzarla con el mismo error 193 que veníamos persiguiendo.
#[cfg(windows)]
const SIN_EXTENSION_SIRVE: bool = false;
#[cfg(not(windows))]
const SIN_EXTENSION_SIRVE: bool = true;

/// Con qué lanzar un agente: el ejecutable y los argumentos a anteponer.
///
/// # Por qué no alcanza con la ruta
///
/// Un `.cmd` **no es un ejecutable**: es un guion para el intérprete. Pasárselo
/// a `CreateProcess` devuelve «%1 is not a valid Win32 application» (error 193),
/// que es lo que pasó al lanzar `opencode.cmd` desde el crate de ACP. La
/// biblioteca estándar de Rust disimula esto desde 1.77 —detecta la extensión y
/// enruta por el intérprete—, pero `async-process`, que es lo que usa ACP por
/// debajo, no lo hace: le entrega la ruta a Windows tal cual.
///
/// Así que el enrutado se hace acá: los guiones salen por `cmd /C`, y los
/// ejecutables de verdad se lanzan directo.
///
/// **Límite conocido:** una ruta con espacios puede confundir a `cmd`, que
/// tiene reglas de comillas propias. Ninguno de los instaladores de estos CLIs
/// pone el shim en una ruta con espacios; si alguna vez pasa, se va a ver como
/// un «no se encontró el programa» y hay que mirar acá.
pub fn launcher(program: &str) -> Option<(PathBuf, Vec<String>)> {
    let path = resolve(program)?;
    #[cfg(windows)]
    {
        let es_guion = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
            .unwrap_or(false);
        if es_guion {
            let interprete = std::env::var_os("COMSPEC")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("cmd.exe"));
            return Some((
                interprete,
                vec!["/C".to_string(), path.display().to_string()],
            ));
        }
    }
    Some((path, Vec::new()))
}

/// El núcleo, con el entorno inyectado.
///
/// Separado de [`resolve`] para poder probarlo: la versión pública depende del
/// PATH de la máquina, y un test que dependa de eso pasa acá y falla en CI.
/// Solo lo usan los tests: en la app se usa `resolve_all_with`.
#[cfg(test)]
fn resolve_with(
    program: &str,
    dirs: &[PathBuf],
    exts: &[String],
    bare_ok: bool,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }

    // Ya es una ruta: se respeta tal cual, probando las extensiones por si vino
    // sin ella. Una ruta escrita a mano vale aunque no tenga extensión — quien
    // la escribió sabía lo que hacía.
    if program.contains('/') || program.contains('\\') {
        let direct = PathBuf::from(program);
        if direct.extension().is_some() && exists(&direct) {
            return Some(direct);
        }
        if let Some(found) = con_extensiones(&direct, exts, &exists) {
            return Some(found);
        }
        return (bare_ok && exists(&direct)).then_some(direct);
    }

    for dir in dirs {
        let base = dir.join(program);
        // Las extensiones ANTES que el nombre pelado. npm deja TRES archivos
        // juntos —`opencode` (guion de shell), `.cmd` y `.ps1`— y el pelado va
        // primero en orden alfabético: probarlo antes devolvía una ruta que
        // existe, no es ejecutable en Windows, y explotaba al lanzarla.
        if let Some(found) = con_extensiones(&base, exts, &exists) {
            return Some(found);
        }
        if bare_ok && exists(&base) {
            return Some(base);
        }
    }
    None
}

/// Como `resolve_with`, pero con todos los candidatos en orden.
///
/// Quien comprueba que cada candidato anda (un Node roto se salta) los
/// necesita todos: la primera coincidencia no basta.
fn resolve_all_with(
    program: &str,
    dirs: &[PathBuf],
    exts: &[String],
    bare_ok: bool,
    exists: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if program.is_empty() {
        return out;
    }
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };

    // Ya es una ruta: se respeta tal cual, como en `resolve_with`.
    if program.contains('/') || program.contains('\\') {
        let direct = PathBuf::from(program);
        if direct.extension().is_some() && exists(&direct) {
            push(direct);
            return out;
        }
        if let Some(found) = con_extensiones(&direct, exts, &exists) {
            push(found);
        }
        if bare_ok && exists(&direct) {
            push(direct);
        }
        return out;
    }

    for dir in dirs {
        let base = dir.join(program);
        if let Some(found) = con_extensiones(&base, exts, &exists) {
            push(found);
        }
        if bare_ok && exists(&base) {
            push(base);
        }
    }
    out
}

fn con_extensiones(
    base: &Path,
    exts: &[String],
    exists: &impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    for ext in exts {
        let mut name = OsString::from(base.as_os_str());
        name.push(ext);
        let candidate = PathBuf::from(name);
        if exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn dirs_from_env() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default()
}

/// Une `fresh` al final de `base`, sin duplicar ni reordenar: el orden del
/// proceso ya resolvía bien y solo se le suma lo nuevo.
///
/// `case_insensitive` es `true` en Windows (y en macOS, que por defecto tampoco
/// distingue): `C:\DOS` no se agrega si ya está `C:\dos`. Sin plataforma a la
/// vista (tests, lógica pura): se pasa explícito.
pub fn merge_unique(base: Vec<PathBuf>, fresh: Vec<PathBuf>, case_insensitive: bool) -> Vec<PathBuf> {
    let key = |dir: &PathBuf| {
        let text = dir.to_string_lossy().into_owned();
        if case_insensitive {
            text.to_lowercase()
        } else {
            text
        }
    };
    let mut seen: Vec<String> = base.iter().map(&key).collect();
    let mut out = base;
    for dir in fresh {
        let key = key(&dir);
        if !key.is_empty() && !seen.contains(&key) {
            seen.push(key);
            out.push(dir);
        }
    }
    out
}

/// Si `dir` ya está entre `dirs`, con el mismo criterio que [`merge_unique`].
pub fn dir_in_path(dirs: &[PathBuf], dir: &Path, case_insensitive: bool) -> bool {
    let wanted = if case_insensitive {
        dir.to_string_lossy().to_lowercase()
    } else {
        dir.to_string_lossy().into_owned()
    };
    dirs.iter().any(|d| {
        if case_insensitive {
            d.to_string_lossy().to_lowercase() == wanted
        } else {
            d.as_os_str() == dir.as_os_str()
        }
    })
}

/// Junta carpetas en un valor de PATH, sin duplicar (criterio de
/// [`merge_unique`]) y con el separador de la plataforma (`;` en Windows, `:`
/// en el resto). `None` si no queda nada: poner el PATH vacío es peor que no
/// tocarlo.
pub fn join_unique(dirs: &[PathBuf], case_insensitive: bool) -> Option<OsString> {
    let merged = merge_unique(Vec::new(), dirs.to_vec(), case_insensitive);
    if merged.is_empty() {
        return None;
    }
    std::env::join_paths(merged).ok().filter(|v| !v.is_empty())
}

/// Parte un valor de PATH (`dir:dir…` o `dir;dir…`) en carpetas, sin vacías ni
/// duplicadas. Lógica pura para probar los dos separadores sin depender de la
/// plataforma (en la app solo la usa macOS; en pruebas, todas).
#[cfg(any(test, target_os = "macos"))]
fn split_path_line(text: &str, sep: char, case_insensitive: bool) -> Vec<PathBuf> {
    merge_unique(
        Vec::new(),
        text.split(sep).map(|part| PathBuf::from(part.trim())).filter(|p| !p.as_os_str().is_empty()).collect(),
        case_insensitive,
    )
}

/// Fusión sin duplicados, con el proceso primero: su orden ya resolvía bien y
/// solo se le suman al final las carpetas nuevas. La clave va en minúsculas
/// porque Windows no distingue mayúsculas (y macOS, por defecto, tampoco).
#[cfg(any(windows, target_os = "macos"))]
fn merge_path_dirs(process: Vec<PathBuf>, fresh: Vec<PathBuf>) -> Vec<PathBuf> {
    merge_unique(process, fresh, true)
}

/// El PATH vigente en el registro (usuario + sistema). `RegGetValueW` con
/// `RRF_RT_REG_SZ` ya expande los `REG_EXPAND_SZ` (`%SystemRoot%`…).
#[cfg(windows)]
fn dirs_from_registry() -> Vec<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let mut out = Vec::new();
    for (root, subkey) in [
        (HKEY_CURRENT_USER, "Environment"),
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
    ] {
        if let Some(value) = registry_path_value(root, subkey) {
            out.extend(std::env::split_paths(&value));
        }
    }
    out
}

#[cfg(windows)]
fn registry_path_value(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};

    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_w: Vec<u16> = "Path".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut size: u32 = 0;
        if RegGetValueW(
            root,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        ) != 0
            || size == 0
        {
            return None;
        }
        // `size` viene en bytes, con el NUL incluido.
        let mut buf = vec![0u16; size.div_ceil(2) as usize];
        if RegGetValueW(
            root,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        ) != 0
        {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Las extensiones a probar, en orden de preferencia.
#[cfg(windows)]
fn exts_from_env() -> Vec<String> {
    // Se cruza lo que declara el sistema con lo que `Command` sabe lanzar, y se
    // ordena por LANZABLES y no por PATHEXT: si hay `foo.exe` y `foo.cmd`, el
    // ejecutable real es el que hay que usar, aunque el sistema liste `.cmd`
    // primero.
    let declaradas = std::env::var("PATHEXT").unwrap_or_default().to_lowercase();
    LANZABLES
        .iter()
        .filter(|e| declaradas.is_empty() || declaradas.contains(*e))
        .map(|e| e.to_string())
        .collect()
}

/// En Unix un ejecutable no lleva extensión y `Command` ya resuelve el PATH
/// solo. Esto queda por simetría, para que el adaptador no tenga ramas por
/// sistema operativo.
#[cfg(not(windows))]
fn exts_from_env() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// El PATH de la consola cuando el del proceso viene envenenado.
    ///
    /// En dev `cargo run` mete una carpeta de build por cada
    /// `rustc-link-search`, y son cientos: la fusion no cabe en lo que `cmd`
    /// sabe expandir y el hijo se queda sin nada que resolver.
    #[cfg(windows)]
    #[test]
    fn un_path_de_proceso_desbordado_cae_al_del_registro() {
        let basura: Vec<PathBuf> = (0..400)
            .map(|i| PathBuf::from(format!(r"C:\repo\target\debug\build\cmake\sub{i:04}")))
            .collect();
        let registro = vec![
            PathBuf::from(r"C:\Windows\system32"),
            PathBuf::from(r"C:\Users\x\AppData\Local\agy\bin"),
        ];
        let elegido = elegir_path(basura, registro).expect("algo tiene que dar");
        let texto = elegido.to_string_lossy().into_owned();
        assert!(
            texto.len() <= MAX_PATH_VAR,
            "no puede pasarse: {}",
            texto.len()
        );
        assert!(texto.contains(r"agy\bin"), "y lleva lo que sirve: {texto}");
        assert!(
            !texto.contains("sub0000"),
            "sin la basura del build: {texto}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn con_un_path_normal_se_fusiona_como_siempre() {
        let proceso = vec![PathBuf::from(r"C:\Windows\system32")];
        let registro = vec![PathBuf::from(r"C:\Users\x\.grok\bin")];
        let texto = elegir_path(proceso, registro)
            .expect("hay directorios")
            .to_string_lossy()
            .into_owned();
        assert!(texto.contains("system32"), "{texto}");
        assert!(texto.contains(r".grok\bin"), "{texto}");
    }

    /// El caché del PATH: sin valor pide un cálculo (uno solo a la vez), dentro
    /// del plazo no recalcula, al vencer entrega lo viejo y pide otro.
    #[test]
    fn el_cache_del_path_entrega_lo_ultimo_y_recalcula_al_vencer() {
        let t0 = Instant::now();
        let mut cache = PathCache::new();
        assert_eq!(cache.take(t0), (None, true));
        assert_eq!(cache.take(t0), (None, false), "ya hay uno en curso");

        cache.store(t0, Some(OsString::from("/a")), true);
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(cache.take(t1), (Some(OsString::from("/a")), false));

        let t2 = t0 + PATH_CACHE_TTL;
        assert_eq!(cache.take(t2), (Some(OsString::from("/a")), true));
    }

    /// Invalidar olvida lo guardado: la próxima lectura vuelve al sistema.
    #[test]
    fn invalidar_el_cache_vuelve_al_sistema() {
        let t0 = Instant::now();
        let mut cache = PathCache::new();
        cache.store(t0, Some(OsString::from("/a")), false);
        cache.invalidate();
        assert_eq!(cache.take(t0), (None, true));
    }

    /// Un CLI que se instala con Atic abierta: la primera búsqueda no lo ve y,
    /// sin tocar ningún caché global, la siguiente sí (el resolve relee el
    /// disco en cada llamada).
    #[cfg(unix)]
    #[test]
    fn un_ejecutable_recien_instalado_se_ve_sin_reiniciar() {
        let root = std::env::temp_dir().join(format!("atic-exe-instala-{}", std::process::id()));
        let dir = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let dirs = vec![dir.clone()];
        assert!(resolve_all_with("micli", &dirs, &[], true, |p| p.is_file()).is_empty());
        // Lo instala el instalador (o `npm -g`) con Atic abierta.
        std::fs::write(dir.join("micli"), "#!/bin/sh\n").unwrap();
        assert_eq!(
            resolve_all_with("micli", &dirs, &[], true, |p| p.is_file()),
            vec![dir.join("micli")]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Un recálculo en segundo plano que empezó antes que el refresco de una
    /// instalación no lo pisa al terminar después.
    #[test]
    fn un_calculo_viejo_no_pisa_al_refresco_de_una_instalacion() {
        let t0 = Instant::now();
        let mut cache = PathCache::new();
        assert!(cache.take(t0).1);
        cache.store(t0 + Duration::from_secs(1), Some(OsString::from("/nuevo")), false);
        cache.store(t0, Some(OsString::from("/viejo")), true);
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(cache.take(t1), (Some(OsString::from("/nuevo")), false));
        assert!(!cache.refreshing, "el de segundo plano ya terminó");
    }

    #[cfg(windows)]
    #[test]
    fn sin_directorios_no_se_toca_el_path_del_hijo() {
        // Poner el PATH vacio deja la consola sin resolver ni un comando.
        assert!(elegir_path(Vec::new(), Vec::new()).is_none());
    }

    /// En Windows el nombre pelado NO se ejecuta; en Unix sí. Los tests fijan
    /// las dos reglas por separado en vez de depender de dónde corren.
    const WIN: bool = false;
    const UNIX: bool = true;

    fn entorno(archivos: &[&str]) -> (Vec<PathBuf>, Vec<String>, HashSet<PathBuf>) {
        let dirs = vec![PathBuf::from("/uno"), PathBuf::from("/dos")];
        let exts = [".exe", ".com", ".cmd", ".bat"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let hay = archivos.iter().map(PathBuf::from).collect();
        (dirs, exts, hay)
    }

    /// El caso que rompía: shim de npm sin `.exe` al lado.
    #[test]
    fn encuentra_el_shim_cmd_de_npm() {
        let (dirs, exts, hay) = entorno(&["/dos/opencode.cmd"]);
        let found = resolve_with("opencode", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/dos/opencode.cmd")));
    }

    /// La regresión de verdad: npm deja los TRES juntos y el pelado va primero
    /// en orden alfabético. Elegirlo devolvía una ruta válida que Windows no
    /// puede ejecutar, y el fallo aparecía recién al lanzar el proceso con
    /// «%1 is not a valid Win32 application».
    #[test]
    fn el_guion_sin_extension_no_le_gana_al_cmd() {
        let (dirs, exts, hay) =
            entorno(&["/uno/opencode", "/uno/opencode.cmd", "/uno/opencode.ps1"]);
        let found = resolve_with("opencode", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/uno/opencode.cmd")));
    }

    /// Y en Unix ese mismo archivo pelado es exactamente lo que hay que correr.
    #[test]
    fn en_unix_el_pelado_si_sirve() {
        let (dirs, _, hay) = entorno(&["/uno/opencode"]);
        let found = resolve_with("opencode", &dirs, &[], UNIX, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/uno/opencode")));
    }

    /// El caso que ya andaba: un `.exe` de verdad.
    #[test]
    fn encuentra_el_exe_directo() {
        let (dirs, exts, hay) = entorno(&["/uno/claude.exe"]);
        let found = resolve_with("claude", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/uno/claude.exe")));
    }

    /// Con los dos presentes gana el ejecutable real, no el envoltorio.
    #[test]
    fn el_exe_le_gana_al_cmd() {
        let (dirs, exts, hay) = entorno(&["/uno/foo.cmd", "/uno/foo.exe"]);
        let found = resolve_with("foo", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/uno/foo.exe")));
    }

    /// El orden del PATH manda entre directorios.
    #[test]
    fn el_primer_directorio_del_path_gana() {
        let (dirs, exts, hay) = entorno(&["/uno/foo.cmd", "/dos/foo.exe"]);
        let found = resolve_with("foo", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(
            found,
            Some(PathBuf::from("/uno/foo.cmd")),
            "un PATH temprano gana aunque el de más allá sea mejor extensión"
        );
    }

    /// `.ps1` está en PATHEXT y NO se puede lanzar: devolverlo solo movería el
    /// fallo a más tarde.
    #[test]
    fn no_devuelve_un_ps1() {
        let (dirs, exts, hay) = entorno(&["/uno/opencode.ps1"]);
        assert_eq!(
            resolve_with("opencode", &dirs, &exts, WIN, |p| hay.contains(p)),
            None
        );
    }

    /// Todos los candidatos, en orden y sin duplicados: quien comprueba cuál
    /// anda (un Node roto se salta) los necesita todos.
    #[test]
    fn resuelve_todos_en_orden_y_sin_duplicados() {
        let (dirs, exts, hay) = entorno(&["/uno/node.cmd", "/uno/node.ps1", "/dos/node.exe", "/dos/node"]);
        let found = resolve_all_with("node", &dirs, &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, vec![PathBuf::from("/uno/node.cmd"), PathBuf::from("/dos/node.exe")]);
    }

    /// En Unix los pelados también salen todos, en orden del PATH.
    #[test]
    fn en_unix_los_pelados_tambien_salen_todos() {
        let (dirs, _, hay) = entorno(&["/uno/node", "/dos/node"]);
        let found = resolve_all_with("node", &dirs, &[], UNIX, |p| hay.contains(p));
        assert_eq!(found, vec![PathBuf::from("/uno/node"), PathBuf::from("/dos/node")]);
    }

    /// Sin nada no hay candidatos, y una ruta explícita da el suyo.
    #[test]
    fn sin_nada_no_hay_candidatos() {
        let (dirs, exts, hay) = entorno(&["/uno/otra_cosa.exe"]);
        assert!(resolve_all_with("node", &dirs, &exts, WIN, |p| hay.contains(p)).is_empty());
        assert!(resolve_all_with("", &dirs, &exts, WIN, |p| hay.contains(p)).is_empty());
        let (_, exts, hay) = entorno(&["/otro/sitio/node.cmd"]);
        assert_eq!(
            resolve_all_with("/otro/sitio/node.cmd", &[PathBuf::from("/uno")], &exts, WIN, |p| hay.contains(p)),
            vec![PathBuf::from("/otro/sitio/node.cmd")]
        );
    }

    /// El detalle de un fallo es su primera línea, recortada.
    #[test]
    fn el_detalle_de_un_fallo_es_su_primera_linea() {
        assert_eq!(first_stderr_line(b"dyld: malo\nsegunda linea"), "dyld: malo");
        assert_eq!(first_stderr_line(b""), "terminó con código distinto de cero");
        assert_eq!(first_stderr_line(b"   "), "");
    }

    /// Un guion falso que anda pasa el probe con su salida.
    #[cfg(unix)]
    #[test]
    fn el_probe_acepta_un_ejecutable_sano() {
        let script = guion_falso("probe-sano", "#!/bin/sh\necho v22.1.0\n");
        let out = probe_del_guion(&script);
        assert_eq!(out, Ok("v22.1.0".to_string()));
        let _ = std::fs::remove_dir_all(script.parent().unwrap());
    }

    /// Un guion falso que sale con código distinto de cero (un Node roto: el
    /// `dyld` de macOS) no pasa, y el error trae su stderr.
    #[cfg(unix)]
    #[test]
    fn el_probe_rechaza_un_node_roto() {
        let script = guion_falso("probe-roto", "#!/bin/sh\necho 'dyld: Library not loaded' >&2\nexit 134\n");
        let out = probe_del_guion(&script);
        assert!(out.as_ref().is_err_and(|e| e.contains("dyld")), "{out:?}");
        let _ = std::fs::remove_dir_all(script.parent().unwrap());
    }

    /// El probe de un guion recién escrito. En Linux, `exec` falla con «Text file busy» si otro
    /// hilo hizo `fork` mientras el guion seguía abierto para escribir (los tests corren en
    /// paralelo): se reintenta un momento, sin cambiar lo que se prueba.
    #[cfg(unix)]
    fn probe_del_guion(script: &Path) -> Result<String, String> {
        let mut out = probe_run(script, "-v", Duration::from_secs(5));
        for _ in 0..20 {
            if !out.as_ref().is_err_and(|e| e.contains("Text file busy")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            out = probe_run(script, "-v", Duration::from_secs(5));
        }
        out
    }

    /// Un guion ejecutable en una carpeta temporal: sin depender de lo que
    /// haya instalado en la máquina.
    #[cfg(unix)]
    fn guion_falso(nombre: &str, cuerpo: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("atic-exe-test-{}-{nombre}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join(nombre);
        std::fs::write(&script, cuerpo).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// Una ruta explícita se respeta sin recorrer el PATH.
    #[test]
    fn una_ruta_explicita_no_se_busca() {
        let (_, exts, hay) = entorno(&["/otro/sitio/opencode.cmd"]);
        let found = resolve_with(
            "/otro/sitio/opencode.cmd",
            &[PathBuf::from("/uno")],
            &exts,
            WIN,
            |p| hay.contains(p),
        );
        assert_eq!(found, Some(PathBuf::from("/otro/sitio/opencode.cmd")));
    }

    /// Y si vino sin extensión, se le prueban igual.
    #[test]
    fn una_ruta_explicita_tambien_prueba_extensiones() {
        let (_, exts, hay) = entorno(&["/otro/opencode.cmd"]);
        let found = resolve_with("/otro/opencode", &[], &exts, WIN, |p| hay.contains(p));
        assert_eq!(found, Some(PathBuf::from("/otro/opencode.cmd")));
    }

    /// La fusión suma solo lo nuevo del registro, al final y sin repetir
    /// (las rutas de Windows no distinguen mayúsculas).
    #[cfg(windows)]
    #[test]
    fn fusiona_proceso_primero_y_sin_duplicados() {
        let merged = merge_path_dirs(
            vec![PathBuf::from(r"C:\uno"), PathBuf::from(r"C:\dos")],
            vec![
                PathBuf::from(r"c:\DOS"),
                PathBuf::from(r"C:\tres"),
                PathBuf::from(""),
            ],
        );
        assert_eq!(
            merged,
            vec![
                PathBuf::from(r"C:\uno"),
                PathBuf::from(r"C:\dos"),
                PathBuf::from(r"C:\tres"),
            ]
        );
    }

    /// La fusión pura: el orden se conserva, lo nuevo va al final y no se
    /// repite. Sin distinguir mayúsculas (Windows) o distinguiendo (Unix).
    #[test]
    fn fusionar_conserva_el_orden_y_no_duplica() {
        let base = vec![PathBuf::from("/b"), PathBuf::from("/a")];
        let fresh = vec![PathBuf::from("/A"), PathBuf::from("/c"), PathBuf::from("")];
        assert_eq!(merge_unique(base.clone(), fresh.clone(), true), vec![PathBuf::from("/b"), PathBuf::from("/a"), PathBuf::from("/c")]);
        assert_eq!(
            merge_unique(base, fresh, false),
            vec![PathBuf::from("/b"), PathBuf::from("/a"), PathBuf::from("/A"), PathBuf::from("/c")]
        );
    }

    /// Una carpeta que ya está no se vuelve a agregar (en Windows, sin
    /// distinguir mayúsculas).
    #[test]
    fn lo_que_ya_esta_no_se_agrega() {
        let dirs = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        assert!(dir_in_path(&dirs, Path::new("/a"), true));
        assert!(dir_in_path(&dirs, Path::new("/A"), true), "en Windows da igual la caja");
        assert!(!dir_in_path(&dirs, Path::new("/A"), false), "en Unix sí importa");
        assert!(!dir_in_path(&dirs, Path::new("/c"), true));
    }

    /// Juntar respeta el separador de cada lado y no deja el PATH vacío.
    #[test]
    fn juntar_no_duplica_y_no_deja_vacio() {
        let dirs = vec![PathBuf::from("/a"), PathBuf::from("/A"), PathBuf::from("/b")];
        let joined = join_unique(&dirs, true).expect("hay carpetas");
        let texto = joined.to_string_lossy().into_owned();
        assert_eq!(texto.matches("/a").count() + texto.matches("/A").count(), 1, "{texto}");
        assert!(texto.contains("/b"), "{texto}");
        assert!(join_unique(&[], true).is_none(), "vacío no toca el PATH");
    }

    /// Partir un valor de PATH con `;` (Windows) o `:` (Unix), sin vacías.
    #[test]
    fn partir_respeta_el_separador() {
        assert_eq!(
            split_path_line(r"C:\a;;C:\b;", ';', true),
            vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")]
        );
        assert_eq!(
            split_path_line("/a::/b:", ':', false),
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    /// Encontrar un ejecutable en una lista de carpetas temporales (Unix).
    #[cfg(unix)]
    #[test]
    fn encuentra_un_ejecutable_en_carpetas_temporales() {
        let root = std::env::temp_dir().join(format!("atic-path-test-{}", std::process::id()));
        let a = root.join("a");
        let b = root.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("miherr"), "#!/bin/sh\n").unwrap();
        let found = resolve_all_with("miherr", &[a.clone(), b.clone()], &[], true, |p| p.is_file());
        assert_eq!(found, vec![b.join("miherr")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Lo mismo en Windows, con el `.cmd` del instalador.
    #[cfg(windows)]
    #[test]
    fn encuentra_un_cmd_en_carpetas_temporales() {
        let root = std::env::temp_dir().join(format!("atic-path-test-{}", std::process::id()));
        let a = root.join("a");
        let b = root.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("miherr.cmd"), "@echo off\n").unwrap();
        let found = resolve_all_with("miherr", &[a.clone(), b.clone()], &[".cmd".to_string()], false, |p| p.is_file());
        assert_eq!(found, vec![b.join("miherr.cmd")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lo_que_no_esta_devuelve_nada() {
        let (dirs, exts, hay) = entorno(&["/uno/otra_cosa.exe"]);
        assert_eq!(
            resolve_with("opencode", &dirs, &exts, WIN, |p| hay.contains(p)),
            None
        );
        assert_eq!(
            resolve_with("", &dirs, &exts, WIN, |p| hay.contains(p)),
            None
        );
    }

    /// macOS: las carpetas de usuario se suman al final, sin duplicar las que
    /// ya traía el proceso.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_suma_carpetas_de_usuario_al_final() {
        let merged = merge_path_dirs(
            vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            vec![
                PathBuf::from("/bin"),
                PathBuf::from("/Users/x/.local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
            ],
        );
        assert_eq!(
            merged,
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/Users/x/.local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
            ]
        );
    }

    /// Una app GUI hereda el PATH mínimo: las carpetas de usuario tienen que
    /// estar para que `claude`, `codex` y compañía resuelvan.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_user_dirs_trae_local_bin_y_homebrew() {
        let dirs = macos_user_dirs();
        let texto: Vec<String> = dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert!(texto.iter().any(|d| d.ends_with(".local/bin")), "{texto:?}");
        assert!(texto.iter().any(|d| d == "/opt/homebrew/bin"), "{texto:?}");
        assert!(
            texto.iter().any(|d| d.ends_with(".opencode/bin")),
            "{texto:?}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn la_standalone_solo_aplica_a_opencode() {
        assert!(preferred_standalone("claude").is_none());
        assert!(preferred_standalone("codex").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_merged_path_var_no_queda_vacio() {
        let path = merged_path_var().expect("con HOME y PATH tiene que armar algo");
        let texto = path.to_string_lossy();
        assert!(texto.contains(".local/bin"), "{texto}");
        assert!(texto.contains("/opt/homebrew/bin"), "{texto}");
    }
}
