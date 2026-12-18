//! El modo sin notch (macOS): la pill no se ve y la carita de Atic en la barra
//! de menús la reemplaza. Un clic en ella baja el inicio (`home_panel.rs`) en
//! una tarjeta bajo el ícono, con grabar una reunión, lo que espera respuesta y
//! todas las herramientas; las que tienen panel se abren en esa misma tarjeta,
//! también por su atajo. El clic derecho sigue abriendo el menú de siempre.
//!
//! La ventana de la pill no cambia: solo deja de pintar el tab y de responder
//! al cursor. El panel va como el lanzador centrado (`PanelShape` sin notch),
//! anclado al ícono. Dictando sí se asoma el tab, que muestra lo que se oye.
//!
//! `PILL_MENU=1` lo enciende sin tocar la config, para revisarlo; con
//! `PILL_OPEN=inicio` el panel queda abierto al arrancar.

use std::time::{Duration, Instant};

use gpui::{Context, Window};

use crate::anim::{lerp, segment, Anim};
use crate::geometry::{Edge, Rect};
use crate::home_panel::MenuStatus;
use crate::{meetings, tray, Home, NotchTool, Pill, BAND_H, MARK_GAP};

/// Aire entre la barra de menús y el panel, y entre el panel y la pantalla.
const DROP: f32 = 6.0;
const MARGIN: f32 = 8.0;
/// Al volver el notch, lo que la tira queda abierta para ver dónde está.
const SHOW_STRIP_FOR: Duration = Duration::from_millis(1800);
/// Donde va el panel si no se sabe dónde está el ícono (escondido por falta de
/// lugar): cerca de la esquina derecha, bajo la barra.
const FALLBACK_RIGHT: f32 = 180.0;
const FALLBACK_BAR: f32 = 32.0;

/// Solo en macOS: en Windows la bandeja no es un lugar a la vista.
pub(crate) fn load() -> bool {
    cfg!(target_os = "macos")
        && (std::env::var_os("PILL_MENU").is_some()
            || atic_core::AppDirs::new().is_ok_and(|dirs| atic_core::Config::load(&dirs.config_path()).menu_bar_mode))
}

/// La tarjeta de `size` bajo el punto `anchor` (el centro del ícono y el borde
/// de abajo de la barra), centrada en él y sin salirse de la pantalla. Crece
/// desde el ícono: `grow` va de 0 a 1.
pub(crate) fn card_rect(anchor: (f32, f32), screen: &Rect, size: (f32, f32), grow: f32) -> Rect {
    let top = anchor.1 + DROP;
    let full_h = size.1.min(screen.bottom() - top - MARGIN).max(BAND_H);
    let last = (screen.right() - MARGIN - size.0).max(screen.x + MARGIN);
    let left = (anchor.0 - size.0 / 2.0).clamp(screen.x + MARGIN, last);
    let share = ((anchor.0 - left) / size.0).clamp(0.0, 1.0);
    let w = lerp(size.0 * 0.94, size.0, grow);
    Rect::new(left + (size.0 - w) * share, top, w, lerp(BAND_H, full_h, grow))
}

/// Lo que va junto a la carita: el reloj de lo que corre o, si no, cuántos
/// esperan respuesta.
pub(crate) fn icon_title(clock: Option<&str>, waiting: usize) -> Option<String> {
    clock.map(str::to_string).or_else(|| (waiting > 0).then(|| waiting.to_string()))
}

/// Los pedidos que esperan respuesta: los de los agentes y los del celular.
fn waiting(items: &[tray::Item]) -> (usize, usize) {
    let count = |wanted: fn(tray::Kind) -> bool| items.iter().filter(|item| wanted(item.kind)).count();
    (
        count(|kind| kind == tray::Kind::Decision),
        count(|kind| matches!(kind, tray::Kind::Access | tray::Kind::Ringing)),
    )
}

impl Pill {
    /// El tab no se ve ni responde: sin notch, salvo mientras se dicta.
    pub(crate) fn tab_hidden(&self, now: Instant) -> bool {
        self.menu_mode && (self.panel_visible() || self.dict_amount(now) <= 0.01)
    }

    /// Sin notch, cuánto se ve lo que dibuja la pill: la tarjeta aparece al
    /// empezar a crecer y el tab del dictado con su franja.
    pub(crate) fn menu_alpha(&self, now: Instant) -> f32 {
        if !self.menu_mode {
            1.0
        } else if self.panel_visible() {
            // Al cerrar se va antes: si no, la tarjeta ya encogida quedaba un
            // rato a la vista, con la cara encima.
            if self.panel_open {
                segment(self.notch_grow(), 0.0, 0.3)
            } else {
                segment(self.notch_grow(), 0.45, 0.4)
            }
        } else {
            self.dict_amount(now).clamp(0.0, 1.0)
        }
    }

