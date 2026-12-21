//! El modo sin notch (macOS): la pill no se ve y la carita de Atic en la barra
//! de menús la reemplaza. Un clic en ella baja el inicio (`home_panel.rs`) en
//! una tarjeta bajo el ícono, con grabar una reunión, lo que espera respuesta y
//! todas las herramientas; las que tienen panel se abren en esa misma tarjeta,
//! también por su atajo. El clic derecho sigue abriendo el menú de siempre.
//!
//! La ventana de la pill no cambia: solo deja de pintar el tab y de responder
//! al cursor. El panel va como el lanzador centrado (`PanelShape` sin notch),
//! anclado al ícono. El dictado no asoma el tab: se ve junto a la carita
//! (`dictation_title`).
//!
//! `PILL_MENU=1` lo enciende sin tocar la config, para revisarlo; con
//! `PILL_OPEN=inicio` el panel queda abierto al arrancar.

use std::time::{Duration, Instant};

use gpui::{Context, Window};

use crate::anim::{lerp, segment};
use crate::geometry::{Edge, Rect};
use crate::dictation::Phase;
use crate::home_panel::{Glance, MenuStatus, TrackGlance};
use crate::{meetings, tray, Home, NotchTool, Pill, BAND_H, MARK_GAP};

/// Pasar el cursor por la carita: cuánto se queda antes de que baje el inicio, y cuánto
/// puede andar fuera del ícono y del panel antes de que se recoja (si lo abrió el cursor).
const HOVER_OPEN: Duration = Duration::from_millis(220);
const HOVER_CLOSE: Duration = Duration::from_millis(350);

/// El inicio de pasada: baja al dejar el cursor sobre la carita y se va al salir, salvo que
/// lo hayas tocado (un clic, en la carita o dentro, lo deja abierto como abrirlo con clic).
#[derive(Default)]
pub(crate) struct MenuHover {
    /// Desde cuándo está el cursor sobre la carita (solo si llegó de afuera).
    since: Option<Instant>,
    /// El cursor salió de la carita desde el último clic o apertura: puede volver a abrir.
    armed: bool,
    /// El inicio abierto lo bajó el cursor: se recoge solo al salir.
    by_hover: bool,
    /// Desde cuándo está fuera del ícono y del panel que abrió el cursor.
    away: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HoverStep {
    Stay,
    Open,
    Close,
}

impl MenuHover {
    /// Un sondeo. `inside`: sobre el panel abierto o el vistazo a su lado; `button`: el botón
    /// izquierdo apretado.
    pub(crate) fn step(&mut self, now: Instant, on_icon: bool, inside: bool, button: bool, panel_open: bool) -> HoverStep {
        if !on_icon {
            self.since = None;
            self.armed = true;
        } else if self.armed && self.since.is_none() {
            self.since = Some(now);
        }
        if self.by_hover {
            if !panel_open {
                self.by_hover = false;
                self.away = None;
                return HoverStep::Stay;
            }
            if on_icon || inside {
                self.away = None;
                // Lo tocaste: queda abierto, como con un clic.
                if button && inside {
                    self.by_hover = false;
                }
                return HoverStep::Stay;
            }
            let away = *self.away.get_or_insert(now);
            if now.duration_since(away) >= HOVER_CLOSE {
                self.by_hover = false;
                self.away = None;
                return HoverStep::Close;
            }
            return HoverStep::Stay;
        }
        if !panel_open && !button && self.since.is_some_and(|since| now.duration_since(since) >= HOVER_OPEN) {
            self.since = None;
            self.armed = false;
            self.by_hover = true;
            return HoverStep::Open;
        }
        HoverStep::Stay
    }

