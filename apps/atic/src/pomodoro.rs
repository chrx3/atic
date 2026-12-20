//! Pomodoro: rondas de enfoque con pausas, en la tira, el carrusel y su panel.
//!
//! De fábrica, 25 min de enfoque, 5 de pausa corta y, cada cuatro enfoques,
//! 15 de pausa larga; todo se ajusta en su panel (`pomodoro_panel.rs`). Al
//! terminar uno se pasa al siguiente y llega un aviso del sistema (y un
//! sonido, si está activo); la pausa arranca sola solo si así se eligió.
//!
//! Mientras corre (o quedó a medias), el tiempo se ve en el tab en reposo, en
//! el lugar del reloj de grabar (`Pill::left_clock`).
//!
//! El tiempo sale del reloj (`Instant`), no de contar sondeos: si la pill se
//! atrasa, no se atrasa el Pomodoro. Los ajustes y lo enfocado hoy se guardan
//! en `<datos de Atic>/pill/pomodoro.json`; la ronda en curso no.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Focus,
    Short,
    Long,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Focus, Mode::Short, Mode::Long];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Focus => crate::i18n::t("pill.pomodoro.focus"),
            Mode::Short => crate::i18n::t("pill.pomodoro.short"),
            Mode::Long => crate::i18n::t("pill.pomodoro.long"),
        }
    }

    /// La clave estable del modo, sin traducir (para las acciones).
    pub fn key(self) -> &'static str {
        match self {
            Mode::Focus => "focus",
            Mode::Short => "short",
            Mode::Long => "long",
        }
    }
}

/// Lo que se elige en el panel y lo enfocado hoy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub focus_min: u32,
    pub short_min: u32,
    pub long_min: u32,
    /// Cada cuántos enfoques toca la pausa larga.
    pub rounds: u32,
    /// Al terminar uno, el siguiente arranca solo.
    pub auto_start: bool,
    /// Suena al terminar (el toque de empezar a grabar de Reuniones).
    pub sound: bool,
    /// El día de `today_done` y `today_secs` («2026-10-25»).
    pub today: String,
    pub today_done: u32,
    pub today_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            focus_min: 25,
            short_min: 5,
            long_min: 15,
            rounds: 4,
            auto_start: false,
            sound: true,
            today: String::new(),
            today_done: 0,
            today_secs: 0,
        }
    }
}

/// Los topes de cada ajuste, en minutos (o enfoques).
pub const MINUTES: (u32, u32) = (1, 120);
pub const ROUNDS: (u32, u32) = (2, 8);

fn file() -> Option<std::path::PathBuf> {
    crate::paths::file("pomodoro.json")
}

fn day() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// El Pomodoro: un mango compartido (`Clone`) a un estado con candado.
/// La pill lo guarda y las acciones toman un clon al arrancar: así un agente
/// puede empezar, pausar o parar la misma ronda que muestra la interfaz, sin
/// pasar por el hilo de GPUI. Cada método toma el candado solo el rato que
/// dura el cálculo.
#[derive(Clone)]
pub struct Pomodoro {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    settings: Settings,
    mode: Mode,
    /// Lo que quedaba al pausar (o todo, sin empezar).
    left: Duration,
    /// Corriendo desde entonces, con `left` por delante.
    since: Option<Instant>,
    /// Enfoques terminados en esta tanda: cada `rounds` toca la larga.
    done: u32,
    /// El largo pedido para esta ronda (acción `pomodoro.start` con
    /// «minutes»): manda sobre el ajuste del modo hasta que la ronda se
    /// reinicia, se cambia de modo o termina. No se guarda en los ajustes.
    session: Option<Duration>,
}

/// Una foto del estado en un instante, para quien lo lee desde fuera
/// (las acciones): todo junto y sin candados.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub mode: Mode,
    pub running: bool,
    pub started: bool,
    pub remaining: Duration,
    pub progress: f32,
    pub round: u32,
    pub rounds: u32,
    pub today_done: u32,
    pub today_secs: u64,
    pub settings: Settings,
}

impl Default for Pomodoro {
    fn default() -> Self {
        Self::with(Settings::default())
    }
}

impl Pomodoro {
    fn with(settings: Settings) -> Self {
        Self { inner: Arc::new(Mutex::new(Inner::with(settings))) }
    }

    /// Con los ajustes guardados.
    pub fn load() -> Self {
        let settings = file()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self::with(settings)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Si un hilo se cayó con el candado tomado, el estado sigue siendo
        // usable: se toma el interior tal cual quedó.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub fn length(&self, mode: Mode) -> Duration {
        self.lock().length(mode)
    }

    pub fn mode(&self) -> Mode {
        self.lock().mode
    }

