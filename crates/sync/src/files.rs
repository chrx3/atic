//! Archivos entre el celular y el PC, cada uno por su propia corriente.
//!
//! La corriente de mensajes lleva cosas chicas; un archivo de cientos de MB la
//! frenaría y tendría que pasar entero por la memoria. Acá cada archivo abre
//! una corriente de un solo sentido: primero un [`FileHeader`] encuadrado como
//! cualquier mensaje y detrás los bytes, que van y vienen del disco por partes.
//!
//! Si los dos lados anuncian [`crate::feature::FILE_OFFER`], el archivo se ofrece
//! primero: quien manda escribe solo el encabezado (con [`FileHeader::offer`]) y
//! espera la respuesta, que llega por la corriente de mensajes. Quien recibe decide
//! con el encabezado (el tamaño, si lo pidió, lo que diga el usuario) antes de que
//! viaje un byte del contenido.
//!
//! Con [`crate::feature::FILE_RESUME`] lo que alcanzó a llegar de un archivo cortado
//! queda en `.<key>.part` y la respuesta dice desde qué byte seguir.

use std::{
    collections::HashMap,
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, SystemTime},
};

use anyhow::{bail, Context, Result};
use iroh::endpoint::{Connection, QuicTransportConfig, QuicTransportConfigBuilder, RecvStream, SendStream, WriteError};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{oneshot, watch},
};

use crate::lock::MutexExt;

use crate::proto::{file_key_ok, read_frame, safe_file_name, write_frame, FileHeader, MAX_FILE_BYTES};

const CHUNK: usize = 64 * 1024;
/// Cada cuánto se avisa el avance: más seguido no se nota y cuesta.
const PROGRESS_EVERY: u64 = 512 * 1024;

/// Cuánto espera quien ofrece un archivo a que el otro lado conteste (allá puede
/// haber una persona decidiendo).
pub const OFFER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Si el otro lado corta la corriente sin contestar, cuánto se espera la respuesta
/// que puede venir atrás por la corriente de mensajes.
const ANSWER_GRACE: Duration = Duration::from_secs(2);
/// Códigos al cortar la corriente de un archivo que no se va a mandar o recibir.
const CODE_DECLINED: u32 = 1;
const CODE_TOO_LARGE: u32 = 2;
const CODE_CANCELED: u32 = 3;

/// Lo que se deja libre en el disco de quien recibe: un archivo que lo llenara
/// hasta el último byte dejaría al equipo sin poder guardar nada más.
const FREE_MARGIN: u64 = 128 << 20;
/// Cuánto se guarda un archivo a medias que nadie volvió a pedir.
const PARTIAL_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Cuánto espera una bajada el parcial que todavía tiene otra de una conexión ya
/// cortada (tarda un instante en darse cuenta y soltarlo).
const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// Por qué no salió un archivo sin que sea una falla: viene dentro del error de
/// quien lo manda (`error.downcast_ref::<SendRefused>()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendRefused {
    /// Quien lo recibía dijo que no.
    #[error("el otro equipo no aceptó el archivo")]
    Declined,
    /// Pasa el tope, acá o según quien lo recibía. Puede ser que no le quede
    /// espacio, o que su Atic sea de antes de quitar el tope de 2 GB.
    #[error("el archivo es demasiado grande para el otro equipo: no le queda espacio, o su Atic es antiguo y recibe hasta 2 GB")]
    TooLarge,
    /// Nadie contestó a tiempo.
    #[error("el otro equipo no contestó si aceptaba el archivo")]
    NoAnswer,
}

/// Lo que contesta quien recibe un archivo ofrecido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileAnswer {
    pub accept: bool,
    /// Se rechazó por el tamaño del encabezado.
    pub too_large: bool,
    /// Desde qué byte seguir ([`crate::feature::FILE_RESUME`]); 0, desde el principio.
    pub offset: u64,
}

impl FileAnswer {
    fn refusal(self) -> Option<SendRefused> {
        match (self.accept, self.too_large) {
            (true, _) => None,
            (false, true) => Some(SendRefused::TooLarge),
            (false, false) => Some(SendRefused::Declined),
        }
    }
}

