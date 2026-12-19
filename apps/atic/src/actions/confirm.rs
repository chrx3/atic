//! La pregunta al usuario antes de correr una acción `sensitive`.
//!
//! Las acciones corren en el hilo de la conexión del hub y la pregunta se muestra en el
//! hilo principal: la conexión espera la respuesta hasta `TIMEOUT` (los hosts MCP cortan
//! a los 60 s). Si nadie contesta, la acción se niega y el aviso se cierra solo.
//!
//! - **macOS:** el `NSAlert` nativo de `platform::popup_menu::confirm_blocking`, con la app
//!   al frente.
//! - **Windows:** un `MessageBoxW` de Sí/No (con «No» por defecto) abierto desde un hilo
//!   aparte: el cuadro de mensajes lleva su propio bucle y no necesita el de la interfaz.
//!   Al vencer el plazo se cierra mandándole «No».
//! - **Otros:** no hay dónde preguntar, así que se niega.
//!
//! Solo se muestra un aviso a la vez: los pedidos que lleguen en paralelo esperan su turno
//! dentro del mismo plazo.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{Action, Requester};

/// Lo que se espera la respuesta del usuario.
pub(super) const TIMEOUT: Duration = Duration::from_secs(45);

const DENIED: &str = "El usuario no permitió esta acción.";
const NO_ANSWER: &str = "El usuario no contestó a tiempo (45 s): la acción se negó. Puedes volver a pedirla.";

/// Un aviso a la vez.
static ASKING: Mutex<()> = Mutex::new(());

/// Pregunta si se permite `action` a `who`. `Err` con el motivo (que lee el agente) si no.
pub(super) fn ask(action: &Action, who: &Requester) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    // Si ya hay un aviso abierto, se espera a que se conteste, sin pasar del plazo total.
    let _turn = loop {
        match ASKING.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(std::sync::TryLockError::WouldBlock) => return Err(NO_ANSWER.to_string()),
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    // Sin tiempo para contestar no se muestra nada: un aviso que nadie espera quedaría abierto.
    if remaining < Duration::from_secs(2) {
        return Err(NO_ANSWER.to_string());
    }
    let title = crate::i18n::tf("pill.actions.confirmTitle", &[("who", &who.display()), ("action", &action.title)]);
    let detail = crate::i18n::tf("pill.actions.confirmDetail", &[("detail", &action.description), ("seconds", &TIMEOUT.as_secs())]);
    let allow = crate::i18n::t("pill.actions.confirmAllow");
    tracing::info!(action = action.id, who = %who.label(), "acciones: se le pregunta al usuario");
    match show(&title, &detail, allow, remaining) {
        Some(true) => Ok(()),
        Some(false) => Err(DENIED.to_string()),
        None => Err(NO_ANSWER.to_string()),
    }
}

/// Muestra la pregunta y espera: `Some(true)` si la permitió. `None` si nadie contestó a tiempo.
#[cfg(target_os = "macos")]
fn show(title: &str, detail: &str, allow: &str, timeout: Duration) -> Option<bool> {
    crate::platform::popup_menu::confirm_blocking(title, detail, allow, crate::theme::is_light(), timeout)
}

#[cfg(windows)]
fn show(title: &str, detail: &str, _allow: &str, timeout: Duration) -> Option<bool> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, MessageBoxW, PostMessageW};

    // `MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST`.
    const STYLE: u32 = 0x4 | 0x30 | 0x100 | 0x1_0000 | 0x4_0000;
    const WM_COMMAND: u32 = 0x0111;
    const IDYES: i32 = 6;
    const IDNO: usize = 7;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    // `MessageBoxW` no deja elegir el texto de los botones (dice Sí y No en el idioma del
    // sistema): la pregunta ya es «¿Permitir…?». El título lleva un número para poder
    // encontrar la ventana y cerrarla si vence el plazo.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let caption = format!("Atic [{}]", NEXT.fetch_add(1, Ordering::Relaxed));
    let body = format!("{title}\n\n{detail}");
    let (tx, rx) = std::sync::mpsc::channel();
    let (caption_wide, body_wide) = (wide(&caption), wide(&body));
    let shown = std::thread::Builder::new().name("action-confirm".into()).spawn(move || {
        // SAFETY: los dos textos terminan en cero y viven hasta que vuelve la llamada.
        let answer = unsafe { MessageBoxW(std::ptr::null_mut(), body_wide.as_ptr(), caption_wide.as_ptr(), STYLE) };
        let _ = tx.send(answer == IDYES);
    });
    if shown.is_err() {
        return Some(false);
    }
    match rx.recv_timeout(timeout) {
        Ok(confirmed) => Some(confirmed),
        Err(_) => {
            // Le manda «No» a la ventana para que no quede una pregunta que ya no vale.
            let caption_wide = wide(&caption);
            // SAFETY: el título termina en cero; si la ventana ya se cerró, no se encuentra.
            unsafe {
                let window = FindWindowW(std::ptr::null(), caption_wide.as_ptr());
                if !window.is_null() {
                    PostMessageW(window, WM_COMMAND, IDNO, 0);
                }
            }
            None
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn show(_title: &str, _detail: &str, _allow: &str, _timeout: Duration) -> Option<bool> {
    Some(false)
}
