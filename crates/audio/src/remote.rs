//! Micrófono remoto: paquetes Opus que llegan por la red (el celular).
//!
//! El celular manda Opus de 48 kHz mono en paquetes de 20 ms. La red, la
//! ventana de Atic y Android viven fuera de este crate; acá están el registro
//! del micrófono, el buffer de jitter, el decodificador y la pista de reunión.
//!
//! Uso:
//!
//! ```ignore
//! let mic = atic_audio::remote::register("celular-alex", "Celular de Alex");
//! mic.push(seq, pts_us, &opus_bytes); // desde el hilo de red; no bloquea
//! mic.set_muted(true);
//! // Con `mic_device_id = "remote:celular-alex"` en `CaptureConfig`,
//! // `CaptureSession` graba ese micrófono igual que uno local.
//! ```
//!
//! Mientras el [`RemoteMic`] vive, su entrada aparece en
//! [`crate::list_input_devices`] con id `remote:<id>` y en
//! [`crate::monitor_inputs`] con su nivel. Al soltarlo desaparece; registrar
//! de nuevo el mismo id reemplaza al anterior (soltar el viejo no borra al
//! nuevo).
//!
//! El buffer de jitter guarda los paquetes tal como llegaron y los entrega en
//! orden para decodificarlos en secuencia (el estado de Opus no sobrevive
//! decodificar desordenado). Objetivo inicial de demora de reproducción:
//! 60 ms; sube con el jitter medido hasta 200 ms y vuelve a bajar cuando la
//! red se estabiliza. Un hueco corto se cubre con PLC de Opus (paquete vacío
//! al decodificador); un hueco largo se salta de una y la pista del WAV se
//! rellena con silencio al ubicar el bloque siguiente por su `pts`.
//!
//! Deriva entre relojes y compensación: el `pts` viene del reloj del celular
//! y la llegada del reloj del PC; si derivan (50 ppm son 180 ms por hora), ni
//! la posición en el WAV ni la reproducción pueden salir solo del `pts`
//! anclado al primer paquete. Por eso el buffer estima el tránsito
//! (llegada − `pts`) por ventanas de ~20 s y guarda el mínimo de cada ventana
//! (el mínimo no lo mueven el jitter ni las colas pasajeras). Cuando ese
//! mínimo se aparta del ancla más de ~20 ms, corrige el ancla de reproducción
//! (la demora de reproducción se mantiene cerca del objetivo aunque el
//! celular genere más rápido o más lento que el PC) y, de a poco (máx. 10 ms
//! por ventana), el ancla de posición de la sesión: ese es el error que
//! quedaría si no se corrigiera, acotado por diseño bajo los 50 ms. Un
//! escalón brusco del mínimo entre ventanas (p. ej. la demora de red sube
//! 150 ms y queda ahí) se toma como cambio de red, no de reloj: el ancla de
//! reproducción se desplaza con él, pero la de posición no se mueve (la
//! captura no se corrió; solo llegó más tarde), solo se re-basela su
//! referencia. Una limitación honesta: una subida de la demora mínima
//! *gradual* durante muchas ventanas es indistinguible de una deriva de
//! reloj solo con el mínimo de tránsito, y se corregirá como si fuera deriva.
//!
//! Compensación de la demora en la pista de reunión: el primer paquete de la
//! sesión ancla su `pts` a la hora de llegada menos la demora objetivo del
//! buffer menos un cuadro (20 ms). Así la demora del buffer (60–200 ms) no
//! desplaza la pista y el error que queda es la demora de red de un camino
//! (en una red local, bastante menor que 50 ms), más la deriva residual entre
//! correcciones del párrafo anterior.
//!
//! Un solo consumidor saca paquetes del buffer: la sesión de reunión tiene
//! prioridad. Mientras hay una sesión activa sobre un id, el monitor no toca
//! el buffer y solo lee el nivel ya decodificado por la sesión; al terminar,
//! retoma limpio (buffer y decodificador nuevos). Una segunda sesión sobre
//! el mismo id mientras la primera está activa falla con un error claro, en
//! vez de robarle paquetes: un micrófono, una sesión.
//!
//! Si el buffer llega al tope sin consumidor (nadie reproduciendo), se bota
//! el paquete más viejo y se acepta el nuevo, ajustando el próximo `seq`
//! esperado: nunca queda 1 s de audio viejo esperando. Tanto la sesión como
//! el monitor parten con el buffer limpio al adjuntarse.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{
    pcm16_spec, spawn_writer, AudioError, AudioTapChunk, CaptureEvent, CaptureTrack,
    InputDeviceInfo, LevelMeter, NoiseLevel, Stage, TimedBuffer, TrackFile,
};
use crate::noise::MicNoiseProcessor;
use std::sync::mpsc::SyncSender;

/// Tasa del micrófono remoto (la que manda el celular).
pub const SAMPLE_RATE: u32 = 48_000;
/// El micrófono remoto es mono.
pub const CHANNELS: u16 = 1;
/// Duración nominal de un paquete, en ms (20 ms según el celular).
pub const FRAME_MS: u64 = 20;
/// Muestras por paquete nominal a 48 kHz.
pub const FRAME_SAMPLES: usize = 960;
/// Prefijo del id de dispositivo de un micrófono remoto.
pub const DEVICE_PREFIX: &str = "remote:";

const FRAME_DUR: Duration = Duration::from_millis(FRAME_MS);
/// Paquete Opus más grande que aceptamos (Opus topa cerca de 1275 bytes;
/// esto deja paquetes compuestos sin abrir la puerta a basura sin tope).
const MAX_PACKET_BYTES: usize = 4096;
/// Tope de paquetes en el buffer, pase lo que pase.
const MAX_BUFFERED_PACKETS: usize = 50;
/// Tope de bytes en el buffer, pase lo que pase.
const MAX_BUFFERED_BYTES: usize = MAX_BUFFERED_PACKETS * MAX_PACKET_BYTES;
/// Demora de reproducción inicial.
const TARGET_MIN_MS: f64 = 60.0;
/// Demora de reproducción máxima.
const TARGET_MAX_MS: f64 = 200.0;
/// Huecos de hasta este largo se cubren con PLC; más largo, salto y silencio.
const PLC_MAX_GAP: i64 = 3;
/// Un salto de `pts` mayor que esto se toma como reinicio del emisor.
const PTS_RESYNC_US: u64 = 2_000_000;
/// Para detectar reinicio también hace falta que el `seq` retroceda esto.
const SEQ_REGRESSION: i64 = 20;
/// Un `seq` adelantado más que esto (1 minuto) abre una época nueva: rellenar el hueco
/// con silencio dejaría a un emisor con fallas escribir horas de WAV de una vez.
const SEQ_MAX_AHEAD: i64 = 3_000;
/// Muestra máxima de entrada al decodificar (120 ms a 48 kHz).
const DECODE_CAPACITY: usize = 5_760;
/// Ventana de estimación del tránsito mínimo (llegada − pts).
const TRANSIT_WINDOW: Duration = Duration::from_secs(20);
/// Desviación del mínimo de tránsito que gatilla corregir las anclas.
const TRANSIT_THRESHOLD_US: i128 = 20_000;
/// Corrección máxima del ancla de posición por ventana (500 ppm por ventana):
/// lo gradual se sigue, un escalón no corre la pista.
const POSITION_MAX_PER_WINDOW_US: i64 = 10_000;
/// Salto del mínimo entre ventanas que se lee como escalón de red: más que
/// esto en una ventana (~30 ms en 20 s, 1500 ppm) no es deriva de reloj
/// plausible, es un cambio de la demora de red.
const NETWORK_STEP_US: i128 = 30_000;

// ---------------------------------------------------------------------------
// Buffer de jitter (puro: entra seq/pts/llegada, sale en orden; reloj inyectado)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Packet {
    Real {
        pts_us: u64,
        opus: Vec<u8>,
    },
}

/// Resultado de empujar un paquete al buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// Quedó en el buffer.
    Accepted,
    /// Mismo `seq` ya presente.
    Duplicate,
    /// Ya se reprodujo ese `seq` (llegó tarde de verdad).
    TooLate,
    /// Vacío o más grande que el tope: basura.
    Garbage,
    /// El emisor reinició (`seq`/`pts` saltaron): se resincronizó y hay que
    /// resetear el decodificador antes del próximo paquete.
    Restarted,
}

/// Lo que el buffer entrega cuando toca reproducir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playout {
    /// Paquete real: a decodificar.
    Packet {
        /// `seq` tal como llegó.
        seq: u32,
        /// `seq` extendido (sin vuelta de u32).
        seq_ext: i64,
        pts_us: u64,
        opus: Vec<u8>,
    },
    /// Hueco corto: cubrir con PLC (`seq`/`pts` predichos).
    Plc {
        seq: u32,
        seq_ext: i64,
        pts_us: u64,
    },
    /// Hueco largo: no se manda nada (la pista se rellena con silencio) y la
    /// reproducción sigue en `resume_seq_ext`.
    Silence {
        seq: u32,
        seq_ext: i64,
        pts_us: u64,
        resume_seq: u32,
        resume_seq_ext: i64,
    },
}