/// Las respuestas que espera un lado, por el `id` del archivo ofrecido: la sesión
/// las entrega cuando llegan por la corriente de mensajes.
#[derive(Clone, Default)]
pub(crate) struct Answers(Arc<Mutex<HashMap<String, oneshot::Sender<FileAnswer>>>>);

impl Answers {
    fn wait(&self, id: &str) -> oneshot::Receiver<FileAnswer> {
        let (tx, rx) = oneshot::channel();
        self.0.lock_or_recover().insert(id.to_string(), tx);
        rx
    }

    fn forget(&self, id: &str) {
        self.0.lock_or_recover().remove(id);
    }

    /// Llegó la respuesta para `id`. Una que nadie espera se ignora.
    pub(crate) fn deliver(&self, id: &str, answer: FileAnswer) {
        if let Some(tx) = self.0.lock_or_recover().remove(id) {
            let _ = tx.send(answer);
        }
    }

    /// Se cortó la sesión: quien esperaba deja de esperar.
    pub(crate) fn clear(&self) {
        self.0.lock_or_recover().clear();
    }
}

/// Cuánto puede ir en vuelo por una corriente. El de iroh (1,25 MB) alcanza para
/// 100 Mb/s con 100 ms de ida y vuelta: por relay o con datos móviles un archivo
/// grande quedaba frenado aunque la red diera más. Lo pone quien recibe.
/// Medido con 80 ms de ida y vuelta: 12 MB/s con el de iroh, 40 MB/s con este.
const STREAM_WINDOW: u32 = 8 << 20;

/// El transporte de QUIC de los dos lados, con [`STREAM_WINDOW`].
pub(crate) fn transport_builder() -> QuicTransportConfigBuilder {
    QuicTransportConfig::builder().stream_receive_window(STREAM_WINDOW.into()).send_window(2 * u64::from(STREAM_WINDOW))
}

pub(crate) fn transport() -> QuicTransportConfig {
    transport_builder().build()
}

/// Se cortó a pedido: el envío o la bajada no falló.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("se canceló")]
pub(crate) struct Canceled;

/// La señal para cortar un archivo a medio camino.
#[derive(Clone)]
pub(crate) struct Cancel(watch::Receiver<bool>);

impl Cancel {
    /// Uno que nadie puede cancelar.
    pub(crate) fn never() -> Self {
        Cancel(watch::channel(false).1)
    }