    pub fn running(&self) -> bool {
        self.lock().since.is_some()
    }

    pub fn started(&self) -> bool {
        self.lock().started()
    }

    pub fn rounds(&self) -> u32 {
        self.lock().rounds()
    }

    pub fn round(&self) -> u32 {
        self.lock().round()
    }

    pub fn today(&self) -> (u32, Duration) {
        self.lock().today()
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        self.lock().remaining(now)
    }

    pub fn progress(&self, now: Instant) -> f32 {
        self.lock().progress(now)
    }

    /// Empezar, pausar o seguir.
    pub fn toggle(&self, now: Instant) {
        self.lock().toggle(now);
    }

    /// Empezar o seguir, sin pausar si ya va corriendo (para las acciones:
    /// pedir «empieza» dos veces no debe pausarlo la segunda).
    pub fn start(&self, now: Instant) {
        self.lock().start(now);
    }

    /// Empezar de cero una ronda de `minutes` minutos en el modo actual,
    /// dure lo que dure el ajuste de ese modo. Solo vale para esta ronda.
    pub fn start_minutes(&self, now: Instant, minutes: u32) {
        self.lock().start_minutes(now, minutes);
    }

    /// Pausar si está corriendo; si ya está en pausa, no hace nada.
    pub fn pause(&self, now: Instant) {
        self.lock().pause(now);
    }

    /// Parar: vuelve al principio del modo, en pausa, con el largo del
    /// ajuste (lo pedido con `start_minutes` se olvida).
    pub fn stop(&self) {
        self.lock().reset();
    }

    /// Vuelve al principio del modo, en pausa.
    pub fn reset(&self) {
        self.lock().reset();
    }

    /// Otro modo, desde el principio y en pausa.
    pub fn set_mode(&self, mode: Mode) {
        self.lock().set_mode(mode);
    }

    /// Pasa al que sigue sin esperar (un enfoque saltado no suma a hoy).
    pub fn skip(&self, now: Instant) {
        self.lock().skip(now);
    }

    /// En cada sondeo: si se acabó el tiempo, pasa al siguiente y devuelve el
    /// que terminó, para avisar.
    pub fn tick(&self, now: Instant) -> Option<Mode> {
        self.lock().tick(now)
    }

    /// El reloj del tab: mientras esté empezado.
    pub fn clock(&self, now: Instant) -> Option<String> {
        self.lock().clock(now)
    }

    pub fn nudge_minutes(&self, mode: Mode, delta: i32) {
        self.lock().nudge_minutes(mode, delta);
    }

    pub fn nudge_rounds(&self, delta: i32) {
        self.lock().nudge_rounds(delta);
    }

    pub fn set_auto_start(&self, on: bool) {
        self.lock().set_auto_start(on);
    }

    pub fn set_sound(&self, on: bool) {
        self.lock().set_sound(on);
    }

    /// La foto completa del estado ahora.
    pub fn snapshot(&self, now: Instant) -> Snapshot {
        self.lock().snapshot(now)
    }
}

impl Inner {
    fn with(settings: Settings) -> Self {
        let mut pomodoro = Self { settings, mode: Mode::Focus, left: Duration::ZERO, since: None, done: 0, session: None };
        pomodoro.left = pomodoro.length(Mode::Focus);
        pomodoro
    }