/// Buffer de jitter puro y testeable.
///
/// Guarda paquetes Opus sin decodificar (decodificar desordenado rompe el
/// estado de Opus) y los entrega en orden según la hora de reproducción
/// teórica de cada `seq`. Todos los instantes son `Duration` de un reloj que
/// inyecta quien llama, así los tests no dependen del tiempo real.
///
/// La demora objetivo parte en 60 ms, sube con el jitter medido (variación
/// del intervalo entre llegadas respecto del intervalo entre `pts`, solo en
/// paquetes consecutivos en orden) con tope de 200 ms, y baja sola cuando las
/// llegadas vuelven a ser parejas (el promedio móvil decae con cada muestra
/// buena). Además estima el tránsito (llegada − `pts`) por ventanas de ~20 s
/// y corrige las anclas de reproducción y de posición cuando el mínimo de
/// tránsito se aparta > ~20 ms (ver `note_transit` y la doc del módulo): sin
/// eso, un celular 100 ppm más rápido llenaría el buffer en horas y la pista
/// se correría 360 ms por hora. El salto de `pts` mayor a 2 s, o un `seq` que
/// retrocede mucho con el `pts` también retrocedido, se toma como reinicio
/// del celular: se borra el buffer, se reancla y se marca reset del
/// decodificador. Con el buffer al tope se bota el paquete más viejo, nunca
/// el nuevo.
pub struct JitterBuffer {
    packets: BTreeMap<i64, Packet>,
    buffered_bytes: usize,
    /// Próximo `seq` (extendido) a reproducir.
    next_seq: Option<i64>,
    /// `seq` extendido ya reproducidos hasta el mayor visto (para desenvolver).
    highest_seq: Option<i64>,
    /// Ancla: primer paquete de la época actual (seq, llegada, pts).
    /// (seq, llegada en µs con signo, pts). Con signo a propósito: corregir
    /// la deriva puede correr la llegada del ancla antes del cero del reloj.
    anchor: Option<(i64, i128, u64)>,
    /// Último reproducido (seq extendido, pts), para predecir y detectar reinicio.
    last_played: Option<(i64, u64)>,
    /// Último paquete aceptado en orden de llegada, para medir jitter.
    last_push: Option<(i64, Duration, u64)>,
    /// Estimación de jitter en ms (promedio móvil exponencial).
    jitter_ms: f64,
    decoder_reset_pending: bool,
    /// Ventana actual de tránsito: inicio (llegada), mínimo visto y el
    /// mínimo de la ventana anterior (para detectar escalones de red).
    transit_window_start: Option<Duration>,
    transit_window_min_us: Option<i128>,
    transit_prev_window_min_us: Option<i128>,
    /// Referencia de tránsito del ancla de posición: el mínimo de tránsito
    /// con el que la posición dejó de corregirse la última vez.
    position_transit_us: Option<i128>,
    /// Corrección de posición acumulada pendiente de que la tome el
    /// consumidor (µs, con signo): hay que sumarla a su ancla de sesión.
    position_shift_pending_us: i64,
}

