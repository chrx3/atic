//! Lo que se ve en pantalla mientras se usa el mouse y el teclado de otro equipo
//! (Computadores): las teclas de un atajo y lo que el sistema no deja hacer.
//!
//! - **Las teclas:** con Ctrl, Alt u Option, o Windows o ⌘ apretada, una cápsula abajo al
//!   centro muestra el atajo con los nombres de este equipo y, debajo de cada modificador,
//!   cuál es en el teclado del otro. Entre un Mac y un PC, Ctrl y ⌘ se cambian
//!   (`atic_kvm::keys::swap_ctrl_meta`): la ⌘ del Mac llega como Ctrl y su ⌃ Control como
//!   Windows, y así se sabe qué se está apretando. El atajo queda un rato después de soltarlo.
//! - **Lo que Windows no deja:** con una ventana de administrador adelante, Windows no deja
//!   que otro programa mueva el mouse ni escriba (UIPI), y la pantalla segura del aviso de
//!   permisos de administrador no la toca nadie. El aviso sale en el equipo que lo controla
//!   (`computers::blocked`), porque la pantalla segura tapa todo en el otro.
//!
//! Vive en una ventana `PopUp` transparente, con los clics pasantes y sin foco
//! (`cross_overlay::open_popup`), abierta solo mientras haga falta: mientras otro equipo
//! controla este o hay un aviso. Mira el estado cada 40 ms y solo se redibuja si cambia.

use std::time::{Duration, Instant};

use atic_kvm::hud::Held;
use atic_kvm::proto::{Blocked, Os};
use gpui::{div, prelude::*, px, rgba, App, Context, FontWeight, SharedString, Window, WindowHandle};

use crate::computers;
use crate::cross_overlay::{open_popup, scale_at, screens, Area};
use crate::i18n::{t, tf};

/// El tamaño de la ventana (lógico) y su distancia al borde de abajo.
const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 260.0;
const BOTTOM: f32 = 64.0;
/// Cada cuánto se mira el estado.
const POLL: Duration = Duration::from_millis(40);
/// Cuánto queda el atajo en pantalla después de soltarlo.
const LINGER: Duration = Duration::from_millis(1200);

/// Una tecla como se muestra: su nombre aquí y, si es otra, cuál es en el teclado del otro.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cap {
    main: String,
    hint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Model {
    caps: Vec<Cap>,
    notice: Option<String>,
}

pub struct KeyHud {
    /// Las teclas del atajo en curso (se suman mientras hay un modificador abajo).
    combo: Vec<Held>,
    /// Hasta cuándo queda el atajo ya soltado.
    linger_until: Option<Instant>,
    model: Model,
}

impl KeyHud {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |hud, cx| loop {
            cx.background_executor().timer(POLL).await;
            let alive = hud.update(cx, |hud: &mut KeyHud, cx| hud.poll(cx));
            if alive.is_err() {
                break;
            }
        })
        .detach();
        Self { combo: Vec::new(), linger_until: None, model: Model::default() }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let snapshot = atic_kvm::hud::snapshot();
        let now = Instant::now();
        let command = snapshot.keys.iter().any(|held| is_command(held.local));
        if command {
            // Un atajo nuevo mientras el anterior todavía se veía: parte de cero.
            if self.linger_until.take().is_some() {
                self.combo.clear();
            }
            for held in &snapshot.keys {
                if !self.combo.iter().any(|c| c.local == held.local) {
                    self.combo.push(*held);
                }
            }
        } else if !self.combo.is_empty() {
            match self.linger_until {
                None => self.linger_until = Some(now + LINGER),
                Some(until) if now >= until => {
                    self.combo.clear();
                    self.linger_until = None;
                }
                Some(_) => {}
            }
        }
        let model = Model { caps: caps(&self.combo, snapshot.peer), notice: notice() };
        if model != self.model {
            self.model = model;
            cx.notify();
        }
    }
}

