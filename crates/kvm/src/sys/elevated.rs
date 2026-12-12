//! El ayudante de administrador de Windows: para mover el mouse y escribir en ventanas
//! que corren como administrador (el Administrador de tareas, un instalador).
//!
//! Windows no deja que un proceso normal inyecte (`SendInput`) en una ventana de un
//! proceso elevado (UIPI): con una de ellas adelante, el mouse y el teclado del otro
//! equipo dejaban de responder. El ayudante es el mismo ejecutable, abierto con
//! [`ARG`] por una tarea programada «con los privilegios más altos»: se autoriza una
//! vez (el aviso de Windows al crear la tarea) y después se abre sin preguntar.
//!
//! La pill le pasa cada `INPUT` por un named pipe de esta sesión. El pipe solo deja
//! escribir al usuario (con etiqueta de integridad media, para que la pill normal
//! llegue), y cada lado comprueba que el otro es este mismo ejecutable. El ayudante
//! solo acepta eventos de mouse y teclado, y se cierra solo si pasa un minuto sin pill.
//!
//! Lo que ni así se puede: la pantalla segura (el aviso de UAC, Ctrl+Alt+Supr, la de
//! inicio de sesión). Esa solo la toca un servicio del sistema.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, WaitForSingleObject, INFINITE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_KEYBOARD, INPUT_MOUSE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// El argumento con que la tarea abre el ejecutable como ayudante.
pub const ARG: &str = "--ayudante-admin";

/// La tarea programada (en la carpeta «Atic» del Programador de tareas).
const TASK: &str = r"Atic\Ayudante de administrador";

/// Lo más que va en un mensaje: lo que manda `sys::windows` de una vez son 1 o 2.
const MAX_INPUTS: usize = 16;

/// Sin pill conectada por este rato, el ayudante se cierra.
const IDLE_EXIT: Duration = Duration::from_secs(60);

/// Cada cuánto se reintenta abrir el pipe o la tarea si no hay ayudante.
const RETRY_PIPE: Duration = Duration::from_secs(2);
const RETRY_TASK: Duration = Duration::from_secs(30);

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pipe_name() -> String {
    let mut session = 0u32;
    // SAFETY: `session` es un u32 válido.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    format!(r"\\.\pipe\atic-ayudante-admin-{session}")
}

/// La ruta completa del ejecutable del proceso `pid` (con `None`, este).
fn image_of(pid: u32) -> Option<PathBuf> {
    // SAFETY: el handle se cierra antes de volver; el búfer vive durante la llamada.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(process);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn same_exe(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn own_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

// ---------------------------------------------------------------- la pill

/// 0: no se sabe si la tarea existe, 1: no existe, 2: existe.
static TASK_STATE: AtomicU8 = AtomicU8::new(0);
/// Se está mirando la tarea o abriéndola (un hilo a la vez).
static TASK_BUSY: AtomicBool = AtomicBool::new(false);
static PIPE: Mutex<Option<Pipe>> = Mutex::new(None);
static LAST_PIPE_TRY: AtomicU64 = AtomicU64::new(0);
static LAST_TASK_RUN: AtomicU64 = AtomicU64::new(0);
static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

struct Pipe(HANDLE);
// SAFETY: un handle de archivo se puede usar desde cualquier hilo; el Mutex lo serializa.
unsafe impl Send for Pipe {}
impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: el handle es propio y se cierra una vez.
        unsafe { CloseHandle(self.0) };
    }
}

