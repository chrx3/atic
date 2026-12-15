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
//! Compensación de la demora en la pista de reunión: el primer paquete de la
//! sesión ancla su `pts` a la hora de llegada menos la demora objetivo del
//! buffer menos un cuadro (20 ms). Así la demora del buffer (60–200 ms) no
//! desplaza la pista y el error que queda es solo la demora de red de un
//! camino, que en una red local debiera ser bastante menor que 50 ms. De ahí
//! en adelante la posición de cada bloque sale de su `pts` (reloj del celular)
//! anclado una sola vez: si los relojes derivan entre sí, la línea de tiempo
//! del WAV corrige con saltos chicos o silencio cuando la deriva pasa de la
//! tolerancia de 40 ms, en vez de acumularla.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{
    spawn_writer, AudioError, AudioTapChunk, CaptureEvent, CaptureTrack, InputDeviceInfo,
    LevelMeter, NoiseLevel, Stage, TimedBuffer,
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
/// Muestra máxima de entrada al decodificar (120 ms a 48 kHz).
const DECODE_CAPACITY: usize = 5_760;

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
    /// El buffer está lleno (tope duro de paquetes o bytes).
    DroppedFull,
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
/// buena). El salto de `pts` mayor a 2 s, o un `seq` que retrocede mucho con
/// el `pts` también retrocedido, se toma como reinicio del celular: se borra el
/// buffer, se reancla y se marca reset del decodificador.
pub struct JitterBuffer {
    packets: BTreeMap<i64, Packet>,
    buffered_bytes: usize,
    /// Próximo `seq` (extendido) a reproducir.
    next_seq: Option<i64>,
    /// `seq` extendido ya reproducidos hasta el mayor visto (para desenvolver).
    highest_seq: Option<i64>,
    /// Ancla: primer paquete de la época actual (seq, llegada, pts).
    anchor: Option<(i64, Duration, u64)>,
    /// Último reproducido (seq extendido, pts), para predecir y detectar reinicio.
    last_played: Option<(i64, u64)>,
    /// Último paquete aceptado en orden de llegada, para medir jitter.
    last_push: Option<(i64, Duration, u64)>,
    /// Estimación de jitter en ms (promedio móvil exponencial).
    jitter_ms: f64,
    decoder_reset_pending: bool,
}

