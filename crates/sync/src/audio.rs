//! Audio del celular en el PC: el micrófono por una conexión QUIC aparte.
//!
//! Va en su propio ALPN ([`AUDIO_ALPN`]), que abre el celular con el mismo
//! endpoint de iroh. Los ALPN que ya existían no cambian: un equipo viejo no
//! se entera de esta conexión.
//!
//! 1. El celular abre un bi-stream y manda [`AudioHello`] (un frame JSON, como
//!    los mensajes). El PC contesta [`AudioReply`]: solo acepta un equipo
//!    pareado con la función [`crate::feature::MIC`] prendida y si quien recibe
//!    el audio quiere ([`Desktop::on_audio`]).
//! 2. Cada paquete Opus va en un datagrama QUIC: `[u32 BE seq][u64 BE pts_us][payload]`.
//!    `pts_us` usa **el mismo reloj monotónico del celular** que los cuadros de
//!    video (`VideoFrame::pts_us` de `atic/video/2`): quien recibe sincroniza
//!    audio y video comparando esos `pts_us`, sin otro reloj de sesión.
//! 3. En el sentido contrario van frames JSON de control ([`AudioControl`]):
//!    parar o silenciar.
//!
//! Quien manda no acumula atraso: si un paquete no cabe en un datagrama o la
//! cola está llena, se descarta el más viejo y va el nuevo. Solo hay un audio
//! por equipo: uno nuevo reemplaza al anterior en el PC.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use iroh::endpoint::{ConnectOptions, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Notify};

use crate::proto::{read_frame_max, write_frame};

/// El ALPN del audio: un cambio incompatible cambia el número.
pub const AUDIO_ALPN: &[u8] = b"atic/audio/1";

/// `true` si la conexión es de audio.
pub fn is_audio_alpn(alpn: &[u8]) -> bool {
    alpn == AUDIO_ALPN
}

/// Tope de un paquete Opus (20 ms a 48 kHz mono no llega a 1 KB; sobra doble).
pub const MAX_AUDIO_PACKET: usize = 4096;
/// La cabecera de un paquete en su datagrama: `seq` y `pts_us`.
const HEAD: usize = 12;
/// Tope de un mensaje JSON del audio (saludo y control).
const MAX_AUDIO_MESSAGE: u32 = 16 * 1024;
/// Paquetes en espera de quien manda: con la cola llena se descarta el más viejo.
/// El envío parte al tiro, así que solo se llena mientras se conecta: 200 ms, para no
/// partir con audio viejo.
const QUEUE: usize = 10;
/// Tope de los datagramas que esperan salir por la red (el de QUIC, 1 MB, serían
/// minutos de voz atrasada). Lleno, se descarta el más viejo.
const DATAGRAMS: usize = 4 * 1024;
/// Paquetes en espera de quien recibe: con la cola llena se descarta el que llega.
const INTAKE: usize = 256;
/// Cuánto se espera el saludo de quien abre la conexión.
const HELLO_WAIT: Duration = Duration::from_secs(10);

/// Lo que el celular manda al abrir el audio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioHello {
    /// `opus` por ahora.
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub frame_ms: u32,
}

impl Default for AudioHello {
    fn default() -> Self {
        Self { codec: "opus".into(), sample_rate: 48_000, channels: 1, frame_ms: 20 }
    }
}

impl AudioHello {
    /// Rangos sanos: Opus conocido y tasas que el PC sabe tratar.
    pub fn valid(&self) -> bool {
        self.codec == "opus"
            && (8_000..=48_000).contains(&self.sample_rate)
            && (1..=2).contains(&self.channels)
            && (5..=100).contains(&self.frame_ms)
    }
}

/// La respuesta del PC al [`AudioHello`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AudioReply {
    pub fn ok() -> Self {
        Self { ok: true, ..Self::default() }
    }

    pub fn refused(reason: impl Into<String>) -> Self {
        Self { ok: false, reason: Some(reason.into()), ..Self::default() }
    }
}

/// Un paquete de audio que llega al PC. `seq` crece por paquete sin repetir en
/// la sesión; los huecos son paquetes descartados por atraso, nunca atraso acumulado.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioPacket {
    pub seq: u32,
    /// Del mismo reloj monotónico del celular que los `pts_us` del video: sirve
    /// para sincronizar audio y video.
    pub pts_us: u64,
    pub data: Vec<u8>,
}