    fn save(&self) {
        // Las pruebas no tocan los datos de verdad.
        if cfg!(test) {
            return;
        }
        let Some(path) = file() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.settings) {
            let _ = std::fs::write(path, bytes);
        }
    }

    pub fn length(&self, mode: Mode) -> Duration {
        // La ronda con largo pedido (`start_minutes`) manda sobre el ajuste
        // mientras sea la ronda actual.
        if mode == self.mode {
            if let Some(session) = self.session {
                return session;
            }
        }
        let minutes = match mode {
            Mode::Focus => self.settings.focus_min,
            Mode::Short => self.settings.short_min,
            Mode::Long => self.settings.long_min,
        };
        Duration::from_secs(u64::from(minutes.max(1)) * 60)
    }

    pub fn running(&self) -> bool {
        self.since.is_some()
    }

    /// Empezado: corriendo o pausado a medias.
    pub fn started(&self) -> bool {
        self.running() || self.left < self.length(self.mode)
    }

    pub fn rounds(&self) -> u32 {
        self.settings.rounds.max(1)
    }

    /// El enfoque en que va (1 a `rounds`).
    pub fn round(&self) -> u32 {
        self.done % self.rounds() + 1
    }

    /// Enfoques terminados hoy y cuánto tiempo sumaron.
    pub fn today(&self) -> (u32, Duration) {
        if self.settings.today == day() {
            (self.settings.today_done, Duration::from_secs(self.settings.today_secs))
        } else {
            (0, Duration::ZERO)
        }
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        match self.since {
            Some(since) => self.left.saturating_sub(now.saturating_duration_since(since)),
            None => self.left,
        }
    }

    /// Cuánto lleva (0 a 1).
    pub fn progress(&self, now: Instant) -> f32 {
        let total = self.length(self.mode).as_secs_f32();
        (1.0 - self.remaining(now).as_secs_f32() / total).clamp(0.0, 1.0)
    }

    /// Empezar, pausar o seguir.
    pub fn toggle(&mut self, now: Instant) {
        if self.since.is_some() {
            self.left = self.remaining(now);
            self.since = None;
        } else {
            self.since = Some(now);
        }
    }

    /// Empezar o seguir; si ya corre, queda como está.
    pub fn start(&mut self, now: Instant) {
        if self.since.is_some() {
            return;
        }
        if self.left.is_zero() {
            self.left = self.length(self.mode);
        }
        self.since = Some(now);
    }

    /// Empezar de cero una ronda de `minutes` minutos en el modo actual.
    pub fn start_minutes(&mut self, now: Instant, minutes: u32) {
        let session = Duration::from_secs(u64::from(minutes.max(1)) * 60);
        self.session = Some(session);
        self.left = session;
        self.since = Some(now);
    }

    /// Pausar si está corriendo; si ya está en pausa, no hace nada.
    pub fn pause(&mut self, now: Instant) {
        if self.since.is_some() {
            self.left = self.remaining(now);
            self.since = None;
        }
    }

    /// Vuelve al principio del modo, en pausa. El largo pedido para esta
    /// ronda (`session`) se olvida: manda el ajuste otra vez.
    pub fn reset(&mut self) {
        self.session = None;
        self.left = self.length(self.mode);
        self.since = None;
    }

    /// Otro modo, desde el principio y en pausa.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.reset();
    }

    /// Pasa al que sigue sin esperar (un enfoque saltado no suma a hoy).
    pub fn skip(&mut self, now: Instant) {
        self.finish(now, false);
    }

    /// `completed`: el tiempo se cumplió (suma a hoy si era enfoque).
    fn finish(&mut self, now: Instant, completed: bool) -> Mode {
        let ended = self.mode;
        if ended == Mode::Focus {
            self.done += 1;
            if completed {
                let today = day();
                if self.settings.today != today {
                    self.settings.today = today;
                    self.settings.today_done = 0;
                    self.settings.today_secs = 0;
                }
                self.settings.today_done += 1;
                self.settings.today_secs += self.length(Mode::Focus).as_secs();
                self.save();
            }
        }
        let next = match ended {
            Mode::Focus if self.done % self.rounds() == 0 => Mode::Long,
            Mode::Focus => Mode::Short,
            _ => Mode::Focus,
        };
        self.set_mode(next);
        if completed && self.settings.auto_start {
            self.since = Some(now);
        }
        ended
    }

    /// En cada sondeo: si se acabó el tiempo, pasa al siguiente y devuelve el
    /// que terminó, para avisar.
    pub fn tick(&mut self, now: Instant) -> Option<Mode> {
        (self.running() && self.remaining(now).is_zero()).then(|| self.finish(now, true))
    }

    /// El reloj del tab: mientras esté empezado.
    pub fn clock(&self, now: Instant) -> Option<String> {
        self.started().then(|| format(self.remaining(now)))
    }

    /// Cambia los minutos de un modo. Si ese modo no ha empezado, toma el
    /// largo nuevo al tiro.
    pub fn nudge_minutes(&mut self, mode: Mode, delta: i32) {
        let value = match mode {
            Mode::Focus => &mut self.settings.focus_min,
            Mode::Short => &mut self.settings.short_min,
            Mode::Long => &mut self.settings.long_min,
        };
        *value = (*value as i32 + delta).clamp(MINUTES.0 as i32, MINUTES.1 as i32) as u32;
        if mode == self.mode && !self.started() {
            self.reset();
        }
        self.save();
    }

    pub fn nudge_rounds(&mut self, delta: i32) {
        self.settings.rounds = (self.settings.rounds as i32 + delta).clamp(ROUNDS.0 as i32, ROUNDS.1 as i32) as u32;
        self.save();
    }

    pub fn set_auto_start(&mut self, on: bool) {
        self.settings.auto_start = on;
        self.save();
    }

    pub fn set_sound(&mut self, on: bool) {
        self.settings.sound = on;
        self.save();
    }

    pub fn snapshot(&self, now: Instant) -> Snapshot {
        let (today_done, today_dur) = self.today();
        Snapshot {
            mode: self.mode,
            running: self.running(),
            started: self.started(),
            remaining: self.remaining(now),
            progress: self.progress(now),
            round: self.round(),
            rounds: self.rounds(),
            today_done,
            today_secs: today_dur.as_secs(),
            settings: self.settings.clone(),
        }
    }
}