    /// No vuelve mientras no se cancele, tampoco si ya nadie puede hacerlo.
    async fn canceled(&mut self) {
        if self.0.wait_for(|canceled| *canceled).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Los archivos en camino de una sesión, por id, para cancelarlos.
#[derive(Clone, Default)]
pub(crate) struct Transfers(Arc<Mutex<HashMap<String, (u64, watch::Sender<bool>)>>>);

impl Transfers {
    /// Anota uno que empieza; se borra al soltar la guarda.
    pub(crate) fn start(&self, id: &str) -> Transfer {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(false);
        self.0.lock_or_recover().insert(id.to_string(), (token, tx));
        Transfer { transfers: self.clone(), id: id.to_string(), token, cancel: Cancel(rx) }
    }

    /// `false` si no hay ninguno con ese id.
    pub(crate) fn cancel(&self, id: &str) -> bool {
        self.0.lock_or_recover().get(id).is_some_and(|(_, tx)| tx.send(true).is_ok())
    }
}

/// Un archivo anotado en [`Transfers`].
pub(crate) struct Transfer {
    transfers: Transfers,
    id: String,
    token: u64,
    pub(crate) cancel: Cancel,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let mut live = self.transfers.0.lock_or_recover();
        // Si otro con el mismo id lo reemplazó, ese sigue.
        if live.get(&self.id).is_some_and(|(token, _)| *token == self.token) {
            live.remove(&self.id);
        }
    }
}

/// Qué contenido es un archivo, para seguirlo si se corta ([`FileHeader::key`]):
/// su ruta real, su tamaño y cuándo cambió. FNV-1a de 128 bits, que no cambia
/// entre versiones de Rust ni suma dependencias; no necesita ser criptográfico.
fn file_key(path: &Path, len: u64, modified: SystemTime) -> String {
    const PRIME: u128 = 0x0000000001000000000000000000013B;
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let since = modified.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_else(|e| e.duration());
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    // El 0 separa la ruta de los números: ninguna ruta lo lleva.
    for part in [real.as_os_str().as_encoded_bytes(), &[0], &len.to_le_bytes(), &since.as_nanos().to_le_bytes()] {
        for byte in part {
            hash = (hash ^ u128::from(*byte)).wrapping_mul(PRIME);
        }
    }
    format!("{hash:032x}")
}

/// Manda `path` por una corriente nueva de `conn`. `progress` recibe los bytes
/// enviados y el total.
pub async fn send(conn: &Connection, header: FileHeader, path: &Path, progress: impl FnMut(u64, u64)) -> Result<()> {
    send_plain(conn, header, path, Cancel::never(), progress).await
}

/// Como [`send`], pudiendo cancelarlo: es el camino con un equipo que no contesta
/// ofrecimientos.
pub(crate) async fn send_plain(conn: &Connection, header: FileHeader, path: &Path, cancel: Cancel, progress: impl FnMut(u64, u64)) -> Result<()> {
    send_inner(conn, header, path, None, false, cancel, progress).await
}

/// Como [`send`], ofreciendo primero ([`crate::feature::FILE_OFFER`]): manda el
/// encabezado y no sigue hasta que el otro lado acepte. Si no acepta, el error
/// lleva un [`SendRefused`] y no viajó nada del contenido. Con `resume`
/// ([`crate::feature::FILE_RESUME`]) sigue desde donde el otro lado diga.
pub(crate) async fn send_offered(
    conn: &Connection,
    mut header: FileHeader,
    path: &Path,
    answers: &Answers,
    resume: bool,
    cancel: Cancel,
    progress: impl FnMut(u64, u64),
) -> Result<()> {
    header.offer = true;
    let answer = answers.wait(&header.id);
    // Al soltarlo deja de esperar la respuesta, también si el envío se abandona a medias.
    let _waiting = Waiting { answers, id: header.id.clone() };
    send_inner(conn, header, path, Some(answer), resume, cancel, progress).await
}

/// Una respuesta que se espera: al soltarlo, ya no.
struct Waiting<'a> {
    answers: &'a Answers,
    id: String,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.answers.forget(&self.id);
    }
}