/// Lo que el PC le pide al celular por el audio abierto (sentido contrario a los paquetes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioControl {
    /// Dejar de mandar audio y cerrar.
    Stop,
    /// Silenciar o reactivar el micrófono.
    Mute { on: bool },
}

/// Arma el datagrama de un paquete: `[seq BE][pts_us BE][payload]`.
pub fn encode_packet(seq: u32, pts_us: u64, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_AUDIO_PACKET {
        bail!("paquete de audio demasiado grande ({} bytes)", payload.len());
    }
    let mut out = Vec::with_capacity(HEAD + payload.len());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&pts_us.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Lee un paquete de un datagrama. `None` si no cabe la cabecera o pasa el tope.
pub fn decode_packet(bytes: &[u8]) -> Option<AudioPacket> {
    if bytes.len() < HEAD || bytes.len() - HEAD > MAX_AUDIO_PACKET {
        return None;
    }
    Some(AudioPacket {
        seq: u32::from_be_bytes(bytes[0..4].try_into().ok()?),
        pts_us: u64::from_be_bytes(bytes[4..HEAD].try_into().ok()?),
        data: bytes[HEAD..].to_vec(),
    })
}

/// Mete un paquete en la cola de quien manda descartando el más viejo si está llena.
fn push_packet(queue: &mut VecDeque<AudioPacket>, packet: AudioPacket, cap: usize) {
    while queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(packet);
}

// --- Lado del celular (quien manda) ---------------------------------------------------

/// Lo que llega del PC mientras el celular manda audio.
pub type AudioControlHandler = dyn Fn(AudioControl) + Send + Sync;

/// Manda paquetes Opus sin acumular atraso. Soltarlo corta el audio.
pub struct AudioSender {
    inner: Arc<AudioInner>,
}

struct AudioInner {
    queue: Mutex<VecDeque<AudioPacket>>,
    notify: Notify,
    closed: AtomicBool,
    seq: AtomicU32,
}

impl AudioSender {
    fn new() -> Self {
        Self {
            inner: Arc::new(AudioInner {
                queue: Mutex::new(VecDeque::new()),
                notify: Notify::new(),
                closed: AtomicBool::new(false),
                seq: AtomicU32::new(0),
            }),
        }
    }

    /// Encola el paquete `payload` (Opus) de `pts_us` en la cola. `pts_us` usa
    /// el mismo reloj monotónico del celular que los cuadros de video, para
    /// sincronizarlos. `false` si el paquete pasa el tope o la sesión terminó.
    /// Si la cola está llena, se descarta el paquete más viejo: nunca se acumula atraso.
    pub fn send(&self, pts_us: u64, payload: Vec<u8>) -> bool {
        if payload.len() > MAX_AUDIO_PACKET || self.inner.closed.load(Ordering::Relaxed) {
            return false;
        }
        let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed);
        push_packet(&mut self.inner.queue.lock().unwrap_or_else(|p| p.into_inner()), AudioPacket { seq, pts_us, data: payload }, QUEUE);
        self.inner.notify.notify_waiters();
        true
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Relaxed)
    }
}

impl Drop for AudioSender {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.notify.notify_waiters();
    }
}

/// Abre el audio con el PC `desktop` y empieza a aceptar paquetes. Lo que pida
/// el PC (parar, silenciar) llega a `on_control`; al terminar llega `on_end`,
/// con el motivo si fue un error. Hace falta estar dentro de un runtime de tokio.
pub(crate) fn start_sender(
    endpoint: Endpoint,
    desktop: impl Into<EndpointAddr>,
    on_control: Arc<AudioControlHandler>,
    on_end: Box<dyn FnOnce(Option<String>) + Send>,
) -> AudioSender {
    let sender = AudioSender::new();
    let inner = sender.inner.clone();
    let addr = desktop.into();
    tokio::spawn(async move {
        let result = run_sender(endpoint, addr, inner, on_control).await;
        on_end(result.err().map(|e| format!("{e:#}")));
    });
    sender
}