/// Desenvuelve un `seq` u32 cerca de una referencia ya extendida.
fn unwrap_seq(seq: u32, reference_ext: i64) -> i64 {
    let diff = seq.wrapping_sub(reference_ext as u32) as i32;
    reference_ext + i64::from(diff)
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            packets: BTreeMap::new(),
            buffered_bytes: 0,
            next_seq: None,
            highest_seq: None,
            anchor: None,
            last_played: None,
            last_push: None,
            jitter_ms: 0.0,
            decoder_reset_pending: false,
            transit_window_start: None,
            transit_window_min_us: None,
            transit_prev_window_min_us: None,
            position_transit_us: None,
            position_shift_pending_us: 0,
        }
    }

    /// Demora de reproducción objetivo actual (60–200 ms).
    pub fn target_delay(&self) -> Duration {
        let ms = (TARGET_MIN_MS + self.jitter_ms).clamp(TARGET_MIN_MS, TARGET_MAX_MS);
        Duration::from_millis(ms.round() as u64)
    }

    pub fn buffered_len(&self) -> usize {
        self.packets.len()
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    /// Próximo `seq` esperado, tal como llegó (con vuelta incluida).
    pub fn next_expected(&self) -> Option<u32> {
        self.next_seq.map(|s| s as u32)
    }

    /// `true` una sola vez después de un reinicio/vaciado: hay que resetear
    /// el decodificador antes de decodificar el próximo paquete.
    pub fn take_decoder_reset(&mut self) -> bool {
        let pending = self.decoder_reset_pending;
        self.decoder_reset_pending = false;
        pending
    }

    /// Vacía todo y pide reset del decodificador.
    pub fn reset(&mut self) {
        let _ = self.take_decoder_reset();
        *self = Self::new();
        self.decoder_reset_pending = true;
    }

    fn predicted_pts(&self, seq_ext: i64) -> Option<u64> {
        if let Some((anchor_seq, _, anchor_pts)) = self.anchor {
            let diff = (seq_ext - anchor_seq) as i128 * (FRAME_MS as i128 * 1_000);
            let pts = anchor_pts as i128 + diff;
            return u64::try_from(pts).ok();
        }
        self.last_played.map(|(seq, pts)| {
            let diff = (seq_ext - seq) as i128 * (FRAME_MS as i128 * 1_000);
            (pts as i128 + diff).max(0) as u64
        })
    }

    fn due_at(&self, seq_ext: i64) -> Option<Duration> {
        let (anchor_seq, anchor_arrival_us, _) = self.anchor?;
        let offset_us = (seq_ext - anchor_seq) as i128 * (FRAME_MS as i128 * 1_000);
        let due_us = anchor_arrival_us + offset_us + self.target_delay().as_micros() as i128;
        Some(Duration::from_micros(due_us.max(0) as u64))
    }

    /// Tránsito de un paquete: llegada (reloj del PC) − `pts` (reloj del
    /// celular), en µs con signo. Su mínimo por ventana sigue la deriva entre
    /// relojes sin que lo mueva el jitter de caminos individuales.
    fn transit_us(arrival_us: i128, pts_us: u64) -> i128 {
        arrival_us - pts_us as i128
    }

    /// Toma la corrección de posición acumulada (µs con signo) para que el
    /// consumidor la sume a su ancla de sesión. 0 = nada nuevo.
    pub fn take_position_shift(&mut self) -> i64 {
        let shift = self.position_shift_pending_us;
        self.position_shift_pending_us = 0;
        shift
    }

    /// Abre época de tránsito con este paquete (primer paquete o reinicio).
    fn transit_begin(&mut self, arrival: Duration, pts_us: u64) {
        let transit = Self::transit_us(arrival.as_micros() as i128, pts_us);
        self.transit_window_start = Some(arrival);
        self.transit_window_min_us = Some(transit);
        self.transit_prev_window_min_us = None;
        self.position_transit_us = Some(transit);
        self.position_shift_pending_us = 0;
    }

    /// Registra el tránsito de un paquete aceptado y, al cerrar cada ventana
    /// de ~20 s, corrige las anclas si el mínimo se apartó > ~20 ms:
    ///
    /// - Reproducción: el ancla se desplaza por todo el apartamiento, así la
    ///   ocupación del buffer vuelve al objetivo aunque el celular genere
    ///   más rápido o más lento que el PC, o la demora de red cambie para
    ///   siempre. El salto se siente como un hueco (silencio) o una ráfaga
    ///   corta, no como un atraso acumulado.
    /// - Posición: de a poco, máx. `POSITION_MAX_PER_WINDOW_US` por ventana,
    ///   y solo si el cambio fue gradual. Si el mínimo saltó > 30 ms entre
    ///   ventanas (escalón de red), la referencia se re-basela sin mover la
    ///   posición: la captura no se corrió, solo llegó más tarde.
    fn note_transit(&mut self, arrival: Duration, pts_us: u64) {
        let transit = Self::transit_us(arrival.as_micros() as i128, pts_us);
        let Some(window_start) = self.transit_window_start else {
            self.transit_begin(arrival, pts_us);
            return;
        };
        if arrival.saturating_sub(window_start) < TRANSIT_WINDOW {
            let min = self.transit_window_min_us.get_or_insert(transit);
            *min = (*min).min(transit);
            return;
        }

        // Ventana cerrada: se evalúa su mínimo y se abre una nueva con este
        // paquete como primera muestra.
        let window_min = self.transit_window_min_us.take().unwrap_or(transit);
        let step = self
            .transit_prev_window_min_us
            .map(|prev| window_min.abs_diff(prev));
        self.transit_prev_window_min_us = Some(window_min);
        self.transit_window_start = Some(arrival);
        self.transit_window_min_us = Some(transit);

        let Some((_, anchor_arrival_us, anchor_pts)) = self.anchor else {
            return;
        };
        let playback_transit = Self::transit_us(anchor_arrival_us, anchor_pts);
        let playback_diff = window_min - playback_transit;
        if playback_diff.abs() > TRANSIT_THRESHOLD_US {
            if let Some((_, ref mut arr, _)) = self.anchor {
                *arr += playback_diff;
            }
        }

        let Some(position_transit) = self.position_transit_us else {
            self.position_transit_us = Some(window_min);
            return;
        };
        let position_diff = window_min - position_transit;
        if position_diff.abs() <= TRANSIT_THRESHOLD_US {
            return;
        }
        if step.is_some_and(|delta| delta > NETWORK_STEP_US as u128) {
            // Escalón de red: la reproducción ya se desplazó arriba; la
            // posición no se mueve, solo se re-basela su referencia.
            self.position_transit_us = Some(window_min);
        } else {
            // Deriva gradual: corrección de a poco, como mucho por ventana.
            let apply = position_diff.clamp(
                -(POSITION_MAX_PER_WINDOW_US as i128),
                POSITION_MAX_PER_WINDOW_US as i128,
            ) as i64;
            self.position_shift_pending_us = self
                .position_shift_pending_us
                .saturating_add(apply);
            self.position_transit_us = Some(position_transit + apply as i128);
        }
    }

    /// Reinicio del emisor: se borra el buffer y este paquete abre época nueva.
    fn resync(&mut self, seq_ext: i64, pts_us: u64, opus: &[u8], arrival: Duration) -> PushOutcome {
        self.packets.clear();
        self.buffered_bytes = opus.len();
        self.next_seq = Some(seq_ext);
        self.highest_seq = Some(seq_ext);
        self.anchor = Some((seq_ext, arrival.as_micros() as i128, pts_us));
        self.last_played = None;
        self.last_push = Some((seq_ext, arrival, pts_us));
        self.jitter_ms = 0.0;
        self.decoder_reset_pending = true;
        self.transit_begin(arrival, pts_us);
        self.packets.insert(
            seq_ext,
            Packet::Real {
                pts_us,
                opus: opus.to_vec(),
            },
        );
        PushOutcome::Restarted
    }

    /// Empuja un paquete recibido a las `arrival` (reloj inyectado).
    pub fn push(
        &mut self,
        seq: u32,
        pts_us: u64,
        opus: &[u8],
        arrival: Duration,
    ) -> PushOutcome {
        if opus.is_empty() || opus.len() > MAX_PACKET_BYTES {
            return PushOutcome::Garbage;
        }
        if self.packets.contains_key(&(self
            .highest_seq
            .map(|h| unwrap_seq(seq, h))
            .unwrap_or(seq as i64)))
        {
            return PushOutcome::Duplicate;
        }

        let Some(highest) = self.highest_seq else {
            // Primer paquete de la época: ancla todo.
            let seq_ext = seq as i64;
            self.highest_seq = Some(seq_ext);
            self.next_seq = Some(seq_ext);
            self.anchor = Some((seq_ext, arrival.as_micros() as i128, pts_us));
            self.last_push = Some((seq_ext, arrival, pts_us));
            self.transit_begin(arrival, pts_us);
            self.buffered_bytes += opus.len();
            self.packets.insert(
                seq_ext,
                Packet::Real {
                    pts_us,
                    opus: opus.to_vec(),
                },
            );
            return PushOutcome::Accepted;
        };

        let seq_ext = unwrap_seq(seq, highest);
        let next = self.next_seq.unwrap_or(seq_ext);

        // Reinicio del celular: el `seq` retrocede mucho (más que cualquier
        // reordenamiento posible con 200 ms de demora) y el `pts` también
        // retrocede respecto del último reproducido.
        if seq_ext + SEQ_REGRESSION < next {
            let previous_pts = self
                .last_played
                .map(|(_, pts)| pts)
                .or_else(|| self.predicted_pts(next));
            if previous_pts.is_some_and(|prev| pts_us.saturating_add(400_000) < prev) {
                return self.resync(seq_ext, pts_us, opus, arrival);
            }
        }
        if seq_ext > highest + SEQ_MAX_AHEAD {
            return self.resync(seq_ext, pts_us, opus, arrival);
        }
        // Reinicio del celular: el `pts` salta lejos de lo predicho.
        if let Some(predicted) = self.predicted_pts(seq_ext) {
            let pts_jump = predicted.abs_diff(pts_us);
            let seq_regressed = seq_ext + SEQ_REGRESSION < next
                && pts_us.saturating_add(1_000_000) < predicted;
            if pts_jump > PTS_RESYNC_US && seq_ext >= next {
                return self.resync(seq_ext, pts_us, opus, arrival);
            }
            if seq_regressed && pts_jump > 1_000_000 {
                return self.resync(seq_ext, pts_us, opus, arrival);
            }
        }

        if seq_ext < next {
            // Antes de reproducir el primer paquete, un seq menor es solo
            // reordenamiento de la red: se reancla la reproducción ahí.
            if self.last_played.is_none() {
                self.next_seq = Some(seq_ext);
            } else {
                return PushOutcome::TooLate;
            }
        }
        if self.packets.contains_key(&seq_ext) {
            return PushOutcome::Duplicate;
        }

        self.update_jitter(seq_ext, arrival, pts_us);
        self.note_transit(arrival, pts_us);
        // Tope alcanzado sin consumidor: se bota el paquete más viejo (y se
        // ajusta el próximo esperado) y se acepta el nuevo. Nunca queda
        // audio viejo de hasta 1 s esperando al consumidor.
        while self.packets.len() >= MAX_BUFFERED_PACKETS
            || self.buffered_bytes + opus.len() > MAX_BUFFERED_BYTES
        {
            let Some((oldest, Packet::Real { opus: old_opus, .. })) = self.packets.pop_first()
            else {
                break;
            };
            self.buffered_bytes = self.buffered_bytes.saturating_sub(old_opus.len());
            if let Some(next) = self.next_seq {
                if oldest >= next {
                    self.next_seq = Some(oldest + 1);
                }
            }
        }
        if seq_ext > highest {
            self.highest_seq = Some(seq_ext);
        }
        self.buffered_bytes += opus.len();
        self.packets.insert(
            seq_ext,
            Packet::Real {
                pts_us,
                opus: opus.to_vec(),
            },
        );
        PushOutcome::Accepted
    }

    /// Jitter = cuánto se apartó el intervalo de llegada del intervalo de
    /// `pts`, solo entre paquetes consecutivos recibidos en orden (una
    /// muestra desordenada no dice nada de la red).
    fn update_jitter(&mut self, seq_ext: i64, arrival: Duration, pts_us: u64) {
        if let Some((prev_seq, prev_arrival, prev_pts)) = self.last_push {
            if seq_ext == prev_seq + 1 && pts_us >= prev_pts {
                let arrival_ms = arrival.as_millis() as i64 - prev_arrival.as_millis() as i64;
                let pts_ms = ((pts_us - prev_pts) / 1_000) as i64;
                let sample = (arrival_ms - pts_ms).unsigned_abs() as f64;
                self.jitter_ms = self.jitter_ms * 0.75 + sample * 0.25;
            }
        }
        self.last_push = Some((seq_ext, arrival, pts_us));
    }

    /// Entrega lo que vence a las `now` (reloj inyectado), en orden.
    /// `None` = todavía no toca nada (o no hay nada que reproducir).
    pub fn pop_due(&mut self, now: Duration) -> Option<Playout> {
        let next = self.next_seq?;
        let due = self.due_at(next)?;
        if now < due {
            return None;
        }
        let lowest = *self.packets.keys().next()?;
        if lowest < next {
            // Paquete ya reproducido que quedó (no debiera pasar): se bota.
            if let Some(Packet::Real { opus, .. }) = self.packets.remove(&lowest) {
                self.buffered_bytes = self.buffered_bytes.saturating_sub(opus.len());
            }
            return self.pop_due(now);
        }

        let pts = self.predicted_pts(next).unwrap_or(0);

        if lowest == next {
            if let Some(Packet::Real { pts_us, opus }) = self.packets.remove(&next) {
                self.buffered_bytes = self.buffered_bytes.saturating_sub(opus.len());
                self.last_played = Some((next, pts_us));
                self.next_seq = Some(next + 1);
                // Con llegadas parejas la estimación decae y la demora baja.
                self.jitter_ms *= 0.98;
                return Some(Playout::Packet {
                    seq: next as u32,
                    seq_ext: next,
                    pts_us,
                    opus,
                });
            }
            return None;
        }

        // Falta el próximo paquete y ya vencía su turno.
        if lowest - next > PLC_MAX_GAP {
            // Hueco largo: salto de una; la pista se rellena con silencio.
            self.next_seq = Some(lowest);
            self.last_played = Some((
                lowest - 1,
                pts.saturating_add(((lowest - 1 - next) as u64).saturating_mul(FRAME_MS * 1_000)),
            ));
            return Some(Playout::Silence {
                seq: next as u32,
                seq_ext: next,
                pts_us: pts,
                resume_seq: lowest as u32,
                resume_seq_ext: lowest,
            });
        }
        // Hueco corto: PLC para esta ranura.
        self.last_played = Some((next, pts));
        self.next_seq = Some(next + 1);
        Some(Playout::Plc {
            seq: next as u32,
            seq_ext: next,
            pts_us: pts,
        })
    }
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Decodificador (libopus estático vía el crate `opus`)
// ---------------------------------------------------------------------------

/// Decodificador Opus a 48 kHz mono. Un paquete basura devuelve silencio de
/// un cuadro nominal: nunca paniquea ni devuelve error a quien llama.
pub struct OpusDecoderWrap {
    inner: Option<opus::Decoder>,
}

impl OpusDecoderWrap {
    pub fn new() -> Self {
        Self {
            inner: opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).ok(),
        }
    }

    pub fn reset(&mut self) {
        if let Some(decoder) = &mut self.inner {
            let _ = decoder.reset_state();
        }
    }

    /// Decodifica un paquete a f32 mono. Basura ⇒ silencio de 960 muestras.
    pub fn decode_packet(&mut self, packet: &[u8]) -> Vec<f32> {
        let silence = || vec![0.0f32; FRAME_SAMPLES];
        let Some(decoder) = &mut self.inner else {
            return silence();
        };
        // El tamaño exacto del paquete (libopus no siempre lo adivina igual
        // con un búfer de más). Basura ⇒ error acá o al decodificar ⇒ silencio.
        let expected = match decoder.get_nb_samples(packet) {
            Ok(n) if n > 0 && n <= DECODE_CAPACITY => n,
            _ => return silence(),
        };
        let mut out = vec![0.0f32; expected];
        match decoder.decode_float(packet, &mut out, false) {
            // `decode_float` con paquete vacío es PLC; acá un error en un
            // paquete presente es basura: silencio de un cuadro.
            Ok(n) if n > 0 && n <= DECODE_CAPACITY => {
                out.truncate(n);
                for s in &mut out {
                    *s = s.clamp(-1.0, 1.0);
                }
                out
            }
            _ => silence(),
        }
    }

    /// PLC: paquete perdido, a cubrir con la síntesis de Opus.
    pub fn plc(&mut self) -> Vec<f32> {
        let Some(decoder) = &mut self.inner else {
            return vec![0.0; FRAME_SAMPLES];
        };
        // Un cuadro nominal: con el búfer de 120 ms libopus sintetiza los
        // 120 ms enteros de PLC, y la pista solo perdió 20 ms.
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        match decoder.decode_float(&[], &mut out, false) {
            Ok(n) if n > 0 && n <= DECODE_CAPACITY => {
                out.truncate(n);
                for s in &mut out {
                    *s = s.clamp(-1.0, 1.0);
                }
                out
            }
            _ => vec![0.0; FRAME_SAMPLES],
        }
    }
}

impl Default for OpusDecoderWrap {
    fn default() -> Self {
        Self::new()
    }
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

// ---------------------------------------------------------------------------
// Registro global de micrófonos remotos
// ---------------------------------------------------------------------------

pub(crate) struct RemoteInner {
    id: String,
    name: String,
    generation: u64,
    muted: AtomicBool,
    /// Época del reloj que usan las llegadas de este micrófono.
    epoch: Instant,
    buffer: Mutex<JitterBuffer>,
    /// Último nivel RMS decodificado (para el monitor sin sesión).
    level_bits: AtomicU32,
}

impl RemoteInner {
    fn push_nonblocking(&self, seq: u32, pts_us: u64, opus: &[u8]) {
        // `try_lock`: la red nunca espera al consumidor. Si el buffer está
        // ocupado en este instante, este paquete se pierde (el jitter
        // buffer lo cubre con PLC/silencio); bloquear la red es peor.
        // Silenciado igual se encola: el decodificador necesita la secuencia
        // completa para no perder el estado.
        if let Ok(mut buffer) = self.buffer.try_lock() {
            let _ = buffer.push(seq, pts_us, opus, self.epoch.elapsed());
        }
    }