fn add_signed_ms(base: Duration, ms: i64) -> Duration {
    if ms >= 0 {
        base + Duration::from_millis(ms as u64)
    } else {
        base.checked_sub(Duration::from_millis((-ms) as u64))
            .unwrap_or(Duration::ZERO)
    }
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
        let (anchor_seq, anchor_arrival, _) = self.anchor?;
        let offset_ms = (seq_ext - anchor_seq) * (FRAME_MS as i64);
        Some(add_signed_ms(anchor_arrival, offset_ms) + self.target_delay())
    }

    /// Reinicio del emisor: se borra el buffer y este paquete abre época nueva.
    fn resync(&mut self, seq_ext: i64, pts_us: u64, opus: &[u8], arrival: Duration) -> PushOutcome {
        self.packets.clear();
        self.buffered_bytes = opus.len();
        self.next_seq = Some(seq_ext);
        self.highest_seq = Some(seq_ext);
        self.anchor = Some((seq_ext, arrival, pts_us));
        self.last_played = None;
        self.last_push = Some((seq_ext, arrival, pts_us));
        self.jitter_ms = 0.0;
        self.decoder_reset_pending = true;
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
        if self.packets.len() >= MAX_BUFFERED_PACKETS
            || self.buffered_bytes + opus.len() > MAX_BUFFERED_BYTES
        {
            return PushOutcome::DroppedFull;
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
            self.anchor = Some((seq_ext, arrival, pts_us));
            self.last_push = Some((seq_ext, arrival, pts_us));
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
            if previous_pts.is_some_and(|prev| pts_us + 400_000 < prev) {
                return self.resync(seq_ext, pts_us, opus, arrival);
            }
        }
        // Reinicio del celular: el `pts` salta lejos de lo predicho.
        if let Some(predicted) = self.predicted_pts(seq_ext) {
            let pts_jump = predicted.abs_diff(pts_us);
            let seq_regressed = seq_ext + SEQ_REGRESSION < next
                && pts_us + 1_000_000 < predicted;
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
                pts + ((lowest - 1 - next) as u64) * FRAME_MS * 1_000,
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
}

impl Drop for RemoteStreamGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Abre la pista de reunión de un micrófono remoto (mismas etapas que un mic
/// local: la supresión de ruido va en el escritor, el tap sale decodificado).
/// Si el id no está registrado, devuelve el mismo
/// [`AudioError::InputDeviceNotFound`] que un micrófono local que no está.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_remote_mic(
    path: &Path,
    meter: LevelMeter,
    events: std::sync::mpsc::Sender<CaptureEvent>,
    noise_suppression: &str,
    remote_id: &str,
    requested_id: &str,
    stt_tap: Option<SyncSender<AudioTapChunk>>,
    origin: Instant,
    english: bool,
) -> Result<(RemoteStreamGuard, crate::TrackWriter, String), AudioError> {
    let inner =
        lookup(remote_id).ok_or_else(|| AudioError::InputDeviceNotFound(requested_id.to_string()))?;
    let name = inner.name.clone();
    tracing::info!(%name, "usando micrófono remoto");

    let (tx, rx) = std::sync::mpsc::channel::<TimedBuffer>();
    let spec = hound::WavSpec {
        channels: CHANNELS,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let writer = if let Some(noise_level) = NoiseLevel::parse(noise_suppression) {
        let proc = MicNoiseProcessor::new(CHANNELS, SAMPLE_RATE, noise_level);
        tracing::info!(
            rate = SAMPLE_RATE,
            channels = CHANNELS,
            level = ?noise_level,
            "supresión de ruido activa en micrófono remoto"
        );
        spawn_writer(
            path.to_path_buf(),
            proc.out_spec(),
            SAMPLE_RATE,
            CHANNELS,
            Stage::Noise(Box::new(proc)),
            rx,
            CaptureTrack::Mic,
        )
    } else {
        spawn_writer(
            path.to_path_buf(),
            spec,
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
        .map_err(AudioError::Io)?;
    Ok((
        RemoteStreamGuard {
            stop,
            join: Some(join),
        },
        writer,
        name,
    ))
}

/// Posición en la sesión de un `pts`, desde el ancla de la sesión.
fn session_at(anchor_session: Duration, anchor_pts: u64, pts_us: u64) -> Duration {
    if pts_us >= anchor_pts {
        anchor_session + Duration::from_micros(pts_us - anchor_pts)
    } else {
        anchor_session.saturating_sub(Duration::from_micros(anchor_pts - pts_us))
    }
}

/// Hilo consumidor de la pista de reunión: sigue el registro por id (no al
/// handle), así una desconexión deja silencio en la pista, avisa una vez y la
/// vuelta del mismo id retoma sola. La posición de cada bloque sale del `pts`
/// anclado al primer paquete (ver la compensación en la doc del módulo).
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
    let mut anchor: Option<(Duration, u64)> = None; // (sessión, pts)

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
        anchor: &mut Option<(Duration, u64)>,
        origin: Instant,
        inner: &RemoteInner,
        pts_us: u64,
    ) -> Duration {
        if anchor.is_none() {
            let session = origin.elapsed();
            let at = session
                .saturating_sub(inner.target_delay())
                .saturating_sub(FRAME_DUR);
            *anchor = Some((at, pts_us));
        }
        let (anchor_session, anchor_pts) = anchor.expect("ancla recién puesta");
        session_at(anchor_session, anchor_pts, pts_us)
    }
}

/// Consumidor liviano para [`crate::monitor_inputs`]: decodifica en orden y
/// solo publica el nivel; no graba ni manda al tap. Sigue el registro por id.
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
            while !stop.load(Ordering::Relaxed) {
                let Some(inner) = lookup(&remote_id) else {
                    meter.observe(0.0);
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                if current_generation != Some(inner.generation) {
                    current_generation = Some(inner.generation);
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
        let mut play = |b: &mut JitterBuffer, k: u32, packets: &mut i32, plcs: &mut i32, last: &mut Option<u32>| {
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

        // Sin consumir: el buffer nunca pasa del tope, pase lo que pase.
        for i in 0..1000u32 {
            b.push(i, u64::from(i) * 20_000, &pk(), ms(0));
        }
        assert_eq!(b.buffered_len(), MAX_BUFFERED_PACKETS);
        assert!(b.buffered_bytes() <= MAX_BUFFERED_BYTES);
        assert_eq!(b.push(5000, 100_000_000, &pk(), ms(0)), PushOutcome::DroppedFull);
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
        assert_eq!(reader.spec().sample_rate, SAMPLE_RATE);
        assert_eq!(reader.spec().channels, CHANNELS);
        let samples: Vec<f32> = reader.into_samples::<f32>().map(Result::unwrap).collect();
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
        let samples: Vec<f32> = reader.into_samples::<f32>().map(Result::unwrap).collect();
        assert!(samples.iter().any(|s| s.abs() > 0.05), "hay tono en el WAV");
        let _ = std::fs::remove_dir_all(mic_path.parent().unwrap());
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
}
