//! El dictado a la vista en la caja de Atic Code: lo que se va diciendo, donde
//! quedará escrito, y la onda del micrófono en la fila de abajo.
//!
//! La pill dicta y cuenta en qué va (`dictation_link`). El texto se dibuja con la caja
//! porque cambia pocas veces por segundo; la onda corre siempre, así que la caja le
//! deja un hueco (`spinners::wave_slot`) y la dibuja la capa de indicadores.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{canvas, div, fill, point, prelude::*, px, size, Bounds, Context, Div, Hsla, Pixels, SharedString, StyledText, Window};

use super::CodeView;
use crate::dictation_link::{Live, MicPhase};

/// Cada cuánto se mira a la pill: en reposo, y con el dictado en curso (~30 por segundo).
const IDLE_POLL: Duration = Duration::from_millis(200);
const LIVE_POLL: Duration = Duration::from_millis(33);
/// Lo que se espera a que lo dictado llegue a la caja antes de retirar el texto en vivo
/// (si se pegó en otra parte o falló, no se queda).
const LANDING: Duration = Duration::from_millis(700);
/// El alto máximo de la caja, con o sin dictado.
pub(super) const MAX_H: f32 = 240.;

const BAR_W: f32 = 2.5;
const BAR_STEP: f32 = 5.;
const BAR_MIN: f32 = 2.5;
/// Cada cuánto entra una barra nueva.
const BAR_EVERY: Duration = Duration::from_millis(66);
const MAX_BARS: usize = 240;

/// El dictado como lo ve la caja.
#[derive(Default)]
pub(super) struct Mic {
    pub phase: MicPhase,
    confirmed: String,
    volatile: String,
    started: Option<Instant>,
    /// Los segundos que muestra el contador.
    secs: u64,
    /// Terminó y lo dicho todavía no llega a la caja.
    ended: Option<Instant>,
    landed: bool,
    /// El alto del texto en vivo en el último cuadro.
    height: std::rc::Rc<Cell<f32>>,
}

impl Mic {
    /// Toma lo último de la pill. `true` si hay algo que volver a dibujar en la caja.
    fn sync(&mut self, live: &Live, now: Instant) -> bool {
        let mut changed = self.phase != live.phase;
        if changed {
            match live.phase {
                MicPhase::Listening => {
                    self.height.set(0.);
                    *self = Self { started: Some(now), height: self.height.clone(), ..Self::default() };
                }
                MicPhase::Idle => self.ended = Some(now),
                MicPhase::Transcribing => {}
            }
            self.phase = live.phase;
        }
        if live.phase != MicPhase::Idle && (self.confirmed != live.confirmed || self.volatile != live.volatile) {
            self.confirmed = live.confirmed.clone();
            self.volatile = live.volatile.clone();
            changed = true;
        }
        if live.phase == MicPhase::Listening {
            let secs = self.started.map(|at| now.duration_since(at).as_secs()).unwrap_or(0);
            changed |= secs != self.secs;
            self.secs = secs;
        }
        if self.ended.is_some_and(|at| now.duration_since(at) >= LANDING) {
            self.ended = None;
            changed = true;
        }
        changed
    }

    /// Algo cambió en la caja: si ya se terminó de hablar, es lo dictado que llegó.
    pub fn text_changed(&mut self) {
        if self.phase != MicPhase::Listening {
            self.landed = true;
        }
    }

    pub fn active(&self) -> bool {
        self.phase != MicPhase::Idle
    }

    /// Si la caja muestra el texto en vivo.
    pub fn shows_text(&self) -> bool {
        !self.landed && (self.active() || (self.ended.is_some() && self.has_text()))
    }

    fn has_text(&self) -> bool {
        !(self.confirmed.trim().is_empty() && self.volatile.trim().is_empty())
    }

    pub fn clock(&self) -> String {
        format!("{}:{:02}", self.secs / 60, self.secs % 60)
    }

    pub fn height(&self) -> f32 {
        self.height.get()
    }