    /// Un clic en la carita. Si el cursor había bajado el inicio, el clic lo deja fijo en vez de
    /// cerrarlo: devuelve `true` (ya atendido). Hasta salir de la carita, el cursor no reabre.
    pub(crate) fn clicked(&mut self, panel_open: bool) -> bool {
        self.since = None;
        self.armed = false;
        self.away = None;
        let pinned = self.by_hover && panel_open;
        self.by_hover = false;
        pinned
    }
}

/// Aire entre la barra de menús y el panel, y entre el panel y la pantalla.
const DROP: f32 = 6.0;
const MARGIN: f32 = 8.0;
/// Entre la tarjeta y el vistazo de una herramienta, a su lado.
const PEEK_GAP: f32 = 8.0;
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

/// El vistazo de una herramienta al lado de la tarjeta, con su borde de arriba:
/// a la izquierda (el ícono suele estar a la derecha) o, si no cabe, a la
/// derecha. `h` es lo que ya bajó.
pub(crate) fn side_rect(card: &Rect, screen: &Rect, w: f32, h: f32) -> Rect {
    let left = card.x - PEEK_GAP - w;
    let x = if left >= screen.x + MARGIN {
        left
    } else {
        (card.right() + PEEK_GAP).min(screen.right() - MARGIN - w)
    };
    Rect::new(x, card.y, w, h.min(screen.bottom() - card.y - MARGIN).max(0.0))
}

/// Lo que va junto a la carita: el reloj de lo que corre o, si no, cuántos
/// esperan respuesta.
pub(crate) fn icon_title(clock: Option<&str>, waiting: usize) -> Option<String> {
    clock.map(str::to_string).or_else(|| (waiting > 0).then(|| waiting.to_string()))
}

/// El dictado junto a la carita: un punto y el tiempo mientras escucha, puntos
/// suspensivos mientras transcribe.
pub(crate) fn dictation_title((phase, since): &(Phase, Instant)) -> Option<String> {
    match phase {
        Phase::Starting => Some("●".into()),
        Phase::Listening => {
            let secs = since.elapsed().as_secs();
            Some(format!("● {}:{:02}", secs / 60, secs % 60))
        }
        Phase::Transcribing => Some("…".into()),
        Phase::Idle | Phase::Pasted(_) | Phase::Error(_) => None,
    }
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
    /// El tab no se ve ni responde: sin notch, nunca.
    pub(crate) fn tab_hidden(&self, _now: Instant) -> bool {
        self.menu_mode
    }

    /// Sin notch, cuánto se ve lo que dibuja la pill: la tarjeta aparece al
    /// empezar a crecer.
    pub(crate) fn menu_alpha(&self, _now: Instant) -> f32 {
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
            0.0
        }
    }

    /// La tarjeta del panel, sin notch. El lanzador centrado va en su lugar.
    pub(crate) fn menu_card(&self, now: Instant) -> Option<Rect> {
        (self.menu_mode && !self.centered_launcher()).then(|| {
            let size = (self.notch_w(Edge::Top, now), self.notch_h.value(now));
            card_rect(self.menu_spot, &self.monitor, size, self.notch_grow())
        })
    }

    /// El inicio abierto y quieto en la tarjeta: ahí bajan los vistazos.
    pub(crate) fn menu_home_shown(&self) -> bool {
        self.menu_mode && self.panel_open && self.notch_tool == NotchTool::Inicio && self.panel_content_amount() >= 0.99
    }

    /// La herramienta del inicio bajo el cursor, con el cursor todavía en la
    /// tarjeta: su vistazo sale al lado (`peeks.rs`).
    pub(crate) fn menu_peek_tool(&self, pointer: Option<(f32, f32)>, now: Instant, cx: &gpui::App) -> Option<usize> {
        if !self.menu_home_shown() {
            return None;
        }
        // `PILL_PEEK=<herramienta>`: su vistazo queda abierto, para revisarlo.
        static DEMO: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        if let Some(tool) = *DEMO.get_or_init(|| std::env::var("PILL_PEEK").ok().and_then(|v| v.parse().ok())) {
            return Some(tool);
        }
        let card = self.menu_card(now)?;
        pointer.filter(|p| card.contains(*p, 0.0))?;
        self.home_panel.read(cx).hovered_tool()
    }