impl Render for KeyHud {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Como un snackbar de M3: superficie inversa, legible sobre cualquier fondo.
        let surface = rgba(0x2f3033f2);
        let on_surface = rgba(0xf1f0f4ff);
        let muted = rgba(0xc5c6d0ff);
        let key_bg = rgba(0x46474aff);
        let mut column = div().size_full().flex().flex_col().justify_end().items_center().gap(px(12.)).pb(px(8.));
        if let Some(text) = self.model.notice.clone() {
            column = column.child(
                div()
                    .max_w(px(WIDTH - 40.))
                    .px(px(20.))
                    .py(px(14.))
                    .rounded(px(16.))
                    .bg(surface)
                    .text_color(on_surface)
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .child(SharedString::from(text)),
            );
        }
        if !self.model.caps.is_empty() {
            let mut row = div().flex().items_center().gap(px(8.)).px(px(14.)).py(px(12.)).rounded(px(28.)).bg(surface);
            for (index, cap) in self.model.caps.iter().enumerate() {
                if index > 0 {
                    row = row.child(div().text_color(muted).text_size(px(16.)).child("+"));
                }
                let mut key = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .min_w(px(44.))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(12.))
                    .bg(key_bg)
                    .child(
                        div()
                            .text_color(on_surface)
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(cap.main.clone())),
                    );
                if let Some(hint) = &cap.hint {
                    key = key.child(div().text_color(muted).text_size(px(11.)).child(SharedString::from(hint.clone())));
                }
                row = row.child(key);
            }
            column = column.child(row);
        }
        column
    }
}