    /// Lo que se va diciendo: lo confirmado con el color del texto y lo provisorio más
    /// tenue. Sin texto todavía, en qué va.
    pub fn text(&self, ink: Hsla, muted: Hsla) -> Div {
        let line = if self.has_text() {
            let confirmed = self.confirmed.trim_start();
            let volatile = if confirmed.is_empty() { self.volatile.trim_start() } else { self.volatile.as_str() };
            let split = confirmed.len();
            let text = SharedString::from(format!("{confirmed}{volatile}"));
            let len = text.len();
            StyledText::new(text).with_highlights((split < len).then(|| (split..len, gpui::HighlightStyle { color: Some(muted), ..Default::default() })))
        } else {
            let key = if self.phase == MicPhase::Transcribing { "pill.dictation.phaseTranscribing" } else { "pill.code.view.dictateSpeak" };
            StyledText::new(crate::i18n::t(key))
        };
        let height = self.height.clone();
        div()
            .relative()
            .flex_none()
            .w_full()
            .text_color(if self.has_text() { ink } else { muted })
            .child(line)
            .child(
                canvas(
                    move |bounds, window, _| {
                        let measured = f32::from(bounds.size.height);
                        // El alto de la caja sale de este: si cambió, otro cuadro.
                        if (height.replace(measured) - measured).abs() > 0.5 {
                            gpui_m3::motion::request_animation_frame(window);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    }
}

impl CodeView {
    /// Sigue el dictado de la pill: redibuja la caja solo si cambió algo suyo y, con el
    /// micrófono abierto, mueve la onda en su capa.
    pub(super) fn watch_mic(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut every = IDLE_POLL;
            let opened = Instant::now();
            loop {
                cx.background_executor().timer(every).await;
                let live = if demo() { demo_live(opened.elapsed().as_secs_f32()) } else { crate::dictation_link::live() };
                let alive = this.update(cx, |view, cx| {
                    let was = view.mic.active();
                    let now = Instant::now();
                    if view.mic.sync(&live, now) {
                        cx.notify();
                    }
                    if view.mic.active() {
                        if !was {
                            WAVE.with(|wave| wave.borrow_mut().clear());
                        }
                        let level = if live.phase == MicPhase::Listening { live.level } else { 0. };
                        WAVE.with(|wave| wave.borrow_mut().hear(level, now));
                        if let Some(sections) = view.sections.as_ref() {
                            sections.spinners.update(cx, |_, cx| cx.notify());
                        }
                    }
                    view.mic.active() || view.mic.ended.is_some()
                });
                match alive {
                    Ok(busy) => every = if busy { LIVE_POLL } else { IDLE_POLL },
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    /// El micrófono de la caja: empieza o termina el dictado en la pill, que pega lo
    /// dicho donde está el foco (la caja). Si falta configurarlo, la pill abre Ajustes.
    pub(super) fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_composer(window, cx);
        let Some(request) = crate::dictation_link::request() else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::dictation_link::CLAIM_WAIT).await;
            if crate::dictation_link::unclaimed(&request) {
                let _ = this.update(cx, |view, cx| view.show_toast(crate::i18n::t("pill.code.view.dictateNoPill"), cx));
            }
        })
        .detach();
    }
}

/// `CODE_MIC=1`: un dictado de mentira, sin micrófono y aunque la ventana esté atrás, para
/// revisar la caja con una captura.
pub(super) fn demo() -> bool {
    static DEMO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEMO.get_or_init(|| std::env::var_os("CODE_MIC").is_some())
}

fn demo_live(secs: f32) -> Live {
    const SAID: &str = "Quiero que revises el módulo de compartir mouse y me digas qué falta para que funcione bien entre dos equipos, sobre todo cuando alguien toma el control desde el otro lado y la conexión se corta a mitad de camino";
    let words: Vec<&str> = SAID.split_inclusive(' ').collect();
    let heard = (((secs - 2.).max(0.) * 4.) as usize).min(words.len());
    let sure = heard.saturating_sub(3);
    let voice = (secs * 7.).sin().abs() * (secs * 1.7).sin().abs() * (0.6 + 0.4 * (secs * 23.).sin().abs());
    Live { phase: MicPhase::Listening, level: 0.01 + 0.3 * voice, confirmed: words[..sure].concat(), volatile: words[sure..heard].concat() }
}

/// La historia del nivel: la última barra es lo que se oye ahora.
#[derive(Default)]
struct Wave {
    bars: VecDeque<f32>,
    pushed: Option<Instant>,
}

impl Wave {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn hear(&mut self, level: f32, now: Instant) {
        // La voz normal ronda 0,1–0,3: se sube para que la onda use todo el alto.
        let level = (level * 3.).clamp(0., 1.).powf(0.7);
        if self.pushed.is_none_or(|at| now.duration_since(at) >= BAR_EVERY) {
            self.bars.push_back(level);
            self.pushed = Some(now);
            if self.bars.len() > MAX_BARS {
                self.bars.pop_front();
            }
        } else if let Some(last) = self.bars.back_mut() {
            *last = last.max(level);
        }
    }
}

thread_local! {
    static WAVE: RefCell<Wave> = RefCell::default();
}

/// La onda, de derecha a izquierda: entra por el lado del micrófono y se apaga hacia el
/// modelo. Sin nada que mostrar todavía, una línea de puntos.
pub(super) fn paint_wave(bounds: Bounds<Pixels>, color: Hsla, still: bool, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let count = (width / BAR_STEP).floor() as usize;
    WAVE.with(|wave| {
        let wave = wave.borrow();
        // Cuánto avanzó la barra que está entrando: la onda se desliza en vez de saltar.
        let slide = match wave.pushed {
            Some(at) if !still => (at.elapsed().as_secs_f32() / BAR_EVERY.as_secs_f32()).min(1.),
            _ => 1.,
        };
        for index in 0..count {
            let x = width - BAR_W - (index as f32 + slide - 1.) * BAR_STEP;
            if x < 0. || x + BAR_W > width {
                continue;
            }
            let level = wave.bars.len().checked_sub(index + 1).and_then(|at| wave.bars.get(at)).copied().unwrap_or(0.);
            // La más nueva crece mientras entra.
            let level = if index == 0 { level * slide } else { level };
            let bar = BAR_MIN + (height - BAR_MIN) * level;
            let fade = (x / (width * 0.35).max(1.)).clamp(0., 1.);
            let alpha = (0.35 + 0.65 * level.sqrt()) * fade;
            let origin = bounds.origin + point(px(x), px((height - bar) / 2.));
            window.paint_quad(fill(Bounds::new(origin, size(px(BAR_W), px(bar))), color.opacity(alpha)).corner_radii(px(BAR_W / 2.)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(phase: MicPhase, confirmed: &str) -> Live {
        Live { phase, confirmed: confirmed.into(), ..Default::default() }
    }

    #[test]
    fn el_texto_en_vivo_se_queda_hasta_que_llega_a_la_caja() {
        let mut mic = Mic::default();
        let at = Instant::now();
        assert!(!mic.shows_text());
        assert!(mic.sync(&live(MicPhase::Listening, ""), at));
        assert!(mic.shows_text());
        assert!(mic.sync(&live(MicPhase::Listening, "hola"), at));
        assert!(!mic.sync(&live(MicPhase::Listening, "hola"), at), "sin cambios no se redibuja");
        // Escribir mientras se habla no lo esconde.
        mic.text_changed();
        assert!(mic.shows_text());
        mic.sync(&live(MicPhase::Transcribing, "hola"), at);
        mic.sync(&Live::default(), at);
        assert!(mic.shows_text(), "terminó, pero todavía no se pega");
        mic.text_changed();
        assert!(!mic.shows_text());
        // El siguiente dictado parte limpio.
        mic.sync(&live(MicPhase::Listening, ""), at);
        assert!(mic.shows_text() && !mic.has_text());
    }

    #[test]
    fn si_no_llega_a_la_caja_se_retira_solo() {
        let mut mic = Mic::default();
        let at = Instant::now();
        mic.sync(&live(MicPhase::Listening, "hola"), at);
        mic.sync(&Live::default(), at);
        assert!(mic.sync(&Live::default(), at + LANDING));
        assert!(!mic.shows_text());
    }

    #[test]
    fn la_onda_suma_una_barra_cada_tanto() {
        let mut wave = Wave::default();
        let at = Instant::now();
        wave.hear(0., at);
        wave.hear(0.2, at + BAR_EVERY / 2);
        assert_eq!(wave.bars.len(), 1);
        assert!(wave.bars[0] > 0.5);
        wave.hear(0., at + BAR_EVERY);
        assert_eq!(wave.bars.len(), 2);
    }
}