/// Manda `inputs` por el ayudante si van a una ventana de administrador. `false` si no
/// hace falta o no hay ayudante: entonces se inyecta aquí, como siempre.
pub(super) fn send(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() || inputs.len() > MAX_INPUTS || TASK_STATE.load(Ordering::Relaxed) == 1 {
        return false;
    }
    // Solo lo que Windows bloquearía (UIPI): con una ventana de administrador adelante o
    // bajo el cursor. El resto no cambia de camino.
    if !elevated_target() {
        return false;
    }
    let Ok(mut pipe) = PIPE.lock() else { return false };
    if pipe.is_none() {
        let now = now_ms();
        if now.saturating_sub(LAST_PIPE_TRY.load(Ordering::Relaxed)) < RETRY_PIPE.as_millis() as u64 {
            return false;
        }
        LAST_PIPE_TRY.store(now, Ordering::Relaxed);
        *pipe = connect();
        if pipe.is_none() {
            wake_helper();
            return false;
        }
    }
    let bytes = std::mem::size_of_val(inputs);
    let mut written = 0u32;
    // SAFETY: `inputs` vive durante la llamada y `bytes` es su largo.
    let ok = unsafe {
        WriteFile(pipe.as_ref().unwrap().0, inputs.as_ptr().cast(), bytes as u32, &mut written, std::ptr::null_mut())
    } != 0;
    if !ok || written as usize != bytes {
        // El ayudante se cerró: este evento va por aquí y el siguiente reintenta.
        *pipe = None;
        return false;
    }
    true
}

/// La ventana de adelante o la que está bajo el cursor es de un proceso elevado.
fn elevated_target() -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint};
    // SAFETY: sin precondiciones; `point` y `pid` son válidos.
    let pids = unsafe {
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        [GetForegroundWindow(), WindowFromPoint(point)].map(|hwnd| {
            let mut pid = 0u32;
            if !hwnd.is_null() {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            pid
        })
    };
    pids.iter().any(|&pid| pid != 0 && pid_elevated(pid))
}

/// Lo que se sabe de cada proceso (pid, elevado, cuándo), para no abrirlo en cada movimiento.
static SEEN: Mutex<Vec<(u32, bool, u64)>> = Mutex::new(Vec::new());

fn pid_elevated(pid: u32) -> bool {
    let now = now_ms();
    let Ok(mut seen) = SEEN.lock() else { return false };
    if let Some(&(_, elevated, _)) = seen.iter().find(|(p, _, at)| *p == pid && now.saturating_sub(*at) < 2_000) {
        return elevated;
    }
    let elevated = process_elevated(pid);
    seen.retain(|(p, _, at)| *p != pid && now.saturating_sub(*at) < 2_000);
    seen.push((pid, elevated, now));
    elevated
}

/// Un proceso sin elevar deja leer su token; uno elevado (o del sistema), no: el acceso
/// denegado cuenta como elevado.
fn process_elevated(pid: u32) -> bool {
    // SAFETY: los handles se cierran; la estructura es del tamaño que se pasa.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return true;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            CloseHandle(process);
            return true;
        }
        let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut info as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        CloseHandle(process);
        ok && info.TokenIsElevated != 0
    }
}