async fn send_inner(
    conn: &Connection,
    mut header: FileHeader,
    path: &Path,
    answer: Option<oneshot::Receiver<FileAnswer>>,
    resume: bool,
    mut cancel: Cancel,
    mut progress: impl FnMut(u64, u64),
) -> Result<()> {
    if header.size > MAX_FILE_BYTES {
        return Err(SendRefused::TooLarge.into());
    }
    let mut file = tokio::fs::File::open(path).await.context("no se pudo abrir el archivo")?;
    // Con qué cambió el archivo cuando se armó la clave, para no terminar de
    // mandar uno que se mezcló con su versión nueva.
    let mut stamp = None;
    if resume && answer.is_some() {
        let meta = file.metadata().await?;
        if meta.len() != header.size {
            bail!("el archivo cambió mientras se mandaba");
        }
        if let Ok(modified) = meta.modified() {
            header.key = Some(file_key(path, meta.len(), modified));
            stamp = Some(modified);
        }
    }
    let mut stream = conn.open_uni().await.context("no se pudo abrir la corriente")?;
    write_frame(&mut stream, &header).await?;
    let mut offset = 0;
    if let Some(mut answer) = answer {
        let got = tokio::select! {
            got = &mut answer => got.ok(),
            stopped = stream.stopped() => match stopped {
                // El otro lado soltó la corriente: su respuesta puede venir un poco atrás.
                Ok(_) => tokio::time::timeout(ANSWER_GRACE, &mut answer).await.ok().and_then(|got| got.ok()),
                Err(e) => bail!("se cortó la conexión: {e}"),
            },
            _ = cancel.canceled() => return Err(abort(&mut stream)),
            _ = tokio::time::sleep(OFFER_TIMEOUT) => None,
        };
        let refused = match got {
            Some(got) => got.refusal(),
            None => Some(SendRefused::NoAnswer),
        };
        if let Some(refused) = refused {
            let code = if refused == SendRefused::TooLarge { CODE_TOO_LARGE } else { CODE_DECLINED };
            let _ = stream.reset(code.into());
            return Err(refused.into());
        }
        // Sin `resume` no se anunció la clave: quien recibe no puede pedir seguir.
        offset = got.map_or(0, |got| got.offset);
        if offset > 0 && (header.key.is_none() || offset > header.size) {
            let _ = stream.reset(CODE_DECLINED.into());
            bail!("el otro equipo pidió seguir desde un punto que no existe");
        }
    }
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).await?;
        progress(offset, header.size);
    }
    let mut buf = vec![0u8; CHUNK];
    let mut sent = offset;
    let mut reported = offset;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        // Antes de entregar el final: con él, quien recibe da el archivo por bueno.
        if let Some(stamp) = stamp.filter(|_| sent + n as u64 >= header.size) {
            let now = file.metadata().await?;
            if now.len() != header.size || now.modified().ok() != Some(stamp) {
                let _ = stream.reset(CODE_DECLINED.into());
                bail!("el archivo cambió mientras se mandaba");
            }
        }
        let written = tokio::select! {
            written = stream.write_all(&buf[..n]) => written,
            _ = cancel.canceled() => return Err(abort(&mut stream)),
        };
        match written {
            Ok(()) => {}
            Err(WriteError::Stopped(code)) if code == CODE_CANCELED.into() => bail!("el otro equipo canceló el archivo"),
            Err(e) => return Err(e.into()),
        }
        sent += n as u64;
        if sent - reported >= PROGRESS_EVERY {
            reported = sent;
            progress(sent, header.size);
        }
    }
    if sent != header.size {
        bail!("el archivo cambió mientras se mandaba");
    }
    stream.finish()?;
    // Esperar a que el otro lado lo tenga todo: si no, cerrar la conexión ya lo cortaría.
    let stopped = tokio::select! {
        stopped = stream.stopped() => stopped,
        _ = cancel.canceled() => return Err(abort(&mut stream)),
    };
    if matches!(stopped, Ok(Some(code)) if code == CODE_CANCELED.into()) {
        bail!("el otro equipo canceló el archivo");
    }
    progress(sent, header.size);
    Ok(())
}

/// Corta un envío cancelado de este lado.
fn abort(stream: &mut SendStream) -> anyhow::Error {
    let _ = stream.reset(CODE_CANCELED.into());
    Canceled.into()
}

/// Recibe un archivo de `stream` en `dir`. Si ya hay uno con ese nombre, se
/// agrega un número. Devuelve el encabezado y dónde quedó.
pub async fn receive(stream: RecvStream, dir: &Path) -> Result<(FileHeader, PathBuf)> {
    receive_with(stream, dir, |_, _| {}).await
}

/// Como [`receive`], avisando el avance: `progress` recibe el encabezado, los
/// bytes que llegaron y el total (al empezar con 0 y cada [`PROGRESS_EVERY`]).
pub async fn receive_with(mut stream: RecvStream, dir: &Path, progress: impl FnMut(&FileHeader, u64)) -> Result<(FileHeader, PathBuf)> {
    let header = read_header(&mut stream).await?;
    if header.size > MAX_FILE_BYTES {
        bail!("el archivo pasa el tope");
    }
    tokio::fs::create_dir_all(dir).await?;
    let partial = Partial::new(dir);
    let path = receive_body(stream, &header, dir, partial, Cancel::never(), progress).await.map_err(|e| e.error)?;
    Ok((header, path))
}

/// Lo primero de la corriente de un archivo: con esto se decide si se recibe.
pub(crate) async fn read_header(stream: &mut RecvStream) -> Result<FileHeader> {
    read_frame(stream).await?.context("la corriente llegó vacía")
}

