//! Los atajos globales de las herramientas: los de `config.json`.
//!
//! Mientras la app de Atic los tenga (está abierta y la pill no es la nativa,
//! ver `dictation::Watch`), aquí solo queda Ctrl+Shift+Space para el lanzador,
//! que no choca con los de ella. Con la pill nativa, Atic ya no los registra y
//! los toma la pill.
//!
//! Van en un hilo propio con `RegisterHotKey`: recibir el `WM_HOTKEY` le da al
//! proceso permiso para tomar el foco, que el lanzador necesita para recibir lo
//! que se escribe. El dictado y la rueda no pasan por aquí: se mantienen
//! apretados y `RegisterHotKey` no avisa al soltar (`dictation.rs` los sondea).
//! Lo mismo para mantener el de Capturas: tras el aviso de siempre se mira si
//! sigue apretado y, pasado `HOLD`, llega `CaptureHold` (grabar la pantalla).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use crate::dictation::{Shortcut, Watch, VK_XBUTTON1, VK_XBUTTON2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Clipboard,
    Snippets,
    Capture,
    /// El atajo de Capturas sigue apretado: la mira pasa a grabar.
    CaptureHold,
    Board,
    Color,
    Flip,
    Launcher,
    Agents,
    /// Abrir Atic Code, la ventana de agentes.
    Code,
    Record,
    /// Detener y guardar la grabación de pantalla en curso.
    StopRecording,
    Summon,
}

/// Mantener el atajo de Capturas para grabar la pantalla. Apagado: el
/// usuario lo dejó para retomarlo otro día (ver `docs/PROGRESO_GPUI.md`).
const HOLD_TO_RECORD: bool = false;

/// Grabando un atajo en Ajustes: sueltos los registrados y sin sondear.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Suelta (o vuelve a tomar) todos los atajos, para grabar uno nuevo.
pub fn set_paused(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

/// También siempre en la pill de desarrollo (`dev`): los atajos son de la
/// otra.
pub fn paused() -> bool {
    PAUSED.load(Ordering::Relaxed) || crate::dev::on()
}

/// El del lanzador mientras Atic tiene los atajos.
const FALLBACK_LAUNCHER: &str = "Ctrl+Shift+Space";

const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;

/// Un atajo como lo pide `RegisterHotKey`: modificadores y una tecla.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Chord {
    mods: u32,
    key: u32,
}

/// `Alt+V`, `CmdOrCtrl+Shift+4`… Lo que no es una sola tecla con
/// modificadores (los botones del mouse, dos teclas) no se puede registrar.
fn chord(text: &str) -> Option<Chord> {
    let mut mods = 0;
    let mut key = None;
    for vk in Shortcut::parse(text)?.keys {
        match vk {
            0x12 => mods |= MOD_ALT,
            0x11 => mods |= MOD_CONTROL,
            0x10 => mods |= MOD_SHIFT,
            0x5B => mods |= MOD_WIN,
            // `RegisterHotKey` no sabe de botones del mouse (`mouse_button`).
            VK_XBUTTON1 | VK_XBUTTON2 => return None,
            other => {
                if key.replace(other as u32).is_some() {
                    return None;
                }
            }
        }
    }
    Some(Chord { mods, key: key? })
}

/// `MouseX1` o `MouseX2` solo, sin teclas: su tecla virtual.
fn mouse_button(text: &str) -> Option<i32> {
    match Shortcut::parse(text)?.keys.as_slice() {
        [vk @ (VK_XBUTTON1 | VK_XBUTTON2)] => Some(*vk),
        _ => None,
    }
}

fn shortcuts(cfg: &atic_core::Config) -> [(Action, &String); 12] {
    [
        (Action::Clipboard, &cfg.clipboard_shortcut),
        (Action::Snippets, &cfg.snippets_shortcut),
        (Action::Capture, &cfg.screenshot_shortcut),
        (Action::Board, &cfg.board_shortcut),
        (Action::Color, &cfg.color_shortcut),
        (Action::Flip, &cfg.window_flip_shortcut),
        (Action::Launcher, &cfg.launcher_shortcut),
        (Action::Agents, &cfg.agents_shortcut),
        (Action::Code, &cfg.code_shortcut),
        (Action::Record, &cfg.global_shortcut),
        (Action::StopRecording, &cfg.stop_recording_shortcut),
        (Action::Summon, &cfg.summon_pill_shortcut),
    ]
}

/// Las teclas del atajo de Capturas que hay que mantener: la principal (o el
/// botón del mouse), no los modificadores, que se sueltan sin querer.
fn capture_hold_keys(cfg: &atic_core::Config) -> Vec<i32> {
    Shortcut::parse(&cfg.screenshot_shortcut)
        .map(|shortcut| {
            shortcut
                .keys
                .into_iter()
                .filter(|vk| !matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B))
                .collect()
        })
        .unwrap_or_default()
}