fn connect() -> Option<Pipe> {
    let name = wide(&pipe_name());
    // SAFETY: `name` termina en 0 y vive durante la llamada.
    let handle = unsafe {
        CreateFileW(name.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let pipe = Pipe(handle);
    // Del otro lado tiene que estar este mismo ejecutable (nadie más recibe lo que se escribe).
    let mut server = 0u32;
    // SAFETY: `server` es un u32 válido.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe.0, &mut server) } != 0;
    let theirs = ok.then(|| image_of(server)).flatten();
    match (theirs, own_exe()) {
        (Some(theirs), Some(mine)) if same_exe(&theirs, &mine) => {
            tracing::info!("computadores: con el ayudante de administrador");
            Some(pipe)
        }
        (theirs, _) => {
            tracing::warn!(?theirs, "computadores: el pipe del ayudante es de otro ejecutable; no se usa");
            None
        }
    }
}

/// Sin pipe: si la tarea existe, la abre (a lo más cada `RETRY_TASK`), en otro hilo.
fn wake_helper() {
    let now = now_ms();
    if now.saturating_sub(LAST_TASK_RUN.load(Ordering::Relaxed)) < RETRY_TASK.as_millis() as u64 {
        return;
    }
    if TASK_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    LAST_TASK_RUN.store(now, Ordering::Relaxed);
    std::thread::spawn(|| {
        let installed = installed();
        TASK_STATE.store(if installed { 2 } else { 1 }, Ordering::Relaxed);
        if installed {
            run_task();
        }
        TASK_BUSY.store(false, Ordering::SeqCst);
    });
}

fn schtasks(args: &[&str]) -> Option<std::process::Output> {
    std::process::Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).output().ok()
}

fn run_task() {
    if !schtasks(&["/Run", "/TN", TASK]).is_some_and(|o| o.status.success()) {
        tracing::warn!("computadores: no se pudo abrir el ayudante de administrador");
    }
}

/// La tarea existe y abre este ejecutable. Lento (lanza `schtasks`): no va en un cuadro.
pub fn installed() -> bool {
    let Some(out) = schtasks(&["/Query", "/TN", TASK, "/XML"]) else { return false };
    if !out.status.success() {
        return false;
    }
    // `schtasks /XML` escribe en UTF-16 o en la página de códigos según la versión.
    let xml = if out.stdout.len() >= 2 && out.stdout[1] == 0 {
        let units: Vec<u16> = out.stdout.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    own_exe().is_some_and(|exe| xml.to_lowercase().contains(&xml_escape(&exe.to_string_lossy()).to_lowercase()))
}

/// El ayudante está conectado ahora.
pub fn connected() -> bool {
    PIPE.lock().is_ok_and(|pipe| pipe.is_some())
}

/// Crea (o apunta a este ejecutable) la tarea del ayudante y lo abre. Muestra el aviso
/// de administrador de Windows y espera a que se conteste: no va en el hilo de la UI.
pub fn install() -> Result<()> {
    let exe = own_exe().context("sin ruta del ejecutable")?;
    let sid = user_sid().context("sin el usuario actual")?;
    let xml = task_xml(&exe.to_string_lossy(), &sid);
    let file = std::env::temp_dir().join("atic-ayudante-admin.xml");
    // UTF-16 con BOM, como lo pide la declaración del XML.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&file, bytes).context("no se pudo escribir la tarea")?;
    let args = format!("/Create /TN \"{TASK}\" /XML \"{}\" /F", file.display());
    let result = run_elevated("schtasks.exe", &args);
    let _ = std::fs::remove_file(&file);
    result?;
    TASK_STATE.store(2, Ordering::Relaxed);
    LAST_TASK_RUN.store(now_ms(), Ordering::Relaxed);
    LAST_PIPE_TRY.store(0, Ordering::Relaxed);
    run_task();
    Ok(())
}

/// Borra la tarea (otra vez con el aviso de administrador). El ayudante abierto se
/// cierra solo al soltarlo.
pub fn uninstall() -> Result<()> {
    run_elevated("schtasks.exe", &format!("/Delete /TN \"{TASK}\" /F"))?;
    TASK_STATE.store(1, Ordering::Relaxed);
    if let Ok(mut pipe) = PIPE.lock() {
        *pipe = None;
    }
    Ok(())
}

/// Abre `file` como administrador (con el aviso de Windows) y espera a que termine.
fn run_elevated(file: &str, args: &str) -> Result<()> {
    let verb = wide("runas");
    let file = wide(file);
    let params = wide(args);
    // SAFETY: las cadenas viven durante la llamada; el handle del proceso se cierra al final.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE as i32;
        if ShellExecuteExW(&mut info) == 0 {
            // ERROR_CANCELLED: se dijo que no en el aviso.
            if GetLastError() == 1223 {
                bail!("se canceló el permiso de administrador");
            }
            bail!("no se pudo pedir el permiso de administrador ({})", GetLastError());
        }
        if info.hProcess.is_null() {
            bail!("no se pudo seguir al proceso de administrador");
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        if code != 0 {
            bail!("schtasks terminó con {code}");
        }
    }
    Ok(())
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// La tarea: sin disparadores (se abre a pedido), con los privilegios más altos del
/// usuario, en su sesión, también con batería y sin límite de tiempo.
fn task_xml(exe: &str, sid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Deja que Atic mueva el mouse y escriba en ventanas de administrador cuando lo usas desde otro computador.</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>
      <Arguments>{ARG}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        xml_escape(exe),
    )
}

/// El SID del usuario de este proceso, como texto (`S-1-5-21-…`).
fn user_sid() -> Option<String> {
    // SAFETY: el token se cierra; el búfer vive mientras se lee y el texto se libera con LocalFree.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return None;
        }
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        Some(sid)
    }
}