/// Corta la corriente de un archivo ofrecido que no se va a recibir.
pub(crate) fn refuse(stream: &mut RecvStream, too_large: bool) {
    let _ = stream.stop(if too_large { CODE_TOO_LARGE } else { CODE_DECLINED }.into());
}

/// Corta la corriente de un archivo que se canceló de este lado.
pub(crate) fn refuse_canceled(stream: &mut RecvStream) {
    let _ = stream.stop(CODE_CANCELED.into());
}

/// Los parciales que alguien está escribiendo ahora, con la forma de saber si esa
/// conexión ya se cortó. Es de todo el proceso porque el disco lo es.
type Claims = Mutex<HashMap<PathBuf, Box<dyn Fn() -> bool + Send>>>;
static CLAIMS: LazyLock<Claims> = LazyLock::new(Default::default);

/// Mientras viva, nadie más escribe ese parcial.
struct Claim(PathBuf);

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMS.lock_or_recover().remove(&self.0);
    }
}

/// Toma `path` para escribirlo. Si lo tiene una conexión que ya se cortó, espera a
/// que lo suelte; si lo tiene una viva (se pidió dos veces a la vez), `None`.
async fn claim(path: &Path, gone: impl Fn() -> bool + Send + 'static) -> Option<Claim> {
    let deadline = tokio::time::Instant::now() + CLAIM_WAIT;
    loop {
        {
            let mut claims = CLAIMS.lock_or_recover();
            match claims.get(path) {
                None => {
                    claims.insert(path.to_path_buf(), Box::new(gone));
                    return Some(Claim(path.to_path_buf()));
                }
                Some(other) if !other() => return None,
                Some(_) => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Dónde se van escribiendo los bytes de un archivo que llega.
pub(crate) struct Partial {
    path: PathBuf,
    /// Lo que ya tiene: desde ahí hay que pedir.
    pub(crate) offset: u64,
    /// Si se corta, queda para seguirlo.
    resumable: bool,
    _claim: Option<Claim>,
}

impl Partial {
    /// Uno nuevo, que no se puede seguir.
    fn new(dir: &Path) -> Self {
        let path = dir.join(format!(".{}.part", crate::ticket::new_token()));
        Partial { path, offset: 0, resumable: false, _claim: None }
    }

    /// El de `header`: con `resume` y una clave que sirve, lo que quedó de la vez
    /// anterior. `gone` dice si la conexión que lo va a escribir se cortó.
    pub(crate) async fn open(dir: &Path, header: &FileHeader, resume: bool, gone: impl Fn() -> bool + Send + 'static) -> Self {
        let Some(path) = keyed_partial(dir, header).filter(|_| resume) else {
            return Partial::new(dir);
        };
        let Some(claim) = claim(&path, gone).await else {
            return Partial::new(dir);
        };
        let offset = kept(&path, header.size);
        Partial { path, offset, resumable: true, _claim: Some(claim) }
    }
}

fn keyed_partial(dir: &Path, header: &FileHeader) -> Option<PathBuf> {
    let key = header.key.as_deref().filter(|key| file_key_ok(key))?;
    Some(dir.join(format!(".{key}.part")))
}

/// Lo que sirve de un parcial de un archivo de `size` bytes: uno más grande no es
/// de este archivo y se parte de cero.
fn kept(path: &Path, size: u64) -> u64 {
    std::fs::symlink_metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len()).filter(|len| *len <= size).unwrap_or(0)
}

/// Si el archivo de `header` cabe en el disco de `dir`, contando lo que ya se
/// tiene de él. Sin poder saber cuánto queda, se intenta.
pub(crate) fn fits(dir: &Path, header: &FileHeader, resume: bool) -> bool {
    let have = keyed_partial(dir, header).filter(|_| resume).map_or(0, |path| kept(&path, header.size));
    free_space(dir).is_none_or(|free| (header.size - have).saturating_add(FREE_MARGIN) <= free)
}

/// Bytes que este usuario puede escribir en el disco de `dir`.
#[cfg(unix)]
fn free_space(dir: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `path` termina en nulo y `stat` es del tamaño que `statvfs` llena.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    // Los tipos cambian según el sistema (32 o 64 bits).
    #[allow(clippy::unnecessary_cast)]
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(windows)]
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` termina en nulo y los punteros que no interesan pueden ser nulos.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(any(unix, windows)))]
fn free_space(_dir: &Path) -> Option<u64> {
    None
}

/// Bota los archivos a medias de más de [`PARTIAL_TTL`] que haya en `dir`.
pub(crate) fn clean_partials(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with('.') && name.ends_with(".part")) {
            continue;
        }
        let old = entry.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
        if old.is_some_and(|age| age > PARTIAL_TTL) && !CLAIMS.lock_or_recover().contains_key(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Un archivo que no terminó de llegar.
pub(crate) struct Interrupted {
    pub(crate) received: u64,
    pub(crate) canceled: bool,
    /// Lo recibido quedó guardado y se puede seguir desde ahí.
    pub(crate) resumable: bool,
    pub(crate) error: anyhow::Error,
}

/// El contenido de un archivo cuyo encabezado ya se leyó (y se aceptó), a `dir`,
/// desde donde diga `partial`.
pub(crate) async fn receive_body(
    mut stream: RecvStream,
    header: &FileHeader,
    dir: &Path,
    partial: Partial,
    mut cancel: Cancel,
    mut progress: impl FnMut(&FileHeader, u64),
) -> std::result::Result<PathBuf, Interrupted> {
    let mut got = partial.offset;
    let mut canceled = false;
    let result = async {
        let mut file = tokio::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&partial.path).await?;
        file.set_len(partial.offset).await?;
        file.seek(SeekFrom::Start(partial.offset)).await?;
        let written = async {
            let mut buf = vec![0u8; CHUNK];
            let mut reported = got;
            progress(header, got);
            while got < header.size {
                let want = buf.len().min(usize::try_from(header.size - got).unwrap_or(usize::MAX));
                let n = tokio::select! {
                    n = stream.read(&mut buf[..want]) => n?.context("se cortó a medias")?,
                    _ = cancel.canceled() => {
                        canceled = true;
                        refuse_canceled(&mut stream);
                        return Err(Canceled.into());
                    }
                };
                file.write_all(&buf[..n]).await?;
                got += n as u64;
                if got - reported >= PROGRESS_EVERY {
                    reported = got;
                    progress(header, got);
                }
            }
            anyhow::Ok(())
        }
        .await;
        // También si se cortó: `tokio::fs` escribe aparte, y lo que no alcance a
        // bajar al disco no se podría seguir.
        let flushed = file.flush().await;
        written?;
        flushed?;
        drop(file);
        // El nombre se reserva creándolo vacío: dos archivos con el mismo nombre
        // que terminan a la vez no se pisan.
        let path = reserve_path(dir, &safe_file_name(&header.name))?;
        if let Err(e) = tokio::fs::rename(&partial.path, &path).await {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(e.into());
        }
        anyhow::Ok(path)
    }
    .await;
    match result {
        Ok(path) => Ok(path),
        Err(error) => {
            if !partial.resumable {
                let _ = tokio::fs::remove_file(&partial.path).await;
            }
            Err(Interrupted { received: got, canceled, resumable: partial.resumable && got > 0, error })
        }
    }
}

/// `nombre.ext`, o `nombre (2).ext` si ya existe, creado vacío para que nadie
/// más lo tome.
fn reserve_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    let candidates = std::iter::once(dir.join(name)).chain((2..10_000).map(|n| dir.join(format!("{stem} ({n}){ext}"))));
    for path in candidates {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("no se pudo crear el archivo"),
        }
    }
    bail!("no queda un nombre libre para {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_nombre_repetido_lleva_numero() {
        let dir = std::env::temp_dir().join(format!("atic-files-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(&dir).unwrap();
        // Cada reserva deja el archivo creado: la siguiente ya no lo toma.
        assert_eq!(reserve_path(&dir, "a.txt").unwrap(), dir.join("a.txt"));
        assert_eq!(reserve_path(&dir, "a.txt").unwrap(), dir.join("a (2).txt"));
        assert_eq!(reserve_path(&dir, "a.txt").unwrap(), dir.join("a (3).txt"));
        assert_eq!(reserve_path(&dir, "sin-ext").unwrap(), dir.join("sin-ext"));
        assert_eq!(reserve_path(&dir, "sin-ext").unwrap(), dir.join("sin-ext (2)"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-files-{}", crate::ticket::new_token()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn header(size: u64, key: Option<&str>) -> FileHeader {
        let key = key.map(str::to_string);
        FileHeader { id: "a".into(), name: "a.bin".into(), mime: String::new(), size, kind: Default::default(), meta: None, offer: true, key }
    }

    #[test]
    fn la_clave_cambia_con_la_ruta_el_tamano_y_la_fecha() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let base = file_key(Path::new("/no/existe/a"), 10, at);
        assert!(file_key_ok(&base), "{base}");
        assert_eq!(base, file_key(Path::new("/no/existe/a"), 10, at));
        assert_ne!(base, file_key(Path::new("/no/existe/b"), 10, at));
        assert_ne!(base, file_key(Path::new("/no/existe/a"), 11, at));
        assert_ne!(base, file_key(Path::new("/no/existe/a"), 10, at + Duration::from_nanos(1_000)));
    }

    #[tokio::test]
    async fn dos_bajadas_a_la_vez_no_escriben_el_mismo_parcial() {
        let dir = scratch();
        let header = header(10, Some("0a1b"));
        let first = Partial::open(&dir, &header, true, || false).await;
        assert_eq!((first.path.file_name().unwrap().to_str().unwrap(), first.resumable), (".0a1b.part", true));
        // La otra, con la primera viva, va en un parcial propio que no se sigue.
        let second = Partial::open(&dir, &header, true, || false).await;
        assert!(second.path != first.path && !second.resumable && second.offset == 0);
        drop(first);
        std::fs::write(dir.join(".0a1b.part"), b"1234").unwrap();
        // Soltado, se retoma desde lo que quedó.
        assert_eq!(Partial::open(&dir, &header, true, || false).await.offset, 4);
        // Uno más grande que el archivo no es de él.
        std::fs::write(dir.join(".0a1b.part"), [0u8; 11]).unwrap();
        assert_eq!(Partial::open(&dir, &header, true, || false).await.offset, 0);
        // Sin reanudar (o con una clave que no sirve) no se toca ese parcial.
        for (header, resume) in [(header.clone(), false), (self::header(10, Some("../a")), true), (self::header(10, None), true)] {
            let partial = Partial::open(&dir, &header, resume, || false).await;
            assert!(!partial.resumable && partial.path.parent() == Some(dir.as_path()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn se_espera_el_parcial_de_una_conexion_cortada() {
        let dir = scratch();
        let header = header(10, Some("ff"));
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = gone.clone();
        let old = Partial::open(&dir, &header, true, move || flag.load(Ordering::SeqCst)).await;
        gone.store(true, Ordering::SeqCst);
        let (partial, ()) = tokio::join!(Partial::open(&dir, &header, true, || false), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(old);
        });
        assert!(partial.resumable);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn los_parciales_viejos_se_botan() {
        let dir = scratch();
        let old = SystemTime::now() - PARTIAL_TTL - Duration::from_secs(60);
        for name in [".viejo.part", ".nuevo.part", "viejo.part", "nota.txt"] {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            if name != ".nuevo.part" {
                file.set_modified(old).unwrap();
            }
        }
        clean_partials(&dir);
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        // Solo lo que es un parcial nuestro y pasó el plazo.
        assert_eq!(left, [".nuevo.part", "nota.txt", "viejo.part"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn se_sabe_cuanto_espacio_queda() {
        let dir = scratch();
        let free = free_space(&dir).unwrap();
        assert!(fits(&dir, &header(1, None), false));
        assert!(!fits(&dir, &header(free.saturating_add(1), None), false));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