    fn pop_due(&self, now: Duration) -> Option<Playout> {
        self.buffer.lock().ok().and_then(|mut b| b.pop_due(now))
    }

    fn target_delay(&self) -> Duration {
        self.buffer
            .lock()
            .map(|b| b.target_delay())
            .unwrap_or(FRAME_DUR)
    }

    fn take_decoder_reset(&self) -> bool {
        self.buffer
            .lock()
            .map(|mut b| b.take_decoder_reset())
            .unwrap_or(false)
    }

    fn take_position_shift(&self) -> i64 {
        self.buffer
            .lock()
            .map(|mut b| b.take_position_shift())
            .unwrap_or(0)
    }

    fn reset_buffer(&self) {
        if let Ok(mut buffer) = self.buffer.lock() {
            buffer.reset();
        }
    }
}

struct RegistryEntry {
    generation: u64,
    inner: Arc<RemoteInner>,
}

static REGISTRY: OnceLock<Mutex<HashMap<String, RegistryEntry>>> = OnceLock::new();
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn registry() -> &'static Mutex<HashMap<String, RegistryEntry>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Sesiones de reunión activas por id de micrófono remoto (id → token). Un
/// solo consumidor saca paquetes del buffer: la sesión tiene el token y el
/// monitor solo lee el nivel que ella publicó. El token vive por id (no por
/// generación), así una reconexión del mismo id no suelta la exclusividad.
static SESSION_CLAIMS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn session_claims() -> &'static Mutex<HashMap<String, u64>> {
    SESSION_CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reclama la sesión exclusiva del id. `None` si otra sesión ya la tiene.
fn try_claim_session(id: &str) -> Option<u64> {
    let token = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut claims = session_claims().lock().ok()?;
    if claims.contains_key(id) {
        return None;
    }
    claims.insert(id.to_string(), token);
    Some(token)
}

fn release_session(id: &str, token: u64) {
    if let Ok(mut claims) = session_claims().lock() {
        if claims.get(id) == Some(&token) {
            claims.remove(id);
        }
    }
}

fn has_active_session(id: &str) -> bool {
    session_claims()
        .lock()
        .map(|claims| claims.contains_key(id))
        .unwrap_or(false)
}

/// Handle de un micrófono remoto registrado. Mientras vive, el micrófono
/// aparece en el listado de entradas; al soltarlo, desaparece (salvo que
/// otro registro del mismo id lo haya reemplazado).
pub struct RemoteMic {
    inner: Arc<RemoteInner>,
}

impl RemoteMic {
    /// Empuja un paquete Opus recibido por la red. No bloquea jamás: si el
    /// consumidor está ocupado en este instante, el paquete se pierde.
    pub fn push(&self, seq: u32, pts_us: u64, opus: &[u8]) {
        self.inner.push_nonblocking(seq, pts_us, opus);
    }

    /// Silencia el micrófono (se sigue decodificando en orden; la pista y el
    /// tap reciben silencio).
    pub fn set_muted(&self, muted: bool) {
        self.inner.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.inner.muted.load(Ordering::Relaxed)
    }

    /// Id del dispositivo, tal como va en `CaptureConfig::mic_device_id`.
    pub fn device_id(&self) -> String {
        format!("{DEVICE_PREFIX}{}", self.inner.id)
    }

    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }
}

impl Drop for RemoteMic {
    fn drop(&mut self) {
        if let Ok(mut registry) = registry().lock() {
            // Solo se borra si este registro sigue siendo el vigente: si el
            // id se registró de nuevo, soltar el viejo no borra al nuevo.
            let current = registry
                .get(&self.inner.id)
                .map(|entry| entry.generation == self.inner.generation)
                .unwrap_or(false);
            if current {
                registry.remove(&self.inner.id);
            }
        }
    }
}

/// Registra (o reemplaza) un micrófono remoto. Mientras el handle viva,
/// aparece en `list_input_devices()` con id `remote:<id>` y en
/// `monitor_inputs()` con su nivel.
pub fn register(id: &str, name: &str) -> RemoteMic {
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let inner = Arc::new(RemoteInner {
        id: id.to_string(),
        name: name.to_string(),
        generation,
        muted: AtomicBool::new(false),
        epoch: Instant::now(),
        buffer: Mutex::new(JitterBuffer::new()),
        level_bits: AtomicU32::new(0),
    });
    if let Ok(mut registry) = registry().lock() {
        registry.insert(
            id.to_string(),
            RegistryEntry {
                generation,
                inner: Arc::clone(&inner),
            },
        );
    }
    RemoteMic { inner }
}

/// `true` si `device_id` es de un micrófono remoto (`remote:<id>`).
pub fn parse_remote_id(device_id: &str) -> Option<&str> {
    device_id.trim().strip_prefix(DEVICE_PREFIX)
}

/// Busca el micrófono remoto vigente para un id sin prefijo.
pub(crate) fn lookup(id: &str) -> Option<Arc<RemoteInner>> {
    registry()
        .lock()
        .ok()
        .and_then(|r| r.get(id).map(|entry| Arc::clone(&entry.inner)))
}

/// Entradas de micrófonos remotos vigentes, para `list_input_devices()`.
pub fn device_infos() -> Vec<InputDeviceInfo> {
    let Ok(registry) = registry().lock() else {
        return Vec::new();
    };
    let mut out: Vec<InputDeviceInfo> = registry
        .values()
        .map(|entry| InputDeviceInfo {
            id: format!("{DEVICE_PREFIX}{}", entry.inner.id),
            name: entry.inner.name.clone(),
            is_default: false,
            may_not_open: false,
            is_bluetooth: false,
            is_hands_free: false,
            sample_rate: Some(SAMPLE_RATE),
            channels: Some(CHANNELS),
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    out
}

/// Nivel RMS del último cuadro decodificado del micrófono remoto.
pub fn level(id: &str) -> f32 {
    lookup(id)
        .map(|inner| f32::from_bits(inner.level_bits.load(Ordering::Relaxed)))
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Consumidor para una sesión de reunión
// ---------------------------------------------------------------------------

/// Guarda de la pista remota de una sesión: mientras vive, el hilo
/// consumidor decodifica paquetes hacia el WAV. Soltarlo lo detiene.
pub struct RemoteStreamGuard {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    /// Reclamo de la sesión exclusiva (id, token): se suelta recién cuando el
    /// hilo consumidor terminó, para que nadie más saque paquetes mientras
    /// este feeder aún puede estar vivo.
    claim: Option<(String, u64)>,
}

impl Drop for RemoteStreamGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        if let Some((id, token)) = self.claim.take() {
            release_session(&id, token);
        }
    }
}

/// Abre la pista de reunión de un micrófono remoto (mismas etapas que un mic
/// local: la supresión de ruido va en el escritor, el tap sale decodificado).
/// Si el id no está registrado, devuelve el mismo
/// [`AudioError::InputDeviceNotFound`] que un micrófono local que no está.
/// Si otra sesión ya está grabando este id, falla con
/// [`AudioError::Config`] («ya está en uso»): un micrófono, una sesión, y
/// nadie le roba paquetes a la sesión activa.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_remote_mic(
    file: TrackFile,
    meter: LevelMeter,
    events: std::sync::mpsc::Sender<CaptureEvent>,
    noise_suppression: &str,
    remote_id: &str,
    requested_id: &str,
    stt_tap: Option<SyncSender<AudioTapChunk>>,
    origin: Instant,
) -> Result<(RemoteStreamGuard, crate::TrackWriter, String), AudioError> {
    let english = file.english;
    let inner =
        lookup(remote_id).ok_or_else(|| AudioError::InputDeviceNotFound(requested_id.to_string()))?;
    let name = inner.name.clone();
    // Reclamo exclusivo antes de abrir nada: sin esto, dos sesiones (o una
    // sesión y el monitor) se robarían paquetes del mismo buffer.
    let Some(claim_token) = try_claim_session(remote_id) else {
        return Err(AudioError::Config(
            "el micrófono remoto ya está en uso en otra sesión".into(),
        ));
    };
    tracing::info!(%name, "usando micrófono remoto");

    let (tx, rx) = std::sync::mpsc::channel::<TimedBuffer>();
    let writer = if let Some(noise_level) = NoiseLevel::parse(noise_suppression) {
        let proc = MicNoiseProcessor::new(CHANNELS, SAMPLE_RATE, noise_level);
        tracing::info!(
            rate = SAMPLE_RATE,
            channels = CHANNELS,
            level = ?noise_level,
            "supresión de ruido activa en micrófono remoto"
        );
        spawn_writer(
            file,
            proc.out_spec(),
            SAMPLE_RATE,
            CHANNELS,
            Stage::Noise(Box::new(proc)),
            rx,
            CaptureTrack::Mic,
        )
    } else {
        spawn_writer(
            file,
            pcm16_spec(CHANNELS, SAMPLE_RATE),
            SAMPLE_RATE,
            CHANNELS,
            Stage::Plain,
            rx,
            CaptureTrack::Mic,
        )
    };

    let stop = Arc::new(AtomicBool::new(false));
    let feeder_stop = Arc::clone(&stop);
    let feeder_id = remote_id.to_string();
    let join = thread::Builder::new()
        .name("audio-remote-mic".into())
        .spawn(move || {
            run_session_feeder(
                feeder_id, tx, meter, events, stt_tap, origin, english, feeder_stop,
            )
        })
        .map_err(AudioError::Io);
    let join = match join {
        Ok(join) => join,
        Err(err) => {
            release_session(remote_id, claim_token);
            return Err(err);
        }
    };
    Ok((
        RemoteStreamGuard {
            stop,
            join: Some(join),
            claim: Some((remote_id.to_string(), claim_token)),
        },
        writer,
        name,
    ))
}

/// Posición en la sesión de un `pts`, desde el ancla de la sesión (µs con
/// signo: corregir la deriva puede correr el ancla antes del cero de la
/// sesión, y saturaría en silencio).
fn session_at(anchor_session_us: i128, anchor_pts: u64, pts_us: u64) -> Duration {
    let us = if pts_us >= anchor_pts {
        anchor_session_us + (pts_us - anchor_pts) as i128
    } else {
        anchor_session_us - (anchor_pts - pts_us) as i128
    };
    Duration::from_micros(us.max(0) as u64)
}