    /// La tarjeta del panel, sin notch. El lanzador centrado va en su lugar.
    pub(crate) fn menu_card(&self, now: Instant) -> Option<Rect> {
        (self.menu_mode && !self.centered_launcher()).then(|| {
            let size = (self.notch_w(Edge::Top, now), self.notch_h.value(now));
            card_rect(self.menu_spot, &self.monitor, size, self.notch_grow())
        })
    }

    /// El centro de la marca en la franja de la tarjeta.
    pub(crate) fn menu_mark(&self, now: Instant) -> Option<(f32, f32)> {
        let rect = self.menu_card(now).filter(|_| self.panel_visible())?;
        Some((rect.x + MARK_GAP / 2.0, rect.y + BAND_H / 2.0))
    }

    /// El cursor sobre el ícono: su clic lo atiende el ícono, no cuenta como
    /// «afuera» del panel.
    pub(crate) fn over_menu_icon(&self, p: (f32, f32)) -> bool {
        self.menu_icon().is_some_and(|icon| icon.contains(p, 0.0))
    }

    /// El ícono en las coordenadas de la ventana, si está en este monitor.
    #[cfg(target_os = "macos")]
    fn menu_icon(&self) -> Option<Rect> {
        let (x, y, w, h) = crate::tray_icon::frame()?;
        let (left, top) = self.overlay.as_ref()?.origin()?;
        let icon = Rect::new(x as f32 - left as f32, y as f32 - top as f32, w as f32, h as f32);
        self.monitor.contains(icon.center(), 0.0).then_some(icon)
    }

    #[cfg(not(target_os = "macos"))]
    fn menu_icon(&self) -> Option<Rect> {
        None
    }

    /// Vuelve a mirar dónde está el ícono (se corre al cambiar los de al lado)
    /// y deja la pill acoplada ahí. No se guarda: al volver el notch, la pill
    /// aparece donde estaba.
    pub(crate) fn sync_menu_spot(&mut self) {
        if !self.menu_mode {
            return;
        }
        self.menu_spot = match self.menu_icon() {
            Some(icon) => (icon.center().0, icon.bottom()),
            None => (self.monitor.right() - FALLBACK_RIGHT, self.monitor.y + FALLBACK_BAR),
        };
        self.home = Home::Docked { edge: Edge::Top, along: self.menu_spot.0 };
        self.sync_work();
    }