fn wanted(cfg: &atic_core::Config) -> Vec<(Action, Chord)> {
    shortcuts(cfg)
        .into_iter()
        .filter_map(|(action, text)| chord(text).map(|chord| (action, chord)))
        .collect()
}

/// Las herramientas atadas a un botón lateral del mouse. No se registran: se
/// mira el botón en cada vuelta, como el atajo del dictado.
fn wanted_mouse(cfg: &atic_core::Config) -> Vec<(Action, i32)> {
    shortcuts(cfg)
        .into_iter()
        .filter_map(|(action, text)| mouse_button(text).map(|vk| (action, vk)))
        .collect()
}

#[cfg(windows)]
pub fn spawn(watch: Watch) -> Receiver<Action> {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY};

    /// Cada cuánto se relee la config: un atajo cambiado en Ajustes, o Atic
    /// que se abrió o se cerró.
    const RECHECK: Duration = Duration::from_secs(3);
    /// Cada cuánto se miran los mensajes: un atajo no necesita más.
    const POLL: Duration = Duration::from_millis(25);
    /// Cuánto hay que mantener el atajo de Capturas para grabar.
    const HOLD: Duration = Duration::from_millis(400);

    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("atajos".into()).spawn(move || {
        // `ok[i]`: si el registro con id `i + 1` resultó.
        let mut current: Vec<(Action, Chord)> = Vec::new();
        let mut ok: Vec<bool> = Vec::new();
        let mut checked: Option<Instant> = None;
        // Los botones del mouse y si estaban apretados en la vuelta anterior.
        let mut mouse: Vec<(Action, i32, bool)> = Vec::new();
        let mut hold_keys: Vec<i32> = Vec::new();
        // Desde cuándo está apretado el atajo de Capturas, tras dispararse.
        let mut held_since: Option<Instant> = None;
        loop {
            if paused() {
                for id in 1..=current.len() {
                    unsafe {
                        let _ = UnregisterHotKey(None, id as i32);
                    }
                }
                current.clear();
                ok.clear();
                mouse.clear();
                held_since = None;
                // Al volver se revisa en el acto: puede haber un atajo nuevo.
                checked = None;
                std::thread::sleep(POLL);
                continue;
            }
            // Hasta la primera revisión no se sabe si Atic los tiene: registrar
            // antes fallaría con los suyos.
            if watch.checked() && checked.is_none_or(|at| at.elapsed() >= RECHECK) {
                checked = Some(Instant::now());
                let cfg = (!watch.atic_owns_shortcuts())
                    .then(|| atic_core::AppDirs::new().ok())
                    .flatten()
                    .map(|dirs| atic_core::Config::load(&dirs.config_path()));
                let next = match &cfg {
                    Some(cfg) => wanted(cfg),
                    None => chord(FALLBACK_LAUNCHER).map(|c| vec![(Action::Launcher, c)]).unwrap_or_default(),
                };
                let next_mouse = cfg.as_ref().map(wanted_mouse).unwrap_or_default();
                hold_keys = cfg.as_ref().map(capture_hold_keys).unwrap_or_default();
                if next_mouse.len() != mouse.len()
                    || next_mouse.iter().zip(&mouse).any(|(a, b)| (a.0, a.1) != (b.0, b.1))
                {
                    mouse = next_mouse.into_iter().map(|(action, vk)| (action, vk, true)).collect();
                }
                // Un atajo que otra app tenía puede haber quedado libre (Atic
                // que se reinicia sin los suyos): se reintenta.
                if next != current || ok.contains(&false) {
                    for id in 1..=current.len() {
                        unsafe {
                            let _ = UnregisterHotKey(None, id as i32);
                        }
                    }
                    ok = next
                        .iter()
                        .enumerate()
                        .map(|(i, (action, chord))| {
                            let mods = HOT_KEY_MODIFIERS(chord.mods) | MOD_NOREPEAT;
                            let result = unsafe { RegisterHotKey(None, i as i32 + 1, mods, chord.key) };
                            if let Err(error) = &result {
                                if next != current {
                                    eprintln!("[atajos] no se pudo registrar {action:?} (¿lo usa otra app?): {error}");
                                }
                            }
                            result.is_ok()
                        })
                        .collect();
                    if next != current {
                        let names: Vec<_> = next.iter().map(|(action, _)| format!("{action:?}")).collect();
                        println!("[atajos] {}", names.join(", "));
                    }
                    current = next;
                }
            }
            // Un botón del mouse cuenta al bajar. Empieza como «apretado» para
            // no disparar con el botón ya abajo al cambiar la config.
            for (action, vk, was_down) in mouse.iter_mut() {
                let down = unsafe { GetAsyncKeyState(*vk) } < 0;
                if down && !*was_down {
                    if tx.send(*action).is_err() {
                        return;
                    }
                    if *action == Action::Capture {
                        held_since = Some(Instant::now());
                    }
                }
                *was_down = down;
            }
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }.as_bool() {
                let Some((action, _)) = current.get(msg.wParam.0.wrapping_sub(1)) else {
                    continue;
                };
                if tx.send(*action).is_err() {
                    return;
                }
                if *action == Action::Capture {
                    held_since = Some(Instant::now());
                }
            }
            if let Some(since) = held_since.filter(|_| HOLD_TO_RECORD) {
                let held = !hold_keys.is_empty()
                    && hold_keys.iter().all(|vk| unsafe { GetAsyncKeyState(*vk) } < 0);
                if !held {
                    held_since = None;
                } else if since.elapsed() >= HOLD {
                    held_since = None;
                    if tx.send(Action::CaptureHold).is_err() {
                        return;
                    }
                }
            }
            std::thread::sleep(POLL);
        }
    });
    if let Err(error) = spawned {
        eprintln!("[atajos] no se pudo arrancar el hilo: {error}");
    }
    rx
}