/// Hilo consumidor de la pista de reunión: sigue el registro por id (no al
/// handle), así una desconexión deja silencio en la pista, avisa una vez y la
/// vuelta del mismo id retoma sola. La posición de cada bloque sale del `pts`
/// anclado al primer paquete, corregida de a poco con la estimación de
/// tránsito del buffer (ver la doc del módulo). Es el único consumidor del
/// buffer mientras vive: el monitor solo lee el nivel que este publica.
fn run_session_feeder(
    remote_id: String,
    tx: std::sync::mpsc::Sender<TimedBuffer>,
    meter: LevelMeter,
    events: std::sync::mpsc::Sender<CaptureEvent>,
    stt_tap: Option<SyncSender<AudioTapChunk>>,
    origin: Instant,
    english: bool,
    stop: Arc<AtomicBool>,
) {
    let mut decoder = OpusDecoderWrap::new();
    let mut current_generation: Option<u64> = None;
    let mut last_name = String::new();
    let mut connected_seen = false;
    let mut warned_disconnect = false;
    let mut anchor: Option<(i128, u64)> = None; // (sessión µs con signo, pts)

    while !stop.load(Ordering::Relaxed) {
        let Some(inner) = lookup(&remote_id) else {
            if connected_seen && !warned_disconnect {
                warned_disconnect = true;
                let message = if english {
                    format!(
                        "Remote microphone “{last_name}” disconnected: its track continues with silence."
                    )
                } else {
                    format!(
                        "El micrófono remoto «{last_name}» se desconectó: su pista sigue con silencio."
                    )
                };
                let _ = events.send(CaptureEvent::Error(message));
            }
            meter.observe(0.0);
            thread::sleep(Duration::from_millis(10));
            continue;
        };

        if current_generation != Some(inner.generation) {
            // Registro nuevo (o el primero): buffer limpio y decodificador
            // nuevo, ancla de posición nueva. Lo que llegó antes de la sesión
            // no se arrastra.
            current_generation = Some(inner.generation);
            last_name = inner.name.clone();
            connected_seen = true;
            warned_disconnect = false;
            anchor = None;
            decoder.reset();
            inner.reset_buffer();
        }

        // Corrección de deriva del buffer: se suma al ancla de posición de
        // la sesión (la de reproducción ya la absorbió el buffer).
        let shift = inner.take_position_shift();
        if shift != 0 {
            if let Some((anchor_session, _)) = &mut anchor {
                *anchor_session += i128::from(shift);
            }
        }

        // Drena lo que vence ahora (con tope por vuelta: si hubo una pausa,
        // no se inunda el escritor de golpe; el resto sale en la próxima).
        let mut sent_any = false;
        for _ in 0..50 {
            if inner.take_decoder_reset() {
                // El celular reinició: decodificador nuevo y ancla nueva.
                decoder.reset();
                anchor = None;
            }
            let Some(playout) = inner.pop_due(inner.epoch.elapsed()) else {
                break;
            };
            match playout {
                Playout::Silence { .. } => {
                    // Sin envío: el escritor rellena el hueco al llegar el
                    // bloque siguiente (su posición sale del `pts`).
                    meter.observe(0.0);
                }
                Playout::Packet { pts_us, opus, .. } => {
                    let mut samples = decoder.decode_packet(&opus);
                    if inner.muted.load(Ordering::Relaxed) {
                        samples.iter_mut().for_each(|s| *s = 0.0);
                    }
                    let at = anchor_at(&mut anchor, origin, &inner, pts_us);
                    let level = rms(&samples);
                    inner.level_bits.store(level.to_bits(), Ordering::Relaxed);
                    meter.observe(level);
                    if let Some(tap) = &stt_tap {
                        let _ = tap.try_send(AudioTapChunk {
                            track: CaptureTrack::Mic,
                            start_ms: at.as_millis() as i64,
                            sample_rate: SAMPLE_RATE,
                            channels: CHANNELS,
                            samples: samples.clone(),
                        });
                    }
                    if tx.send(TimedBuffer { at, samples }).is_err() {
                        return;
                    }
                    sent_any = true;
                }
                Playout::Plc { pts_us, .. } => {
                    let mut samples = decoder.plc();
                    if inner.muted.load(Ordering::Relaxed) {
                        samples.iter_mut().for_each(|s| *s = 0.0);
                    }
                    let at = anchor_at(&mut anchor, origin, &inner, pts_us);
                    let level = rms(&samples);
                    inner.level_bits.store(level.to_bits(), Ordering::Relaxed);
                    meter.observe(level);
                    if let Some(tap) = &stt_tap {
                        let _ = tap.try_send(AudioTapChunk {
                            track: CaptureTrack::Mic,
                            start_ms: at.as_millis() as i64,
                            sample_rate: SAMPLE_RATE,
                            channels: CHANNELS,
                            samples: samples.clone(),
                        });
                    }
                    if tx.send(TimedBuffer { at, samples }).is_err() {
                        return;
                    }
                    sent_any = true;
                }
            }
        }
        if !sent_any {
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ancla la posición de sesión en el primer bloque y la mantiene desde el
    /// `pts`: llegada/playout menos la demora del buffer menos un cuadro.
    /// El error restante es la demora de red de un camino (ver doc del módulo).
    fn anchor_at(
        anchor: &mut Option<(i128, u64)>,
        origin: Instant,
        inner: &RemoteInner,
        pts_us: u64,
    ) -> Duration {
        if anchor.is_none() {
            let at = origin.elapsed().as_micros() as i128
                - inner.target_delay().as_micros() as i128
                - FRAME_DUR.as_micros() as i128;
            *anchor = Some((at, pts_us));
        }
        let (anchor_session, anchor_pts) = anchor.expect("ancla recién puesta");
        session_at(anchor_session, anchor_pts, pts_us)
    }
}

/// Consumidor liviano para [`crate::monitor_inputs`]: decodifica en orden y
/// solo publica el nivel; no graba ni manda al tap. Sigue el registro por id.
/// La sesión de reunión manda: mientras hay una activa sobre este id, este
/// hilo no saca paquetes del buffer —solo publica el nivel que la sesión ya
/// decodificó— y al terminar la sesión retoma con buffer y decodificador
/// limpios, sin audio viejo.
pub(crate) fn spawn_monitor_feeder(
    remote_id: String,
    meter: LevelMeter,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("audio-remote-monitor".into())
        .spawn(move || {
            let mut decoder = OpusDecoderWrap::new();
            let mut current_generation: Option<u64> = None;
            let mut blocked_by_session = false;
            while !stop.load(Ordering::Relaxed) {
                let Some(inner) = lookup(&remote_id) else {
                    meter.observe(0.0);
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                if has_active_session(&remote_id) {
                    // La sesión tiene el buffer: acá solo se lee su nivel.
                    blocked_by_session = true;
                    current_generation = Some(inner.generation);
                    let level =
                        f32::from_bits(inner.level_bits.load(Ordering::Relaxed));
                    meter.observe(level);
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                if current_generation != Some(inner.generation) || blocked_by_session {
                    // Adjunte inicial, registro nuevo o fin de la sesión: se
                    // parte limpio, sin el audio que quedó en el buffer.
                    current_generation = Some(inner.generation);
                    blocked_by_session = false;
                    decoder.reset();
                    inner.reset_buffer();
                }
                let mut played = false;
                for _ in 0..50 {
                    if inner.take_decoder_reset() {
                        decoder.reset();
                    }
                    let Some(playout) = inner.pop_due(inner.epoch.elapsed()) else {
                        break;
                    };
                    let samples = match &playout {
                        Playout::Packet { opus, .. } => decoder.decode_packet(opus),
                        Playout::Plc { .. } => decoder.plc(),
                        Playout::Silence { .. } => Vec::new(),
                    };
                    let level = if inner.muted.load(Ordering::Relaxed) {
                        0.0
                    } else {
                        rms(&samples)
                    };
                    inner.level_bits.store(level.to_bits(), Ordering::Relaxed);
                    meter.observe(level);
                    played = true;
                }
                if !played {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        })
        .expect("hilo del monitor remoto")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{list_input_devices, CaptureConfig, CaptureHandle, CaptureSession};
    use std::sync::mpsc;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn pk() -> Vec<u8> {
        vec![0xAB; 12]
    }

    fn unique_id(tag: &str) -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        format!("test-{tag}-{}-{n}", std::process::id())
    }

    // -- Buffer de jitter puro (reloj inyectado) ----------------------------

    #[test]
    fn jitter_respeta_demora_objetivo_de_60ms() {
        let mut b = JitterBuffer::new();
        assert_eq!(b.push(0, 0, &pk(), ms(0)), PushOutcome::Accepted);
        assert_eq!(b.target_delay(), ms(60));
        assert!(b.pop_due(ms(59)).is_none());
        assert!(matches!(
            b.pop_due(ms(60)),
            Some(Playout::Packet { seq: 0, .. })
        ));
        assert_eq!(b.push(1, 20_000, &pk(), ms(20)), PushOutcome::Accepted);
        assert!(b.pop_due(ms(79)).is_none());
        assert!(matches!(
            b.pop_due(ms(80)),
            Some(Playout::Packet { seq: 1, pts_us: 20_000, .. })
        ));
    }

    #[test]
    fn jitter_reordena_y_descarta_duplicados_y_tardios() {
        let mut b = JitterBuffer::new();
        assert_eq!(b.push(2, 40_000, &pk(), ms(0)), PushOutcome::Accepted);
        assert_eq!(b.push(0, 0, &pk(), ms(5)), PushOutcome::Accepted);
        assert_eq!(b.push(1, 20_000, &pk(), ms(10)), PushOutcome::Accepted);
        assert_eq!(b.push(1, 20_000, &pk(), ms(11)), PushOutcome::Duplicate);
        // El primero en reproducir es el 0 aunque llegó tercero.
        let first = b.pop_due(ms(70)).unwrap();
        assert!(matches!(first, Playout::Packet { seq: 0, .. }));
        // Tarde: el 0 ya se reprodujo.
        assert_eq!(b.push(0, 0, &pk(), ms(71)), PushOutcome::TooLate);
        assert!(matches!(
            b.pop_due(ms(120)),
            Some(Playout::Packet { seq: 1, .. })
        ));
        assert!(matches!(
            b.pop_due(ms(140)),
            Some(Playout::Packet { seq: 2, .. })
        ));
    }

    #[test]
    fn jitter_hueco_corto_es_plc_y_largo_es_silencio_con_salto() {
        let mut b = JitterBuffer::new();
        b.push(0, 0, &pk(), ms(0));
        b.push(2, 40_000, &pk(), ms(20));
        assert!(matches!(b.pop_due(ms(60)), Some(Playout::Packet { seq: 0, .. })));
        // Vence el 1 (faltante): PLC con pts predicho.
        match b.pop_due(ms(80)) {
            Some(Playout::Plc { seq: 1, pts_us, .. }) => assert_eq!(pts_us, 20_000),
            other => panic!("esperaba Plc, llegó {other:?}"),
        }
        assert!(matches!(b.pop_due(ms(100)), Some(Playout::Packet { seq: 2, .. })));

        // Hueco largo: faltan 3..5 y salta al 6 con un solo Silence.
        let mut b = JitterBuffer::new();
        b.push(0, 0, &pk(), ms(0));
        b.push(6, 120_000, &pk(), ms(100));
        assert!(matches!(b.pop_due(ms(60)), Some(Playout::Packet { seq: 0, .. })));
        match b.pop_due(ms(80)) {
            Some(Playout::Silence {
                seq: 1,
                resume_seq: 6,
                ..
            }) => {}
            other => panic!("esperaba Silence con salto, llegó {other:?}"),
        }
        assert!(matches!(b.pop_due(ms(180)), Some(Playout::Packet { seq: 6, .. })));
    }


    #[test]
    fn jitter_perdida_del_cinco_porciento() {
        // 100 paquetes, se pierde uno de cada 20 (5 %): los huecos entre
        // paquetes se cubren con PLC y el resto llega en orden. Se empuja y
        // se reproduce entrelazado, como en la sesión real.
        let mut b = JitterBuffer::new();
        let mut packets = 0;
        let mut plcs = 0;
        let mut last = None;
        let play = |b: &mut JitterBuffer, k: u32, packets: &mut i32, plcs: &mut i32, last: &mut Option<u32>| {
            match b.pop_due(ms(60 + u64::from(k) * 20)) {
                Some(Playout::Packet { seq, .. }) => {
                    *packets += 1;
                    *last = Some(seq);
                }
                Some(Playout::Plc { .. }) => *plcs += 1,
                other => panic!("seq {k}: {other:?}"),
            }
        };
        for seq in 0..99u32 {
            if seq % 20 != 19 {
                b.push(seq, u64::from(seq) * 20_000, &pk(), ms(u64::from(seq) * 20));
            }
            if seq >= 3 {
                play(&mut b, seq - 3, &mut packets, &mut plcs, &mut last);
            }
        }
        for k in 96..99u32 {
            play(&mut b, k, &mut packets, &mut plcs, &mut last);
        }
        assert_eq!(packets, 95);
        assert_eq!(plcs, 4);
        assert_eq!(last, Some(98));
    }

    #[test]
    fn jitter_acepta_vuelta_de_seq_u32() {
        let mut b = JitterBuffer::new();
        let base = u32::MAX - 1;
        for (i, seq) in [base, u32::MAX, 0, 1, 2].iter().enumerate() {
            let at = ms((i as u64) * 20);
            assert_eq!(
                b.push(*seq, (i as u64) * 20_000, &pk(), at),
                PushOutcome::Accepted,
                "seq {seq}"
            );
        }
        let mut got = Vec::new();
        for t in [60u64, 80, 100, 120, 140] {
            match b.pop_due(ms(t)) {
                Some(Playout::Packet { seq, .. }) => got.push(seq),
                other => panic!("esperaba paquete a {t} ms, llegó {other:?}"),
            }
        }
        assert_eq!(got, vec![base, u32::MAX, 0, 1, 2]);
    }

    #[test]
    fn jitter_resincroniza_ante_reinicio_del_emisor() {
        let mut b = JitterBuffer::new();
        // 40 paquetes normales (0,8 s de audio; el buffer topa en 50).
        for i in 0..40u64 {
            b.push(i as u32, i * 20_000, &pk(), ms(i * 20));
        }
        for i in 0..40u64 {
            let _ = b.pop_due(ms(60 + i * 20));
        }
        assert_eq!(b.next_expected(), Some(40));
        // El celular reinicia: seq y pts vuelven a cero.
        let outcome = b.push(0, 0, &pk(), ms(1_500));
        assert_eq!(outcome, PushOutcome::Restarted);
        assert!(b.take_decoder_reset());
        assert!(!b.take_decoder_reset(), "el aviso se consume una vez");
        assert_eq!(b.next_expected(), Some(0));
        assert!(b.pop_due(ms(1_559)).is_none());
        assert!(matches!(
            b.pop_due(ms(1_560)),
            Some(Playout::Packet { seq: 0, pts_us: 0, .. })
        ));

        // Salto grande de pts con el seq siguiendo: también resincroniza.
        let mut b = JitterBuffer::new();
        b.push(0, 0, &pk(), ms(0));
        let _ = b.pop_due(ms(60));
        assert_eq!(
            b.push(1, 10_000_000, &pk(), ms(100)),
            PushOutcome::Restarted
        );
        assert!(matches!(
            b.pop_due(ms(160)),
            Some(Playout::Packet { seq: 1, pts_us: 10_000_000, .. })
        ));
    }

    #[test]
    fn jitter_paquetes_basura_y_memoria_acotada() {
        let mut b = JitterBuffer::new();
        assert_eq!(b.push(0, 0, &[], ms(0)), PushOutcome::Garbage);
        assert_eq!(
            b.push(0, 0, &vec![0u8; MAX_PACKET_BYTES + 1], ms(0)),
            PushOutcome::Garbage
        );
        assert_eq!(b.buffered_len(), 0);

        // Sin consumir: el buffer nunca pasa del tope y bota el más viejo,
        // no el nuevo — quedan los últimos 50 paquetes, el próximo esperado
        // es el 950 (nunca 1 s de audio viejo esperando).
        for i in 0..1000u32 {
            assert_eq!(
                b.push(i, u64::from(i) * 20_000, &pk(), ms(0)),
                PushOutcome::Accepted,
                "el paquete nuevo siempre entra"
            );
        }
        assert_eq!(b.buffered_len(), MAX_BUFFERED_PACKETS);
        assert!(b.buffered_bytes() <= MAX_BUFFERED_BYTES);
        assert_eq!(b.next_expected(), Some(950));
    }

    #[test]
    fn jitter_sube_con_el_jitter_y_vuelve_a_bajar() {
        let mut b = JitterBuffer::new();
        // Llegadas alternando 20 ms y 140 ms de intervalo: jitter grande.
        let mut arrival = 0u64;
        let mut pts = 0u64;
        b.push(0, pts, &pk(), ms(0));
        for seq in 1..30u32 {
            arrival += if seq % 2 == 1 { 140 } else { 20 };
            pts += 20_000;
            b.push(seq, pts, &pk(), ms(arrival));
        }
        let raised = b.target_delay();
        assert!(raised > ms(90), "demora objetivo subió con jitter: {raised:?}");
        assert!(raised <= ms(200));

        // Llegadas parejas sostenidas: la demora objetivo vuelve a bajar.
        for seq in 30..90u32 {
            arrival += 20;
            pts += 20_000;
            b.push(seq, pts, &pk(), ms(arrival));
        }
        assert!(
            b.target_delay() < raised,
            "la demora bajó al estabilizarse la red"
        );
        assert!(b.target_delay() <= ms(200));
    }


    // -- Deriva entre relojes (una hora simulada, reloj inyectado) -----------

    struct SimStats {
        max_error_us: i128,
        max_buffered: usize,
        max_buffered_tail: usize,
        plc_tail: usize,
        packets: usize,
    }

    /// Simula `total_ms` de sesión paquete a paquete. El celular captura un
    /// cuadro cada 20 ms de *su* reloj: el `pts` avanza nominal y la captura
    /// real (reloj del PC) se espacía ∓`ppm` (un celular rápido entrega cada
    /// ~19,998 ms PC). La red demora `net(captura_ms)` y todo llega al buffer
    /// con ese reloj inyectado. La posición de cada cuadro se calcula como
    /// hace el feeder de sesión (ancla la primera vez, correcciones de
    /// posición después) y se compara contra la captura real en el PC.
    fn simula<F: Fn(u64) -> u64>(
        ppm: i32,
        total_ms: u64,
        tail_from_ms: u64,
        net: F,
    ) -> SimStats {
        const BASE_PTS: i128 = 100_000_000_000; // uptime del celular, µs
        // µs PC de la captura del cuadro k, con la deriva: su reloj corre a
        // (1 + ppm/1e6) del PC, así que sus 20 ms ocupan 20/(1+ppm) ms PC.
        let captura_us = |k: i64| -> i128 {
            let nominal = (k as i128) * 20_000;
            nominal - nominal * i128::from(ppm) / 1_000_000
        };
        let mut b = JitterBuffer::new();
        let mut anchor: Option<(i128, u64)> = None; // (sesión µs, pts)
        let mut stats = SimStats {
            max_error_us: 0,
            max_buffered: 0,
            max_buffered_tail: 0,
            plc_tail: 0,
            packets: 0,
        };
        let drain = |b: &mut JitterBuffer,
                     anchor: &mut Option<(i128, u64)>,
                     now_us: i128,
                     captura_us: &dyn Fn(i64) -> i128,
                     stats: &mut SimStats,
                     contar_cola: bool| {
            let shift = b.take_position_shift();
            if shift != 0 {
                if let Some((anchor_session, _)) = anchor {
                    *anchor_session += i128::from(shift);
                }
            }
            loop {
                let Some(play) = b.pop_due(Duration::from_micros(now_us.max(0) as u64)) else {
                    break;
                };
                let (seq_ext, pts_us) = match &play {
                    Playout::Packet { seq_ext, pts_us, .. } => (*seq_ext, *pts_us),
                    Playout::Plc { seq_ext, pts_us, .. } => {
                        if contar_cola {
                            stats.plc_tail += 1;
                        }
                        (*seq_ext, *pts_us)
                    }
                    Playout::Silence { .. } => continue,
                };
                if anchor.is_none() {
                    let at =
                        now_us - b.target_delay().as_micros() as i128 - 20_000;
                    *anchor = Some((at, pts_us));
                }
                let (anchor_session, anchor_pts) = anchor.unwrap();
                let mapped = if pts_us >= anchor_pts {
                    anchor_session + (pts_us - anchor_pts) as i128
                } else {
                    anchor_session - (anchor_pts - pts_us) as i128
                };
                let true_us = captura_us(seq_ext);
                stats.max_error_us = stats.max_error_us.max((mapped - true_us).abs());
                stats.packets += 1;
            }
        };
        let frames = (total_ms / FRAME_MS) as i64;
        for seq in 0..frames {
            let captura = captura_us(seq);
            let pts = (BASE_PTS + (seq as i128) * 20_000) as u64;
            let arrival_us = captura + i128::from(net((captura / 1_000) as u64)) * 1_000;
            b.push(
                seq as u32,
                pts,
                &pk(),
                Duration::from_micros(arrival_us.max(0) as u64),
            );
            stats.max_buffered = stats.max_buffered.max(b.buffered_len());
            let en_cola = (captura / 1_000) as u64 >= tail_from_ms;
            if en_cola {
                stats.max_buffered_tail = stats.max_buffered_tail.max(b.buffered_len());
            }
            drain(&mut b, &mut anchor, arrival_us, &captura_us, &mut stats, en_cola);
        }
        // Drena el resto con el reloj avanzando.
        let mut now_us = captura_us(frames - 1)
            + i128::from(net((captura_us(frames - 1) / 1_000) as u64)) * 1_000;
        for _ in 0..60 {
            now_us += 20_000;
            drain(&mut b, &mut anchor, now_us, &captura_us, &mut stats, false);
        }
        stats
    }

    #[test]
    fn deriva_100ppm_una_hora_error_bajo_50ms() {
        for ppm in [100i32, -100] {
            let stats = simula(ppm, 3_600_000, 3_600_000 - 60_000, |_| 10);
            let err_ms = stats.max_error_us / 1_000;
            eprintln!(
                "deriva {ppm} ppm en 1 h: error máx. de posición {err_ms} ms, \
                 buffer máx. {} paquetes (objetivo ~3)",
                stats.max_buffered
            );
            assert!(
                stats.max_error_us < 50_000,
                "error de posición máx. {err_ms} ms con {ppm} ppm (debe ser < 50 ms)"
            );
            assert!(
                stats.max_buffered <= 8,
                "buffer acotado cerca del objetivo con {ppm} ppm: {} paquetes",
                stats.max_buffered
            );
            assert!(stats.packets > 170_000, "se reprodujo la hora casi completa");
        }
    }

    #[test]
    fn escalon_de_demora_de_red_150ms_se_absorbe() {
        // Demora de red permanente: 10 ms hasta el segundo 100, 160 ms desde ahí.
        let stats = simula(0, 300_000, 160_000, |captura| {
            if captura >= 100_000 { 160 } else { 10 }
        });
        let err_ms = stats.max_error_us / 1_000;
        eprintln!(
            "escalón +150 ms: error máx. {err_ms} ms, buffer en el último tramo {}, PLC ahí {}",
            stats.max_buffered_tail, stats.plc_tail
        );
        assert!(
            stats.max_error_us < 50_000,
            "el escalón de red no debe correr la posición: {err_ms} ms"
        );
        assert_eq!(stats.plc_tail, 0, "tras absorber el escalón no quedan huecos");
        assert!(
            stats.max_buffered_tail <= 8,
            "buffer cerca del objetivo tras el escalón: {} paquetes",
            stats.max_buffered_tail
        );
    }

    #[test]
    fn jitter_sin_paquetes_no_entrega_nada() {
        let mut b = JitterBuffer::new();
        assert!(b.pop_due(ms(10_000)).is_none());
        assert_eq!(b.target_delay(), ms(60));
    }

    // -- Decodificador real (libopus) ----------------------------------------

    fn encode_tone_packets(n: usize, freq: f32) -> Vec<Vec<u8>> {
        let mut encoder =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip)
                .expect("encoder opus");
        let mut out = Vec::new();
        let mut phase = 0.0f32;
        for _ in 0..n {
            let mut frame = vec![0i16; FRAME_SAMPLES];
            for s in &mut frame {
                phase += 2.0 * std::f32::consts::PI * freq / SAMPLE_RATE as f32;
                *s = (phase.sin() * 12_000.0) as i16;
            }
            out.push(encoder.encode_vec(&frame, 4096).expect("encode"));
        }
        out
    }

    #[test]
    fn decodificador_real_recupera_un_tono() {
        let packets = encode_tone_packets(4, 440.0);
        let mut decoder = OpusDecoderWrap::new();
        let f0 = decoder.decode_packet(&packets[0]);
        assert_eq!(f0.len(), FRAME_SAMPLES);
        let f1 = decoder.decode_packet(&packets[1]);
        assert_eq!(f1.len(), FRAME_SAMPLES);
        assert!(rms(&f1) > 0.15, "tono audible, rms={}", rms(&f1));
        // PLC tras un hueco: no paniquea y da un cuadro.
        let plc = decoder.plc();
        assert_eq!(plc.len(), FRAME_SAMPLES);
        let next = decoder.decode_packet(&packets[3]);
        assert_eq!(next.len(), FRAME_SAMPLES);
        assert!(rms(&next) > 0.1);
    }

    #[test]
    fn decodificador_real_no_paniquea_con_basura() {
        let mut decoder = OpusDecoderWrap::new();
        let garbage: Vec<&[u8]> = vec![&[0xFF; 3], &[0, 1, 2, 3, 4, 5], &[0xAB; 4000]];
        for packet in garbage {
            let out = decoder.decode_packet(packet);
            assert!(!out.is_empty() && out.len() <= DECODE_CAPACITY);
            assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        }
        decoder.reset();
    }

    // -- Registro -------------------------------------------------------------

    #[test]
    fn registro_aparece_y_reemplazo_no_borra_al_nuevo() {
        let id = unique_id("registro");
        let first = register(&id, "Celular viejo");
        assert_eq!(first.device_id(), format!("remote:{id}"));
        assert!(device_infos()
            .iter()
            .any(|d| d.id == format!("remote:{id}") && d.name == "Celular viejo"));

        if let Ok(devices) = list_input_devices() {
            assert!(devices.iter().any(|d| d.id == format!("remote:{id}")));
        }

        let second = register(&id, "Celular nuevo");
        drop(first); // soltar el viejo no debe borrar al nuevo
        let infos = device_infos();
        let matching: Vec<_> = infos
            .iter()
            .filter(|d| d.id == format!("remote:{id}"))
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].name, "Celular nuevo");
        assert_eq!(matching[0].sample_rate, Some(SAMPLE_RATE));
        assert_eq!(matching[0].channels, Some(CHANNELS));

        drop(second);
        assert!(device_infos().iter().all(|d| d.id != format!("remote:{id}")));
    }

    // -- Sesión de reunión completa (sin dispositivos reales) -----------------

    fn remote_config(
        mic_wav: std::path::PathBuf,
        id: &str,
        tap: Option<SyncSender<AudioTapChunk>>,
    ) -> CaptureConfig {
        CaptureConfig {
            mic_wav,
            system_wav: std::path::PathBuf::from("system.wav"),
            capture_mic: true,
            capture_system: false,
            noise_suppression: "off".into(),
            mic_device_id: format!("remote:{id}"),
            output_device_id: String::new(),
            stt_tap: tap,
            english: false,
            skip_wav: false,
        }
    }

    fn wait_tap_count(rx: &mpsc::Receiver<AudioTapChunk>, want: usize) -> Vec<AudioTapChunk> {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while got.len() < want && Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(chunk) => got.push(chunk),
                Err(_) => {}
            }
        }
        got
    }

    fn read_samples(
        reader: hound::WavReader<std::io::BufReader<std::fs::File>>,
    ) -> Vec<f32> {
        reader
            .into_samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.0)
            .collect()
    }

    /// Grabar la pantalla solo usa el tap: no queda ningún WAV.
    #[test]
    fn sesion_sin_wav_entrega_el_tap_y_no_escribe() {
        let id = unique_id("sin-wav");
        let mic = register(&id, "Celular sin archivo");
        let mic_path = temp_wav("sin-wav");
        let (tap_tx, tap_rx) = mpsc::sync_channel::<AudioTapChunk>(64);
        let (events_tx, events_rx) = mpsc::channel::<CaptureEvent>();
        let mut config = remote_config(mic_path.clone(), &id, Some(tap_tx));
        config.skip_wav = true;
        let handle = CaptureSession::start(config, events_tx).expect("arranca sin WAV");
        thread::sleep(Duration::from_millis(40));

        let packets = encode_tone_packets(10, 440.0);
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        assert_eq!(wait_tap_count(&tap_rx, 10).len(), 10);

        let summary = handle.stop();
        assert!(!summary.mic_written);
        assert!(!mic_path.exists());
        assert!(!events_rx
            .try_iter()
            .any(|event| matches!(event, CaptureEvent::Error(_))));
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
    }

    fn temp_wav(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "atic-audio-remote-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("mic.wav")
    }

    #[test]
    fn sesion_remote_id_inexistente_es_input_not_found() {
        let id = unique_id("inexistente");
        let (events_tx, _events_rx) = mpsc::channel();
        let result = CaptureSession::start(
            remote_config(temp_wav("inexistente"), &id, None),
            events_tx,
        );
        match result {
            Err(AudioError::InputDeviceNotFound(name)) => {
                assert_eq!(name, format!("remote:{id}"));
            }
            Err(other) => panic!("error inesperado: {other:?}"),
            Ok(_) => panic!("debía fallar: el id no está registrado"),
        }
    }

    #[test]
    fn sesion_remote_graba_el_tono_en_su_posicion() {
        let id = unique_id("sesion");
        let mic = register(&id, "Celular de prueba");
        let mic_path = temp_wav("sesion");
        let (tap_tx, tap_rx) = mpsc::sync_channel::<AudioTapChunk>(64);
        let (events_tx, _events_rx) = mpsc::channel::<CaptureEvent>();
        let handle: CaptureHandle = CaptureSession::start(
            remote_config(mic_path.clone(), &id, Some(tap_tx)),
            events_tx,
        )
        .expect("arranca sesión remota");
        // Deja que el consumidor se adjunte al registro (buffer limpio).
        thread::sleep(Duration::from_millis(40));

        let packets = encode_tone_packets(25, 440.0); // 500 ms de tono
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        let chunks = wait_tap_count(&tap_rx, 25);
        assert_eq!(chunks.len(), 25, "los 25 paquetes se decodificaron en orden");
        let summary = handle.stop();
        assert!(summary.mic_written);

        let reader = hound::WavReader::open(&mic_path).unwrap();
        assert_eq!(reader.spec(), pcm16_spec(CHANNELS, SAMPLE_RATE));
        let samples = read_samples(reader);
        let first_tone = samples
            .iter()
            .position(|s| s.abs() > 0.05)
            .expect("el tono está en el WAV");
        let first_ms = first_tone as u64 * 1_000 / u64::from(SAMPLE_RATE);
        assert!(
            first_ms <= 250,
            "el tono parte cerca del origen, no desplazado por el buffer: {first_ms} ms"
        );
        // Duración: el audio esperado (500 ms) con tolerancia de reloj real.
        let duration_ms = samples.len() as u64 * 1_000 / u64::from(SAMPLE_RATE);
        assert!(
            (400..=1_200).contains(&duration_ms),
            "duración razonable: {duration_ms} ms"
        );
        // El tap dice lo mismo que el WAV: parte en ~0 ms de la sesión.
        assert!(chunks[0].start_ms.abs() <= 250, "tap en {}", chunks[0].start_ms);
        assert!(rms(&chunks[24].samples) > 0.1);
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
    }

    #[test]
    fn sesion_remote_desconexion_avisa_una_vez_y_retoma() {
        let id = unique_id("desconexion");
        let mic = register(&id, "Celular inestable");
        let mic_path = temp_wav("desconexion");
        let (tap_tx, tap_rx) = mpsc::sync_channel::<AudioTapChunk>(64);
        let (events_tx, events_rx) = mpsc::channel::<CaptureEvent>();
        let handle = CaptureSession::start(
            remote_config(mic_path.clone(), &id, Some(tap_tx)),
            events_tx,
        )
        .expect("arranca sesión remota");
        thread::sleep(Duration::from_millis(40));

        let packets = encode_tone_packets(10, 440.0);
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        let mut chunks = wait_tap_count(&tap_rx, 10);
        assert_eq!(chunks.len(), 10);

        // Se corta: la pista sigue (silencio) y se avisa una sola vez.
        drop(mic);
        let mut errors = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && errors.is_empty() {
            match events_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(CaptureEvent::Error(message)) => errors.push(message),
                _ => {}
            }
        }
        assert_eq!(errors.len(), 1, "un solo aviso de desconexión");
        assert!(
            errors[0].contains("desconectó"),
            "aviso en español: {}",
            errors[0]
        );

        // Vuelve el mismo id (registro nuevo): retoma solo.
        let mic_back = register(&id, "Celular inestable");
        thread::sleep(Duration::from_millis(40));
        for (i, packet) in packets.iter().enumerate() {
            mic_back.push(100 + i as u32, 2_000_000 + (i as u64) * 20_000, packet);
        }
        let mut more = wait_tap_count(&tap_rx, 10);
        chunks.append(&mut more);
        assert_eq!(chunks.len(), 20, "retomó tras la reconexión");

        let summary = handle.stop();
        assert!(summary.mic_written);
        // El aviso no se repite.
        let mut later_errors = 0;
        while let Ok(event) = events_rx.try_recv() {
            if matches!(event, CaptureEvent::Error(_)) {
                later_errors += 1;
            }
        }
        assert_eq!(later_errors, 0);

        let reader = hound::WavReader::open(&mic_path).unwrap();
        let samples = read_samples(reader);
        assert!(samples.iter().any(|s| s.abs() > 0.05), "hay tono en el WAV");
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
    }


    #[test]
    fn sesion_tiene_prioridad_sobre_el_monitor_y_no_hay_doble_sesion() {
        let id = unique_id("prioridad");
        let mic = register(&id, "Celular prioritario");
        let mic_path = temp_wav("prioridad");
        let (tap_tx, tap_rx) = mpsc::sync_channel::<AudioTapChunk>(64);
        let (events_tx, _events_rx) = mpsc::channel::<CaptureEvent>();
        let handle = CaptureSession::start(
            remote_config(mic_path.clone(), &id, Some(tap_tx)),
            events_tx,
        )
        .expect("primera sesión");
        thread::sleep(Duration::from_millis(40));

        // Segunda sesión sobre el mismo id: error claro, no roba paquetes.
        let (events2_tx, _events2_rx) = mpsc::channel::<CaptureEvent>();
        let second = CaptureSession::start(
            remote_config(temp_wav("prioridad2"), &id, None),
            events2_tx,
        );
        match second {
            Err(AudioError::Config(msg)) => {
                assert!(msg.contains("ya está en uso"), "mensaje claro: {msg}");
            }
            Err(other) => panic!("error inesperado: {other:?}"),
            Ok(handle2) => {
                handle2.stop();
                panic!("la segunda sesión no debió abrir");
            }
        }

        // Monitor abierto durante la grabación: no toca el buffer, solo lee
        // el nivel que la sesión ya publicó.
        let meter = LevelMeter::new();
        let stop = Arc::new(AtomicBool::new(false));
        let monitor = spawn_monitor_feeder(id.clone(), meter.clone(), Arc::clone(&stop));
        let packets = encode_tone_packets(25, 440.0);
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        let chunks = wait_tap_count(&tap_rx, 25);
        assert_eq!(chunks.len(), 25, "la sesión recibió todos los paquetes");
        // El nivel del monitor refleja el de la sesión.
        let deadline = Instant::now() + Duration::from_secs(3);
        while level(&id) <= 0.05 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(level(&id) > 0.05, "nivel publicado por la sesión");

        let summary = handle.stop();
        assert!(summary.mic_written);

        // Al terminar la sesión, el monitor retoma solo (limpio): se le
        // mandan paquetes de silencio y su medidor pasa a cero consumiéndolos.
        thread::sleep(Duration::from_millis(300));
        let before = meter.buffers();
        let silence = encode_silence_packets(10);
        for (i, packet) in silence.iter().enumerate() {
            mic.push(200 + i as u32, 4_000_000 + (i as u64) * 20_000, packet);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while (meter.buffers() <= before + 3 || meter.current() > 0.001)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(meter.buffers() > before + 3, "el monitor retomó tras la sesión");
        assert!(
            meter.current() < 0.001,
            "consumiendo los paquetes nuevos de silencio: {}",
            meter.current()
        );

        stop.store(true, Ordering::Relaxed);
        let _ = monitor.join();
        drop(mic);
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
    }

    fn encode_silence_packets(n: usize) -> Vec<Vec<u8>> {
        let mut encoder =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip)
                .expect("encoder opus");
        (0..n)
            .map(|_| encoder.encode_vec(&vec![0i16; FRAME_SAMPLES], 4096).expect("encode"))
            .collect()
    }

    #[test]
    fn monitor_parte_limpio_sin_audio_viejo() {
        let id = unique_id("monitor-limpio");
        let mic = register(&id, "Celular del monitor");
        // Sin consumidor, el buffer se llena de audio viejo (y bota el más
        // viejo al pasar el tope): al abrir el monitor no debe oírse nada
        // de eso, parte limpio.
        let packets = encode_tone_packets(60, 440.0);
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        let meter = LevelMeter::new();
        let stop = Arc::new(AtomicBool::new(false));
        let monitor = spawn_monitor_feeder(id.clone(), meter.clone(), Arc::clone(&stop));
        thread::sleep(Duration::from_millis(200));
        assert_eq!(meter.buffers(), 0, "nada del audio viejo llegó al medidor");
        assert_eq!(meter.current(), 0.0);

        // Recién paquetes empujados después de abrir aparecen.
        for (i, packet) in packets.iter().take(5).enumerate() {
            mic.push(100 + i as u32, 2_000_000 + (i as u64) * 20_000, packet);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while meter.current() <= 0.05 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(meter.current() > 0.05, "el monitor oye lo nuevo");

        stop.store(true, Ordering::Relaxed);
        let _ = monitor.join();
        drop(mic);
    }

    #[test]
    fn sesion_remote_silenciada_entrega_silencio() {
        let id = unique_id("mute");
        let mic = register(&id, "Celular muteado");
        mic.set_muted(true);
        assert!(mic.is_muted());
        let mic_path = temp_wav("mute");
        let (tap_tx, tap_rx) = mpsc::sync_channel::<AudioTapChunk>(64);
        let (events_tx, _events_rx) = mpsc::channel::<CaptureEvent>();
        let handle = CaptureSession::start(
            remote_config(mic_path.clone(), &id, Some(tap_tx)),
            events_tx,
        )
        .expect("arranca sesión remota");
        thread::sleep(Duration::from_millis(40));

        let packets = encode_tone_packets(8, 440.0);
        for (i, packet) in packets.iter().enumerate() {
            mic.push(i as u32, (i as u64) * 20_000, packet);
        }
        let chunks = wait_tap_count(&tap_rx, 8);
        assert_eq!(chunks.len(), 8);
        assert!(
            chunks.iter().all(|c| rms(&c.samples) == 0.0),
            "silenciado: todo cero aunque lleguen paquetes con tono"
        );
        mic.set_muted(false);
        assert!(!mic.is_muted());
        let summary = handle.stop();
        assert!(summary.mic_written);
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
        drop(mic);
    }

    #[test]
    fn un_salto_enorme_no_rellena_horas_ni_desborda() {
        let mut b = JitterBuffer::new();
        let at = Duration::from_secs(1);
        assert_eq!(b.push(0, 0, &[1], at), PushOutcome::Accepted);
        // `seq` y `pts` saltan juntos: el `pts` calza con lo predicho.
        let lejos = 1_000_000u32;
        assert_eq!(b.push(lejos, u64::from(lejos) * 20_000, &[1], at), PushOutcome::Restarted);
        assert_eq!(b.buffered_len(), 1);
        // Un `pts` al tope no desborda las sumas.
        assert_eq!(b.push(lejos + 1, u64::MAX, &[1], at), PushOutcome::Restarted);
        let _ = b.pop_due(at + Duration::from_secs(1));
        let _ = b.push(lejos - 100, u64::MAX - 1, &[1], at + Duration::from_secs(1));
    }
}