    /// Enciende o apaga el modo sin notch, al tiro.
    pub(crate) fn set_menu_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.menu_mode == on || !cfg!(target_os = "macos") {
            return;
        }
        let now = Instant::now();
        self.close_panel(false, cx);
        self.close_wheel();
        self.panel_time = 0.0;
        self.strip.snap(0.0);
        self.flight = None;
        self.away = None;
        self.menu_pending = false;
        self.menu_mode = on;
        #[cfg(target_os = "macos")]
        crate::tray_icon::set_panel_mode(on);
        if on {
            self.sync_menu_spot();
        } else {
            self.home = self.saved_home();
            self.sync_work();
        }
        self.sync_menu_icon(cx);
        self.seat_started = (!on).then_some(now);
        cx.notify();
    }

    /// Lo mismo, y queda en la config.
    pub(crate) fn save_menu_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Ok(dirs) = atic_core::AppDirs::new() {
            meetings::settings::save_config(&dirs.config_path(), |cfg| cfg.menu_bar_mode = on);
        }
        self.set_menu_mode(on, cx);
    }

    /// El cambio a mano (acciones rápidas o el menú del ícono), a la vista: sin
    /// notch baja el panel donde quedó Atic; con él, la tira se abre un rato.
    pub(crate) fn switch_menu_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_menu_mode(!self.menu_mode, cx);
        if self.menu_mode {
            // El clic que lo pidió cae fuera del panel que se abre: no lo cierra.
            self.button_was_down = true;
            self.open_notch(NotchTool::Inicio, window, cx);
        } else if matches!(self.home, Home::Docked { .. }) {
            let now = Instant::now();
            self.strip.set(1.0, now);
            self.strip_leave_at = Some(now + SHOW_STRIP_FOR);
        }
    }

    /// El clic en el ícono: abre el inicio bajo él, en el monitor donde se hizo
    /// clic, o cierra lo que esté abierto.
    pub(crate) fn toggle_menu_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // La mira, la pizarra, el color y el flip tienen la pantalla tomada.
        if self.capture.is_some() || self.board.is_some() || self.color.is_some() || self.flip.is_some() {
            return;
        }
        if self.panel_open {
            self.close_panel(true, cx);
            return;
        }
        if let Some(overlay) = self.overlay.as_ref() {
            let current = overlay.screen();
            if let Some(target) = overlay.screen_under_cursor().filter(|t| current.is_some_and(|c| c.monitor != t.monitor)) {
                overlay.move_to(&target);
                self.moving_to = Some(target);
                self.menu_pending = true;
                return;
            }
        }
        self.open_notch(NotchTool::Inicio, window, cx);
    }

    /// En cada sondeo: el ícono al día y, con el inicio abierto, su estado.
    pub(crate) fn menu_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_mode {
            return;
        }
        if self.ticks.is_multiple_of(15) {
            self.sync_menu_spot();
            self.sync_menu_icon(cx);
        }
        if self.menu_pending && self.moving_to.is_none() {
            self.menu_pending = false;
            self.open_notch(NotchTool::Inicio, window, cx);
        }
        if self.panel_open && self.notch_tool == NotchTool::Inicio {
            // El micrófono Bluetooth se pregunta en Reuniones.
            if self.studio.read(cx).stage() == meetings::Stage::Confirm {
                self.open_notch(NotchTool::Reuniones, window, cx);
                return;
            }
            self.sync_menu_status(cx);
        }
    }

    fn sync_menu_icon(&mut self, cx: &mut Context<Self>) {
        let title = self.menu_mode.then(|| {
            let (agents, phone) = waiting(&self.agents.read(cx).inbox().ordered());
            icon_title(self.rec_clock.as_deref().or(self.pomo_clock.as_deref()), agents + phone)
        });
        let title = title.flatten();
        if title != self.menu_title {
            #[cfg(target_os = "macos")]
            crate::tray_icon::set_title(title.as_deref());
            self.menu_title = title;
        }
    }

    /// Le cuenta al inicio lo que muestra arriba de las herramientas.
    pub(crate) fn sync_menu_status(&mut self, cx: &mut Context<Self>) {
        let status = self.menu_mode.then(|| {
            let studio = self.studio.read(cx);
            let (agents, phone) = waiting(&self.agents.read(cx).inbox().ordered());
            MenuStatus {
                can_record: studio.can_record(),
                stage: studio.stage(),
                clock: studio.elapsed().map(meetings::stopwatch).unwrap_or_default(),
                title: studio.title().unwrap_or_default().to_string(),
                error: studio.notice().filter(|(_, error)| *error).map(|(text, _)| text.to_string()),
                update: crate::updater::available().map(|update| update.version),
                agents,
                phone,
            }
        });
        self.home_panel.update(cx, |panel, cx| panel.set_menu(status, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 };

    #[test]
    fn la_tarjeta_va_centrada_bajo_el_icono() {
        let card = card_rect((800.0, 30.0), &SCREEN, (440.0, 500.0), 1.0);
        assert_eq!((card.x, card.y, card.w, card.h), (580.0, 36.0, 440.0, 500.0));
    }

    #[test]
    fn la_tarjeta_no_se_sale_de_la_pantalla() {
        let right = card_rect((1420.0, 30.0), &SCREEN, (440.0, 500.0), 1.0);
        assert_eq!(right.right(), 1432.0);
        let tall = card_rect((800.0, 30.0), &SCREEN, (440.0, 2000.0), 1.0);
        assert_eq!(tall.bottom(), 892.0);
    }

    #[test]
    fn creciendo_la_tarjeta_queda_dentro_de_su_lugar_final() {
        let full = card_rect((1300.0, 30.0), &SCREEN, (440.0, 500.0), 1.0);
        let start = card_rect((1300.0, 30.0), &SCREEN, (440.0, 500.0), 0.0);
        assert!(start.x >= full.x && start.right() <= full.right() + 0.01);
        assert_eq!((start.y, start.h), (full.y, BAND_H));
    }

    #[test]
    fn el_reloj_gana_a_los_pedidos() {
        assert_eq!(icon_title(Some("00:08"), 2).as_deref(), Some("00:08"));
        assert_eq!(icon_title(None, 2).as_deref(), Some("2"));
        assert_eq!(icon_title(None, 0), None);
    }
}