async fn run_sender(endpoint: Endpoint, addr: EndpointAddr, inner: Arc<AudioInner>, on_control: Arc<AudioControlHandler>) -> Result<()> {
    let transport = iroh::endpoint::QuicTransportConfig::builder().datagram_send_buffer_size(DATAGRAMS).build();
    let options = ConnectOptions::new().with_transport_config(transport);
    let connecting = endpoint.connect_with_opts(addr, AUDIO_ALPN, options).await.map_err(|e| anyhow::anyhow!("No se pudo llegar al PC: {e:#}"))?;
    let conn = connecting.await.map_err(|e| anyhow::anyhow!("No se pudo llegar al PC: {e:#}"))?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_frame(&mut send, &AudioHello::default()).await?;
    let reply: AudioReply = read_frame_max(&mut recv, MAX_AUDIO_MESSAGE).await?.context("El PC cerró sin responder.")?;
    if !reply.ok {
        bail!(reply.reason.unwrap_or_else(|| "El PC no aceptó el audio.".into()));
    }
    let mut controls = tokio::spawn(read_controls(recv, on_control));
    let result = tokio::select! {
        sent = pump(&conn, &inner) => sent.context("Se cortó el audio."),
        _ = &mut controls => Ok(()),
    };
    let _ = send.finish();
    controls.abort();
    conn.close(0u32.into(), b"fin");
    result
}

async fn read_controls(mut recv: RecvStream, on_control: Arc<AudioControlHandler>) {
    while let Ok(Some(control)) = read_frame_max::<_, AudioControl>(&mut recv, MAX_AUDIO_MESSAGE).await {
        if control == AudioControl::Stop {
            on_control(control);
            break;
        }
        on_control(control);
    }
}

/// Manda los paquetes de la cola en datagramas hasta que se suelta el `AudioSender`.
/// Un paquete que no cabe en un datagrama se descarta, sin esperar nada.
async fn pump(conn: &Connection, inner: &Arc<AudioInner>) -> Result<()> {
    loop {
        let notified = inner.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let packet = { inner.queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front() };
        let Some(packet) = packet else {
            if inner.closed.load(Ordering::Relaxed) {
                return Ok(());
            }
            notified.await;
            continue;
        };
        let bytes = encode_packet(packet.seq, packet.pts_us, &packet.data)?;
        let fits = conn.max_datagram_size().is_none_or(|max| bytes.len() <= max);
        if !fits {
            continue;
        }
        if conn.send_datagram(bytes.into()).is_err() {
            bail!("se cortó el envío de audio");
        }
    }
}

// --- Lado del PC (quien recibe) -------------------------------------------------------

/// Un audio que llega al PC: los paquetes y el canal para pedirle cosas al celular.
pub struct AudioLink {
    pub device_id: String,
    pub hello: AudioHello,
    pub packets: mpsc::Receiver<AudioPacket>,
    pub control: mpsc::UnboundedSender<AudioControl>,
}

/// Quien recibe el audio en el PC: recibe cada pedido y decide (`Err(motivo)` lo rechaza).
pub type AudioHandler = dyn Fn(AudioLink) -> std::result::Result<(), String> + Send + Sync;

/// Avisa el rechazo y espera a que el otro lado cierre, como hace el video.
async fn refuse_audio(send: &mut SendStream, reason: String) {
    let _ = write_frame(send, &AudioReply::refused(reason)).await;
    let _ = send.finish();
    let _ = send.stopped().await;
}