/// Pone la ventana al día: la abre mientras otro equipo controla este o hay un aviso, y la
/// cierra cuando ya no. La pill la llama en su sondeo.
pub fn tick(cx: &mut App) {
    // Sin `computers::status()`: lee `share.json` y arma todo el estado, y esto
    // corre varias veces por segundo aun en reposo.
    let blocked = computers::blocked();
    let wants = computers::serving()
        && (blocked.remote.is_some() || blocked.here.is_some() || computers::controlled_now());
    let open: Vec<WindowHandle<KeyHud>> = cx.windows().into_iter().filter_map(|w| w.downcast::<KeyHud>()).collect();
    if wants && open.is_empty() {
        let Some(rect) = place() else { return };
        let scale = scale_at(rect.x + 1.0, rect.y + 1.0);
        open_popup::<KeyHud>(cx, rect, scale, KeyHud::new);
    } else if !wants {
        for handle in open {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
}

/// Abajo al centro de la pantalla donde está el cursor.
fn place() -> Option<Area> {
    let screens = screens();
    let (cx, cy) = atic_kvm::sys::cursor();
    let (cx, cy) = (cx as f32, cy as f32);
    let screen = screens
        .iter()
        .copied()
        .find(|s| cx >= s.x && cx < s.x + s.w && cy >= s.y && cy < s.y + s.h)
        .or_else(|| screens.first().copied())?;
    let scale = scale_at(screen.x + 1.0, screen.y + 1.0);
    let (w, h) = ((WIDTH * scale).min(screen.w), HEIGHT * scale);
    Some(Area { x: screen.x + (screen.w - w) / 2.0, y: screen.y + screen.h - h - BOTTOM * scale, w, h })
}

/// El aviso que toca, si hay.
fn notice() -> Option<String> {
    let blocked = computers::blocked();
    if let Some((name, reason)) = blocked.remote {
        let key = match reason {
            Blocked::Secure => "pill.kvm.blockedSecureRemote",
            Blocked::Admin => "pill.kvm.blockedAdminRemote",
        };
        return Some(tf(key, &[("name", &name)]));
    }
    // La pantalla segura tapa esta ventana: solo la de administrador se ve aquí.
    (blocked.here == Some(Blocked::Admin)).then(|| t("pill.kvm.blockedAdminHere").to_string())
}

fn is_mac(os: Os) -> bool {
    os == Os::Macos
}

/// Ctrl, Alt u Option, o Windows o ⌘ (sin Shift: mayúsculas al escribir no son un atajo).
fn is_command(hid: u16) -> bool {
    matches!(hid, 0xE0 | 0xE2 | 0xE3 | 0xE4 | 0xE6 | 0xE7)
}

fn is_modifier(hid: u16) -> bool {
    (0xE0..=0xE7).contains(&hid)
}

/// Las teclas del atajo, los modificadores primero (en el orden de siempre) y después el resto
/// en el orden en que se apretaron.
fn caps(combo: &[Held], peer: Os) -> Vec<Cap> {
    let here = Os::current();
    let order = |hid: u16| match hid {
        0xE0 | 0xE4 => 0,
        0xE2 | 0xE6 => 1,
        0xE1 | 0xE5 => 2,
        0xE3 | 0xE7 => 3,
        _ => 4,
    };
    let mut keys: Vec<Held> = combo.to_vec();
    keys.sort_by_key(|held| order(held.local));
    keys.iter()
        .map(|held| {
            let main = name(held.local, here);
            // Bajo un modificador, cuál es en el teclado del otro (si es de otro sistema).
            let hint = (is_modifier(held.sent) && peer != Os::Other && is_mac(peer) != is_mac(here)).then(|| {
                let key = if is_mac(peer) { "pill.kvm.keyOnMac" } else { "pill.kvm.keyOnPc" };
                tf(key, &[("key", &name(held.sent, peer))])
            });
            Cap { main, hint }
        })
        .collect()
}

/// El nombre de una tecla (código HID, página 7) en el teclado de `os`.
fn name(hid: u16, os: Os) -> String {
    let mac = is_mac(os);
    let text = match hid {
        0xE0 | 0xE4 => if mac { "⌃ Control" } else { "Ctrl" },
        0xE1 | 0xE5 => if mac { "⇧ Shift" } else { "Shift" },
        0xE2 => if mac { "⌥ Option" } else { "Alt" },
        0xE6 => if mac { "⌥ Option" } else { "Alt Gr" },
        0xE3 | 0xE7 => if mac { "⌘ Cmd" } else { "Win" },
        0x04..=0x1D => return ((b'A' + (hid - 0x04) as u8) as char).to_string(),
        0x1E..=0x26 => return ((b'1' + (hid - 0x1E) as u8) as char).to_string(),
        0x27 => "0",
        0x28 => if mac { "⏎ Return" } else { "Enter" },
        0x29 => "Esc",
        0x2A => if mac { "⌫ Delete" } else { "⌫" },
        0x2B => "Tab",
        0x2C => return t("pill.kvm.keySpace").to_string(),
        0x2D => "-",
        0x2E => "=",
        0x2F => "[",
        0x30 => "]",
        0x31 => "\\",
        0x33 => ";",
        0x34 => "'",
        0x35 => "`",
        0x36 => ",",
        0x37 => ".",
        0x38 => "/",
        0x39 => "Caps Lock",
        0x3A..=0x45 => return format!("F{}", hid - 0x3A + 1),
        0x46 => if mac { "F13" } else { "Impr Pant" },
        0x49 => "Insert",
        0x4A => if mac { "↖ Home" } else { "Inicio" },
        0x4B => if mac { "⇞ Page Up" } else { "Re Pág" },
        0x4C => if mac { "⌦ Fn Delete" } else { "Supr" },
        0x4D => if mac { "↘ End" } else { "Fin" },
        0x4E => if mac { "⇟ Page Down" } else { "Av Pág" },
        0x4F => "→",
        0x50 => "←",
        0x51 => "↓",
        0x52 => "↑",
        _ => return format!("#{hid:02X}"),
    };
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_cmd_del_mac_se_ve_como_ctrl_en_el_pc() {
        // ⌘ (0xE3) del Mac llega como Ctrl (0xE0) al PC; la C es la C.
        let combo = [Held { sent: 0xE3, local: 0xE0 }, Held { sent: 0x06, local: 0x06 }];
        let here_mac = Os::current() == Os::Macos;
        let peer = if here_mac { Os::Windows } else { Os::Macos };
        let caps = caps(&combo, peer);
        assert_eq!(caps.len(), 2);
        assert_eq!(caps[1], Cap { main: "C".into(), hint: None });
        assert!(caps[0].hint.is_some());
    }

    #[test]
    fn los_modificadores_van_primero() {
        let combo = [Held { sent: 0x06, local: 0x06 }, Held { sent: 0xE1, local: 0xE1 }, Held { sent: 0xE0, local: 0xE0 }];
        let caps = caps(&combo, Os::current());
        assert_eq!(caps.last().map(|c| c.main.as_str()), Some("C"));
        // Del mismo sistema no hace falta decir cuál es allá.
        assert!(caps.iter().all(|c| c.hint.is_none()));
    }

    #[test]
    fn shift_solo_no_es_un_atajo() {
        assert!(!is_command(0xE1));
        assert!(is_command(0xE0) && is_command(0xE3) && is_command(0xE6));
    }

    #[test]
    fn nombres_de_teclas() {
        assert_eq!(name(0x04, Os::Windows), "A");
        assert_eq!(name(0x27, Os::Windows), "0");
        assert_eq!(name(0x3A, Os::Macos), "F1");
        assert_eq!(name(0xE3, Os::Macos), "⌘ Cmd");
        assert_eq!(name(0xE3, Os::Windows), "Win");
    }
}