/// macOS: los mismos atajos con Carbon (`super::carbon`), registrados en el
/// hilo principal. Los botones del mouse se sondean igual que en Windows.
#[cfg(target_os = "macos")]
pub fn spawn(watch: Watch) -> Receiver<Action> {
    use std::time::{Duration, Instant};

    use super::{carbon, keys, main_thread};

    const RECHECK: Duration = Duration::from_secs(3);
    const POLL: Duration = Duration::from_millis(25);
    const IDLE: Duration = Duration::from_millis(250);

    /// De los modificadores de `RegisterHotKey` a los de Carbon.
    fn carbon_mods(mods: u32) -> u32 {
        let mut out = 0;
        if mods & MOD_ALT != 0 {
            out |= carbon::OPTION;
        }
        if mods & MOD_CONTROL != 0 {
            out |= carbon::CONTROL;
        }
        if mods & MOD_SHIFT != 0 {
            out |= carbon::SHIFT;
        }
        if mods & MOD_WIN != 0 {
            out |= carbon::CMD;
        }
        out
    }

    let (tx, rx) = std::sync::mpsc::channel::<Action>();
    let spawned = std::thread::Builder::new().name("atajos".into()).spawn(move || {
        // `None`: el dictado o la rueda. Se registran solo para que macOS se trague
        // la tecla (si no, al mantener ⌘⇧X la app de adelante recibe «XXXX»); si
        // están apretados lo sigue mirando `dictation.rs`.
        let mut current: Vec<(Option<Action>, Chord)> = Vec::new();
        let mut failed = false;
        let mut checked: Option<Instant> = None;
        let mut mouse: Vec<(Action, i32, bool)> = Vec::new();
        loop {
            if paused() {
                if !current.is_empty() {
                    main_thread::run(carbon::unregister_all);
                    current.clear();
                }
                mouse.clear();
                checked = None;
                std::thread::sleep(POLL);
                continue;
            }
            if watch.checked() && checked.is_none_or(|at| at.elapsed() >= RECHECK) {
                checked = Some(Instant::now());
                let cfg = (!watch.atic_owns_shortcuts())
                    .then(|| atic_core::AppDirs::new().ok())
                    .flatten()
                    .map(|dirs| atic_core::Config::load(&dirs.config_path()));
                let next: Vec<(Option<Action>, Chord)> = match &cfg {
                    Some(cfg) => {
                        let mut next: Vec<(Option<Action>, Chord)> =
                            wanted(cfg).into_iter().map(|(action, chord)| (Some(action), chord)).collect();
                        for held in [&cfg.dictation_shortcut, &cfg.pill_radial_shortcut] {
                            if let Some(chord) = chord(held).filter(|c| !next.iter().any(|(_, other)| other == c)) {
                                next.push((None, chord));
                            }
                        }
                        next
                    }
                    None => chord(FALLBACK_LAUNCHER).map(|c| vec![(Some(Action::Launcher), c)]).unwrap_or_default(),
                };
                let next_mouse = cfg.as_ref().map(wanted_mouse).unwrap_or_default();
                if next_mouse.len() != mouse.len()
                    || next_mouse.iter().zip(&mouse).any(|(a, b)| (a.0, a.1) != (b.0, b.1))
                {
                    mouse = next_mouse.into_iter().map(|(action, vk)| (action, vk, true)).collect();
                }
                if next != current || failed {
                    let list = next.clone();
                    let sender = tx.clone();
                    let changed = next != current;
                    let result = main_thread::sync(move || {
                        carbon::unregister_all();
                        let mut all_ok = true;
                        for (action, chord) in list {
                            let Some(key) = keys::keycode(chord.key as i32) else {
                                all_ok = false;
                                continue;
                            };
                            let sender = sender.clone();
                            let registered = carbon::register(key, carbon_mods(chord.mods), move |pressed| {
                                if let (true, Some(action)) = (pressed, action) {
                                    let _ = sender.send(action);
                                }
                            });
                            if let Err(error) = registered {
                                all_ok = false;
                                if changed {
                                    eprintln!("[atajos] no se pudo registrar {action:?}: {error}");
                                }
                            }
                        }
                        all_ok
                    });
                    failed = result != Some(true);
                    if changed {
                        let names: Vec<_> = next
                            .iter()
                            .map(|(action, _)| action.map_or_else(|| "Mantener".to_string(), |a| format!("{a:?}")))
                            .collect();
                        println!("[atajos] {}", names.join(", "));
                    }
                    current = next;
                }
            }
            for (action, vk, was_down) in mouse.iter_mut() {
                let down = keys::vk_down(*vk);
                if down && !*was_down && tx.send(*action).is_err() {
                    return;
                }
                *was_down = down;
            }
            // Los atajos de teclado los avisa Carbon; el sondeo rápido solo hace falta
            // para los botones del mouse.
            std::thread::sleep(if mouse.is_empty() { IDLE } else { POLL });
        }
    });
    if let Err(error) = spawned {
        eprintln!("[atajos] no se pudo arrancar el hilo: {error}");
    }
    rx
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn spawn(_watch: Watch) -> Receiver<Action> {
    std::sync::mpsc::channel().1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_como_los_escribe_atic() {
        assert_eq!(chord("Alt+V"), Some(Chord { mods: MOD_ALT, key: 'V' as u32 }));
        // En macOS «CmdOrCtrl» es Comando.
        let cmd_or_ctrl = if cfg!(target_os = "macos") { MOD_WIN } else { MOD_CONTROL };
        assert_eq!(
            chord("CmdOrCtrl+Shift+4"),
            Some(Chord { mods: cmd_or_ctrl | MOD_SHIFT, key: '4' as u32 })
        );
        assert_eq!(chord("CmdOrCtrl+Space"), Some(Chord { mods: cmd_or_ctrl, key: 0x20 }));
        assert_eq!(chord("Ctrl+F9"), Some(Chord { mods: MOD_CONTROL, key: 0x78 }));
    }

    #[test]
    fn lo_que_no_se_puede_registrar_se_salta() {
        assert_eq!(chord("Ctrl+Shift"), None);
        assert_eq!(chord("Ctrl+A+B"), None);
        assert_eq!(chord("Mouse4"), None);
        assert_eq!(chord(""), None);
    }

    #[test]
    fn los_botones_del_mouse_van_aparte() {
        assert_eq!(chord("MouseX1"), None);
        assert_eq!(mouse_button("MouseX1"), Some(VK_XBUTTON1));
        assert_eq!(mouse_button("MouseX2"), Some(VK_XBUTTON2));
        assert_eq!(mouse_button("Ctrl+MouseX1"), None);
        let mut cfg = atic_core::Config::default();
        cfg.screenshot_shortcut = "MouseX2".into();
        assert_eq!(wanted_mouse(&cfg), vec![(Action::Capture, VK_XBUTTON2)]);
        assert!(!wanted(&cfg).iter().any(|(action, _)| *action == Action::Capture));
    }

    #[test]
    fn mantener_capturas_mira_la_tecla_principal() {
        let mut cfg = atic_core::Config::default();
        cfg.screenshot_shortcut = "CmdOrCtrl+Shift+4".into();
        assert_eq!(capture_hold_keys(&cfg), vec!['4' as i32]);
        cfg.screenshot_shortcut = "MouseX2".into();
        assert_eq!(capture_hold_keys(&cfg), vec![VK_XBUTTON2]);
    }

    #[test]
    fn los_atajos_salen_de_la_config() {
        let mut cfg = atic_core::Config::default();
        cfg.clipboard_shortcut = "Alt+V".into();
        cfg.color_shortcut = "Mouse5".into();
        let actions: Vec<_> = wanted(&cfg).into_iter().map(|(action, _)| action).collect();
        assert!(actions.contains(&Action::Clipboard));
        assert!(!actions.contains(&Action::Color));
    }
}