    /// Dónde va ese vistazo: al lado de la tarjeta, bajando desde su borde de
    /// arriba.
    pub(crate) fn menu_peek_rect(&self, now: Instant) -> Option<Rect> {
        let card = self.menu_card(now).filter(|_| self.panel_visible())?;
        let h = self.tool_peek_height(now) * self.tool_peek_amount(now).max(0.0);
        (h > 4.0).then(|| side_rect(&card, &self.monitor, self.tool_peek_width(), h))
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

    /// El inicio de pasada (`MenuHover`): baja con el cursor sobre la carita y se recoge al salir.
    fn menu_hover_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let on_icon = self.cursor.is_some_and(|c| self.over_menu_icon(c));
        let inside = self.cursor.is_some_and(|c| self.panel_shape(now).is_some_and(|shape| shape.rect.contains(c, 0.0)) || self.tool_peek_over(c, now));
        match self.menu_hover.step(now, on_icon, inside, crate::win::left_button_down(), self.panel_open) {
            HoverStep::Open => self.toggle_menu_panel(window, cx),
            HoverStep::Close => self.close_panel(true, cx),
            HoverStep::Stay => {}
        }
    }

    /// El clic en la carita: fija el inicio que bajó de pasada o, si no, abre o cierra.
    pub(crate) fn menu_icon_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_hover.clicked(self.panel_open) {
            self.toggle_menu_panel(window, cx);
        }
    }

    /// En cada sondeo: el ícono al día y, con el inicio abierto, su estado.
    pub(crate) fn menu_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_mode {
            return;
        }
        if self.ticks.is_multiple_of(15) {
            self.sync_menu_spot();
        }
        // Barato (solo cambia el ícono si cambió el texto) y el reloj del
        // dictado cuenta segundos.
        if self.ticks.is_multiple_of(5) {
            self.sync_menu_icon(cx);
        }
        if self.menu_pending && self.moving_to.is_none() {
            self.menu_pending = false;
            self.open_notch(NotchTool::Inicio, window, cx);
        }
        self.menu_hover_tick(window, cx);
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
            let dictation = dictation_title(&self.dictation.phase());
            dictation.or_else(|| icon_title(self.rec_clock.as_deref().or(self.pomo_clock.as_deref()), agents + phone))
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
                glance: self.menu_glance(cx),
            }
        });
        self.home_panel.update(cx, |panel, cx| panel.set_menu(status, cx));
    }

    /// Lo que con notch se veía al pasar por el tab: el uso de los agentes
    /// (se relee si está viejo), los que trabajan y lo que suena.
    fn menu_glance(&self, cx: &mut Context<Self>) -> Glance {
        // Lo de los agentes, solo si Agentes está entre las herramientas propias.
        let agents = self.home_panel.read(cx).in_strip(crate::AGENTES_TOOL);
        if agents {
            self.usage.refresh();
        }
        Glance {
            usage: if agents { self.usage_glance() } else { Vec::new() },
            working: if agents { self.agents.read(cx).inbox().counts().working } else { 0 },
            track: self.media.track().map(|track| TrackGlance {
                title: track.title,
                artist: track.artist,
                playing: track.playing,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 };

    fn ms(start: Instant, n: u64) -> Instant {
        start + Duration::from_millis(n)
    }

    #[test]
    fn de_pasada_baja_tras_una_pausa_sobre_la_carita() {
        let t = Instant::now();
        let mut hover = MenuHover::default();
        assert_eq!(hover.step(t, false, false, false, false), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 10), true, false, false, false), HoverStep::Stay);
        // Cruzar la barra de menús rápido no lo abre.
        assert_eq!(hover.step(ms(t, 150), true, false, false, false), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 240), true, false, false, false), HoverStep::Open);
        // Del ícono al panel, y adentro, sigue abierto.
        assert_eq!(hover.step(ms(t, 300), false, false, false, true), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 400), false, true, false, true), HoverStep::Stay);
        // Afuera de los dos un rato: se recoge.
        assert_eq!(hover.step(ms(t, 500), false, false, false, true), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 900), false, false, false, true), HoverStep::Close);
    }

    #[test]
    fn un_clic_lo_deja_abierto() {
        let t = Instant::now();
        let mut hover = MenuHover::default();
        hover.step(t, false, false, false, false);
        hover.step(ms(t, 10), true, false, false, false);
        assert_eq!(hover.step(ms(t, 240), true, false, false, false), HoverStep::Open);
        // El clic en la carita con el inicio de pasada lo fija (no lo cierra).
        assert!(hover.clicked(true));
        assert_eq!(hover.step(ms(t, 300), false, false, false, true), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 2000), false, false, false, true), HoverStep::Stay);
    }

    #[test]
    fn tocar_adentro_tambien_lo_fija() {
        let t = Instant::now();
        let mut hover = MenuHover::default();
        hover.step(t, false, false, false, false);
        hover.step(ms(t, 10), true, false, false, false);
        assert_eq!(hover.step(ms(t, 240), true, false, false, false), HoverStep::Open);
        assert_eq!(hover.step(ms(t, 400), false, true, true, true), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 2000), false, false, false, true), HoverStep::Stay);
    }

    #[test]
    fn tras_cerrar_con_clic_no_reabre_hasta_salir() {
        let t = Instant::now();
        let mut hover = MenuHover::default();
        hover.step(t, false, false, false, false);
        hover.step(ms(t, 10), true, false, false, true);
        // Abierto con clic: no es de pasada, el clic lo cierra (lo atiende el panel).
        assert!(!hover.clicked(true));
        assert_eq!(hover.step(ms(t, 600), true, false, false, false), HoverStep::Stay);
        assert_eq!(hover.step(ms(t, 1200), true, false, false, false), HoverStep::Stay);
        // Sale y vuelve: ahora sí.
        hover.step(ms(t, 1300), false, false, false, false);
        hover.step(ms(t, 1310), true, false, false, false);
        assert_eq!(hover.step(ms(t, 1600), true, false, false, false), HoverStep::Open);
    }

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
    fn el_vistazo_va_al_lado_con_lugar() {
        // El ícono a la derecha: el vistazo, a la izquierda de la tarjeta.
        let card = Rect::new(900.0, 36.0, 440.0, 500.0);
        let side = side_rect(&card, &SCREEN, 440.0, 300.0);
        assert_eq!((side.x, side.y, side.w, side.h), (452.0, 36.0, 440.0, 300.0));
        // Pegada a la izquierda no cabe: va a la derecha.
        let card = Rect::new(8.0, 36.0, 440.0, 500.0);
        assert_eq!(side_rect(&card, &SCREEN, 440.0, 300.0).x, 456.0);
        // No baja más allá de la pantalla.
        assert_eq!(side_rect(&card, &SCREEN, 440.0, 2000.0).h, 900.0 - 36.0 - MARGIN);
    }

    #[test]
    fn el_dictado_se_ve_junto_a_la_carita() {
        let now = Instant::now();
        assert_eq!(dictation_title(&(Phase::Listening, now)).as_deref(), Some("● 0:00"));
        assert_eq!(dictation_title(&(Phase::Transcribing, now)).as_deref(), Some("…"));
        assert_eq!(dictation_title(&(Phase::Idle, now)), None);
        assert_eq!(dictation_title(&(Phase::Pasted("hola".into()), now)), None);
    }

    #[test]
    fn el_reloj_gana_a_los_pedidos() {
        assert_eq!(icon_title(Some("00:08"), 2).as_deref(), Some("00:08"));
        assert_eq!(icon_title(None, 2).as_deref(), Some("2"));
        assert_eq!(icon_title(None, 0), None);
    }
}