fn elevated() -> bool {
    // SAFETY: el token se cierra; la estructura es del tamaño que se pasa.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut info as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        ok && info.TokenIsElevated != 0
    }
}

// ---------------------------------------------------------------- el ayudante

static CLIENT: AtomicBool = AtomicBool::new(false);
static LAST_CLIENT: AtomicU64 = AtomicU64::new(0);

/// El ayudante: atiende a la pill hasta que pasa `IDLE_EXIT` sin ella. No vuelve.
pub fn serve() -> ! {
    // La pill de desarrollo es un programa de consola: la tarea le abriría una ventana
    // negra que queda abierta todo el rato. El ayudante no escribe nada: se suelta.
    // SAFETY: sin precondiciones; sin consola no hace nada.
    unsafe { windows_sys::Win32::System::Console::FreeConsole() };
    // Como la pill (`sys::windows::prepare`): las coordenadas son píxeles de verdad.
    // SAFETY: sin precondiciones.
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
    };
    if !elevated() {
        // Sin elevar no sirve de nada (abierto a mano con el argumento).
        std::process::exit(2);
    }
    let Some(mine) = own_exe() else { std::process::exit(3) };
    let Some(sid) = user_sid() else { std::process::exit(4) };
    // Solo el usuario (y el sistema y los administradores); la etiqueta de integridad
    // media deja escribir a la pill sin elevar.
    let sddl = wide(&format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})S:(ML;;NW;;;ME)"));
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl` termina en 0; el descriptor vive hasta que termina el proceso.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut())
    } == 0
    {
        std::process::exit(5);
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = wide(&pipe_name());
    let size = (MAX_INPUTS * std::mem::size_of::<INPUT>()) as u32;
    // SAFETY: `name` y `attributes` viven durante la llamada.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            size,
            0,
            &attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        // Ya hay un ayudante en esta sesión.
        std::process::exit(0);
    }

    LAST_CLIENT.store(now_ms(), Ordering::Relaxed);
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        let idle = now_ms().saturating_sub(LAST_CLIENT.load(Ordering::Relaxed));
        if !CLIENT.load(Ordering::Relaxed) && idle > IDLE_EXIT.as_millis() as u64 {
            std::process::exit(0);
        }
    });

    let mut buf = vec![0u8; size as usize];
    loop {
        // SAFETY: `pipe` es válido; sin OVERLAPPED, espera a que alguien se conecte.
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if connected && client_is(&mine, pipe) {
            CLIENT.store(true, Ordering::Relaxed);
            loop {
                let mut read = 0u32;
                // SAFETY: `buf` vive durante la llamada y su largo es el que se pasa.
                let ok = unsafe { ReadFile(pipe, buf.as_mut_ptr().cast(), size, &mut read, std::ptr::null_mut()) } != 0;
                if !ok {
                    break;
                }
                inject(&buf[..read as usize]);
            }
            CLIENT.store(false, Ordering::Relaxed);
            LAST_CLIENT.store(now_ms(), Ordering::Relaxed);
        }
        // SAFETY: `pipe` es válido.
        unsafe { DisconnectNamedPipe(pipe) };
    }
}

/// El que se conectó es este mismo ejecutable.
fn client_is(mine: &Path, pipe: HANDLE) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` es un u32 válido.
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 {
        return false;
    }
    image_of(pid).is_some_and(|theirs| same_exe(&theirs, mine))
}

/// Inyecta un mensaje de la pill: un arreglo de `INPUT` de mouse o teclado, nada más.
fn inject(bytes: &[u8]) {
    let size = std::mem::size_of::<INPUT>();
    if bytes.is_empty() || bytes.len() % size != 0 || bytes.len() / size > MAX_INPUTS {
        return;
    }
    let inputs: Vec<INPUT> = bytes
        .chunks_exact(size)
        // SAFETY: `INPUT` es POD de `size` bytes; se lee sin alinear.
        .map(|chunk| unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const INPUT) })
        .collect();
    if inputs.iter().any(|input| input.r#type != INPUT_MOUSE && input.r#type != INPUT_KEYBOARD) {
        return;
    }
    // SAFETY: `inputs` vive durante la llamada y su largo es el que se pasa.
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size as i32) };
}