/// «24:13»: los segundos se redondean hacia arriba (en 0 ya terminó).
pub fn format(left: Duration) -> String {
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// «1 h 15 min» o «40 min».
pub fn span(total: Duration) -> String {
    let minutes = total.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_reloj_redondea_hacia_arriba() {
        assert_eq!(format(Duration::from_secs(25 * 60)), "25:00");
        assert_eq!(format(Duration::from_millis(59_400)), "01:00");
        assert_eq!(format(Duration::from_millis(400)), "00:01");
        assert_eq!(format(Duration::ZERO), "00:00");
        assert_eq!(span(Duration::from_secs(75 * 60)), "1 h 15 min");
        assert_eq!(span(Duration::from_secs(40 * 60)), "40 min");
    }

    #[test]
    fn pausar_guarda_lo_que_quedaba() {
        let start = Instant::now();
        let p = Pomodoro::default();
        assert!(!p.started() && p.clock(start).is_none());
        p.toggle(start);
        let later = start + Duration::from_secs(60);
        p.toggle(later);
        assert!(!p.running());
        assert_eq!(p.remaining(later + Duration::from_secs(600)), Duration::from_secs(24 * 60));
        assert_eq!(p.clock(later).as_deref(), Some("24:00"));
    }

    #[test]
    fn cada_cuatro_enfoques_la_pausa_larga() {
        let now = Instant::now();
        let p = Pomodoro::default();
        let mut seen = Vec::new();
        for _ in 0..8 {
            p.skip(now);
            seen.push(p.mode());
        }
        use Mode::*;
        assert_eq!(seen, [Short, Focus, Short, Focus, Short, Focus, Long, Focus]);
    }

    #[test]
    fn al_terminar_pasa_al_siguiente_en_pausa() {
        let start = Instant::now();
        let p = Pomodoro::default();
        p.toggle(start);
        assert_eq!(p.tick(start + Duration::from_secs(60)), None);
        assert_eq!(p.tick(start + Duration::from_secs(25 * 60)), Some(Mode::Focus));
        assert_eq!(p.mode(), Mode::Short);
        assert!(!p.running() && p.round() == 2);
    }

    #[test]
    fn con_arranque_solo_la_pausa_corre() {
        let start = Instant::now();
        let p = Pomodoro::with(Settings { auto_start: true, focus_min: 1, ..Settings::default() });
        p.toggle(start);
        assert_eq!(p.tick(start + Duration::from_secs(60)), Some(Mode::Focus));
        assert!(p.running() && p.mode() == Mode::Short);
    }

    #[test]
    fn empezar_no_pausa_y_un_clon_ve_lo_mismo() {
        let start = Instant::now();
        let p = Pomodoro::default();
        let clon = p.clone();
        p.start(start);
        p.start(start + Duration::from_secs(30));
        assert!(clon.running());
        // Pausar dos veces deja lo mismo que una, y parar reinicia la ronda.
        clon.pause(start + Duration::from_secs(60));
        clon.pause(start + Duration::from_secs(120));
        assert!(!p.running());
        assert_eq!(p.remaining(start + Duration::from_secs(999)), Duration::from_secs(24 * 60));
        p.stop();
        assert!(!p.started());
        assert_eq!(p.remaining(start), Duration::from_secs(25 * 60));
        assert_eq!(p.snapshot(start).mode.key(), "focus");
    }

    #[test]
    fn una_ronda_con_minutos_pedidos_dura_eso_y_no_toca_el_ajuste() {
        let start = Instant::now();
        let p = Pomodoro::default();
        p.start_minutes(start, 10);
        assert!(p.running());
        assert_eq!(p.remaining(start), Duration::from_secs(10 * 60));
        assert_eq!(p.settings().focus_min, 25);
        // Al terminar suma 10 minutos a hoy, no los 25 del ajuste.
        assert_eq!(p.tick(start + Duration::from_secs(10 * 60)), Some(Mode::Focus));
        let (_, today) = p.today();
        assert_eq!(today, Duration::from_secs(10 * 60));
        // Parar una ronda pedida la olvida: vuelve el largo del ajuste (en foco, 25).
        let q = Pomodoro::default();
        q.start_minutes(start, 10);
        q.stop();
        assert_eq!(q.remaining(start), Duration::from_secs(25 * 60));
    }
}