/// Atiende una conexión `atic/audio/1` en el PC. `decided` lo decide `desktop.rs`
/// (equipo de confianza, [`crate::feature::MIC`] prendida y handler presente);
/// `Err` lleva el motivo del rechazo.
pub(crate) async fn serve_audio(conn: Connection, decided: std::result::Result<Arc<AudioHandler>, String>) -> Result<()> {
    let device_id = conn.remote_id().to_string();
    let (mut send, mut recv) = tokio::time::timeout(HELLO_WAIT, conn.accept_bi()).await.context("no saludó a tiempo")??;
    let hello: AudioHello = tokio::time::timeout(HELLO_WAIT, read_frame_max(&mut recv, MAX_AUDIO_MESSAGE))
        .await
        .context("no saludó a tiempo")??
        .context("cerró sin saludar")?;
    if !hello.valid() {
        refuse_audio(&mut send, "Formato de audio no soportado.".to_string()).await;
        return Ok(());
    }
    let handler = match decided {
        Ok(handler) => handler,
        Err(reason) => {
            refuse_audio(&mut send, reason).await;
            return Ok(());
        }
    };
    let (packets_tx, packets) = mpsc::channel(INTAKE);
    let (control, mut control_rx) = mpsc::unbounded_channel();
    if let Err(reason) = handler(AudioLink { device_id: device_id.clone(), hello, packets, control: control.clone() }) {
        refuse_audio(&mut send, reason).await;
        return Ok(());
    }
    drop(control);
    write_frame(&mut send, &AudioReply::ok()).await?;
    loop {
        tokio::select! {
            datagram = conn.read_datagram() => {
                let Ok(bytes) = datagram else {
                    tracing::debug!("audio de {device_id}: se cortó la lectura de datagramas");
                    return Ok(());
                };
                let Some(packet) = decode_packet(&bytes) else { continue };
                match packets_tx.try_send(packet) {
                    Ok(()) => {}
                    // Quien recibe se atrasó: este paquete se pierde, los siguientes siguen.
                    Err(mpsc::error::TrySendError::Full(_)) => continue,
                    // Dejó de escuchar: se corta el audio.
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        tracing::debug!("audio de {device_id}: quien recibía dejó de escuchar");
                        let _ = write_frame(&mut send, &AudioControl::Stop).await;
                        send.finish().ok();
                        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                        return Ok(());
                    }
                }
            }
            control = control_rx.recv() => {
                let Some(control) = control else {
                    tracing::debug!("audio de {device_id}: se cerró el canal de control");
                    send.finish().ok();
                    return Ok(());
                };
                write_frame(&mut send, &control).await?;
                if control == AudioControl::Stop {
                    // Esperar a que el otro cierre: cerrar de golpe perdería el `stop`
                    // que acaba de salir, como le pasa a un rechazo apurado.
                    send.finish().ok();
                    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                    conn.close(0u32.into(), b"fin");
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_paquete_va_y_vuelve() {
        let bytes = encode_packet(7, 33_366, &[1, 2, 3]).unwrap();
        assert_eq!(bytes.len(), HEAD + 3);
        assert_eq!(decode_packet(&bytes), Some(AudioPacket { seq: 7, pts_us: 33_366, data: vec![1, 2, 3] }));
        assert_eq!(decode_packet(&bytes[..HEAD - 1]), None);
        assert_eq!(decode_packet(&vec![0u8; HEAD + MAX_AUDIO_PACKET + 1]), None);
        assert!(encode_packet(0, 0, &vec![0u8; MAX_AUDIO_PACKET + 1]).is_err());
    }

    #[test]
    fn el_saludo_y_el_control_se_ven_como_en_la_especificacion() {
        assert_eq!(
            serde_json::to_string(&AudioHello::default()).unwrap(),
            r#"{"codec":"opus","sample_rate":48000,"channels":1,"frame_ms":20}"#
        );
        assert_eq!(serde_json::to_string(&AudioReply::ok()).unwrap(), r#"{"ok":true}"#);
        assert_eq!(serde_json::to_string(&AudioControl::Stop).unwrap(), r#"{"type":"stop"}"#);
        assert_eq!(serde_json::to_string(&AudioControl::Mute { on: true }).unwrap(), r#"{"type":"mute","on":true}"#);
        let back: AudioControl = serde_json::from_str(r#"{"type":"mute","on":false}"#).unwrap();
        assert_eq!(back, AudioControl::Mute { on: false });
        assert!(AudioHello::default().valid());
        assert!(!AudioHello { codec: "aac".into(), ..AudioHello::default() }.valid());
        assert!(!AudioHello { sample_rate: 0, ..AudioHello::default() }.valid());
    }

    #[test]
    fn la_cola_llena_descarta_el_mas_viejo() {
        let sender = AudioSender::new();
        for i in 0..(QUEUE as u64 + 10) {
            assert!(sender.send(i * 20_000, vec![i as u8]));
        }
        // Nunca pasa de QUEUE y el primero que queda es el primero que no se descartó.
        let queue = sender.inner.queue.lock().unwrap();
        assert_eq!(queue.len(), QUEUE);
        assert_eq!(queue.front().unwrap().seq, 10);
        assert_eq!(queue.back().unwrap().seq, (QUEUE + 10 - 1) as u32);
        // Un paquete más grande que el tope no sale y no consume seq.
        assert!(!sender.send(0, vec![0u8; MAX_AUDIO_PACKET + 1]));
        assert_eq!(sender.inner.seq.load(Ordering::Relaxed), (QUEUE + 10) as u32);
    }

    /// Dos endpoints en este equipo, sin relay ni descubrimiento: `b` atiende el audio.
    async fn pair_of_endpoints() -> (Endpoint, Endpoint, EndpointAddr) {
        use iroh::endpoint::presets;
        let bind = |alpns: Vec<Vec<u8>>| async move {
            Endpoint::builder(presets::Minimal).clear_ip_transports().bind_addr("127.0.0.1:0").unwrap().alpns(alpns).bind().await.unwrap()
        };
        let b = bind(vec![AUDIO_ALPN.to_vec()]).await;
        let a = bind(vec![]).await;
        let addr = EndpointAddr::new(b.id()).with_ip_addr(b.bound_sockets()[0]);
        (a, b, addr)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn los_paquetes_llegan_en_orden_y_el_control_vuelve() {
        let (a, b, addr) = pair_of_endpoints().await;
        let (link_tx, mut link_rx) = mpsc::unbounded_channel::<AudioLink>();
        let handler: Arc<AudioHandler> = Arc::new(move |link| {
            let _ = link_tx.send(link);
            Ok(())
        });
        let server = tokio::spawn(async move {
            let incoming = b.accept().await.expect("sin conexión entrante");
            let conn = incoming.accept().unwrap().await.unwrap();
            serve_audio(conn, Ok(handler)).await
        });
        let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel::<AudioControl>();
        let (end_tx, end_rx) = tokio::sync::oneshot::channel::<Option<String>>();
        let sender = start_sender(
            a.clone(),
            addr,
            Arc::new(move |c| {
                let _ = ctl_tx.send(c);
            }),
            Box::new(move |reason| {
                let _ = end_tx.send(reason);
            }),
        );
        let mut link = tokio::time::timeout(Duration::from_secs(10), link_rx.recv()).await.unwrap().unwrap();
        assert_eq!(link.hello, AudioHello::default());
        // De a uno, como el micrófono: una ráfaga más grande que la cola bota lo viejo.
        for i in 0..100u64 {
            assert!(sender.send(i * 20_000, vec![i as u8; 4]));
            let packet = tokio::time::timeout(Duration::from_secs(10), link.packets.recv()).await.unwrap().unwrap();
            assert_eq!((packet.seq, packet.pts_us), (i as u32, i * 20_000), "paquete {i}");
        }
        assert!(link.control.send(AudioControl::Mute { on: true }).is_ok());
        let ctl = tokio::time::timeout(Duration::from_secs(10), ctl_rx.recv()).await.unwrap().unwrap();
        assert_eq!(ctl, AudioControl::Mute { on: true });
        // Soltar el emisor corta el audio: el PC deja de recibir y el cliente termina.
        drop(sender);
        let end = tokio::time::timeout(Duration::from_secs(10), end_rx).await.unwrap().unwrap();
        assert_eq!(end, None);
        let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn un_audio_rechazado_le_llega_el_motivo_al_celular() {
        let (a, b, addr) = pair_of_endpoints().await;
        let server = tokio::spawn(async move {
            let incoming = b.accept().await.expect("sin conexión entrante");
            let conn = incoming.accept().unwrap().await.unwrap();
            serve_audio(conn, Err("Este celular no está pareado.".to_string())).await
        });
        let (end_tx, mut end_rx) = tokio::sync::oneshot::channel::<Option<String>>();
        let _sender = start_sender(a.clone(), addr, Arc::new(|_| {}), Box::new(move |reason| {
            let _ = end_tx.send(reason);
        }));
        let reason = tokio::time::timeout(Duration::from_secs(10), &mut end_rx).await.unwrap().unwrap();
        assert!(reason.as_deref().unwrap_or_default().contains("no está pareado"), "{reason:?}");
        let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    }
}
