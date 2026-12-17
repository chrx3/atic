//! La conexión entre los dos computadores, sobre iroh: QUIC cifrado de punta
//! a punta, directo en la red local (o por relay si no hay camino directo).
//!
//! - Cada equipo tiene su clave: su identidad. En la app vive en el llavero
//!   del sistema ([`Node::start_in_keychain`]); en las pruebas, en
//!   `secret.key` de su carpeta de datos. Los vinculados se guardan en
//!   `peers.json`.
//! - Se anuncian en la red local por mDNS (servicio `atic-kvm`) con su nombre,
//!   así que para vincularse basta elegir el otro de una lista.
//! - Vincular ([`PAIR_ALPN`]): quien pide se presenta, el otro muestra un
//!   código de 6 dígitos y quien pide lo escribe. Un intento por conexión, y
//!   solo se atiende mientras el usuario abrió el vínculo en este equipo
//!   ([`Node::open_pairing`]), de a un pedido y con un tope de intentos fallidos.
//! - En redes distintas, el vínculo se abre con un código corto de invitación
//!   ([`crate::invite`]): quien espera lo muestra y lo publica en el directorio
//!   pkarr de n0; quien pide lo escribe y resuelve ([`Node::resolve_invite`])
//!   para saber el id real, y de ahí sigue el mismo vínculo de 6 dígitos.
//! - La sesión ([`ALPN`]) solo se acepta entre equipos vinculados.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{presets, Connection, ConnectionError, RecvStream, SendStream};
use iroh::endpoint_info::UserData;
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};

pub use crate::proto::{ALPN, PAIR_ALPN};
use crate::invite::{self, InviteCode};
use crate::proto::{clean_name, clean_text, read_frame_max, write_frame, Msg, Os, PairMsg, MAX_GREETING, PAIR_BUSY, PAIR_CLOSED, PAIR_LOCKED};

const MDNS_SERVICE: &str = "atic-kvm";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Lo que tiene el usuario para escribir el código. Mientras tanto nadie más
/// puede pedir el vínculo, así que es lo justo para leer y teclear 6 dígitos.
pub const CODE_TIMEOUT: Duration = Duration::from_secs(60);
/// Después de tantos códigos mostrados que no terminaron en vínculo, no se
/// atiende ninguno más por [`PAIR_LOCKOUT`].
const MAX_PAIR_FAILS: u32 = 5;
const PAIR_LOCKOUT: Duration = Duration::from_secs(10 * 60);
/// Lo más largo del motivo con que el otro rechaza (se le muestra al usuario).
const MAX_REASON: usize = 200;

/// Cuándo se atiende un pedido de vínculo: solo mientras el usuario lo abrió
/// en este equipo, de a uno, y no después de varios intentos fallidos. Sin
/// esto, cualquiera en la red podría probar códigos en paralelo sin parar.
#[derive(Default)]
struct PairGate {
    open_until: Option<Instant>,
    busy: bool,
    failures: u32,
    locked_until: Option<Instant>,
}

impl PairGate {
    /// Toma el turno, o dice con qué código se rechaza el pedido.
    fn enter(&mut self, now: Instant) -> Result<(), u32> {
        if self.locked_until.is_some_and(|until| now < until) {
            return Err(PAIR_LOCKED);
        }
        if !self.open_until.is_some_and(|until| now < until) {
            return Err(PAIR_CLOSED);
        }
        if self.busy {
            return Err(PAIR_BUSY);
        }
        self.busy = true;
        Ok(())
    }

    /// Se mostró un código y no hubo vínculo (equivocado, sin respuesta o cortado).
    fn failed(&mut self, now: Instant) {
        self.failures += 1;
        if self.failures >= MAX_PAIR_FAILS {
            self.failures = 0;
            self.locked_until = Some(now + PAIR_LOCKOUT);
            self.open_until = None;
        }
    }

    /// Vinculado: para otro equipo hay que abrirlo de nuevo.
    fn paired(&mut self) {
        self.failures = 0;
        self.open_until = None;
    }
}

impl PairGate {
    fn state(&self, now: Instant) -> PairingState {
        let left = |until: Option<Instant>| until.and_then(|until| until.checked_duration_since(now)).filter(|left| !left.is_zero());
        match (left(self.locked_until), left(self.open_until)) {
            (Some(left), _) => PairingState::Locked(left),
            (None, Some(left)) => PairingState::Open(left),
            (None, None) => PairingState::Closed,
        }
    }
}

/// Cómo está el vínculo en este equipo y cuánto le queda, para mostrarlo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingState {
    Closed,
    /// Se atiende a un equipo que pida vincularse.
    Open(Duration),
    /// Hubo demasiados intentos fallidos: no se atiende a nadie, aunque se abra.
    Locked(Duration),
}

/// Dónde se guarda la clave de este equipo, en hex: el llavero del sistema
/// (o uno de mentira en las pruebas).
trait KeyStore {
    fn get(&self) -> Result<Option<String>>;
    fn set(&self, hex: &str) -> Result<()>;
}

struct Keychain;

impl KeyStore for Keychain {
    fn get(&self) -> Result<Option<String>> {
        atic_core::secrets::get_kvm_key().map_err(|e| anyhow!("{e}"))
    }

    fn set(&self, hex: &str) -> Result<()> {
        atic_core::secrets::set_kvm_key(hex).map_err(|e| anyhow!("{e}"))
    }
}

/// El turno de un pedido de vínculo: al soltarlo queda libre para el siguiente.
struct PairTurn<'a>(&'a Mutex<PairGate>);

impl Drop for PairTurn<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).busy = false;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub os: Os,
}

#[derive(Default, Serialize, Deserialize)]
struct PeerFile {
    peers: BTreeMap<String, Peer>,
}

pub struct Node {
    pub endpoint: Endpoint,
    /// Los equipos con esto abierto en la red local y su nombre, al día: el
    /// mDNS solo avisa a quien está suscrito cuando aparece uno nuevo (no le
    /// repite los que ya conocía), así que se escucha desde que se abre.
    found: Arc<Mutex<BTreeMap<EndpointId, String>>>,
    _mdns: MdnsAddressLookup,
    dir: PathBuf,
    pub name: String,
    peers: Mutex<BTreeMap<String, Peer>>,
    pairing: Mutex<PairGate>,
    /// El código corto vigente para vincular desde otra red, si se abrió el
    /// vínculo ([`Node::open_pairing`]): se olvida al cerrarse, vencerse o
    /// vincularse. `key` llega cuando termina la derivación lenta y
    /// `published` con la primera publicación en el directorio: el código no
    /// se muestra antes (nadie lo resolvería todavía).
    invite: Mutex<Option<InviteState>>,
    /// La generación del código vigente: cada `open_pairing` trae una nueva.
    /// Todo lo que publica, olvida o resuelve lleva la suya, así un cierre y
    /// una apertura desde hilos distintos no se pisan.
    igen: AtomicU64,
    /// Para publicar y borrar la invitación en el directorio sin pedirle el
    /// runtime a quien llama.
    rt: tokio::runtime::Handle,
}

/// El código corto que muestra quien espera el vínculo y su casillero.
struct InviteState {
    /// Para mostrarlo y dictarlo (`K7Q-4MX-9TP`).
    code: String,
    /// La llave derivada del código, lista para publicar.
    key: Option<SecretKey>,
    /// La generación de `igen` con que se abrió.
    gen: u64,
    /// Ya salió publicado al menos una vez: recién ahí se muestra.
    published: bool,
}

impl Node {
    /// Abre el endpoint con la identidad guardada en `dir` (o una nueva).
    pub async fn start(dir: &Path, name: String) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
        let key = load_or_create_key(&dir.join("secret.key"))?;
        Self::open_endpoint(dir, name, key).await
    }

    /// Como [`Node::start`], con la identidad en el llavero del sistema: una
    /// `secret.key` que haya en `dir` se pasa al llavero y se borra. Puede
    /// esperar al llavero (en macOS, un aviso de permiso).
    pub async fn start_in_keychain(dir: &Path, name: String) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
        let key = load_identity(dir, &Keychain, cfg!(debug_assertions))?;
        Self::open_endpoint(dir, name, key).await
    }

    async fn open_endpoint(dir: &Path, name: String, key: SecretKey) -> Result<Arc<Self>> {
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(key)
            .alpns(vec![ALPN.to_vec(), PAIR_ALPN.to_vec(), atic_sync::video::VIDEO_ALPN_2.to_vec()])
            // BBR para el video: el ALPN no se sabe antes de aceptar, así que va
            // en todo el endpoint (como en `crates/sync/src/desktop.rs`); las
            // sesiones de mouse y teclado no pierden nada con esto.
            .transport_config(atic_sync::video::video_transport())
            .bind()
            .await
            .map_err(|e| anyhow!("no se pudo abrir la conexión: {e:#}"))?;
        let mdns = MdnsAddressLookup::builder().service_name(MDNS_SERVICE).build(endpoint.id()).map_err(|e| anyhow!("sin mDNS: {e:#}"))?;
        endpoint.address_lookup().map_err(|e| anyhow!("{e:#}"))?.add(mdns.clone());
        let found = Arc::new(Mutex::new(BTreeMap::new()));
        {
            let mut events = mdns.subscribe().await;
            let found = Arc::downgrade(&found);
            let own = endpoint.id();
            tokio::spawn(async move {
                while let Some(event) = events.next().await {
                    // El nodo se cerró: deja de escuchar.
                    let Some(found) = found.upgrade() else { break };
                    let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
                    match event {
                        DiscoveryEvent::Discovered { endpoint_info, .. } if endpoint_info.endpoint_id != own => {
                            let name = clean_name(&endpoint_info.data.user_data().map(|d| d.to_string()).unwrap_or_default());
                            found.insert(endpoint_info.endpoint_id, name);
                        }
                        DiscoveryEvent::Expired { endpoint_id } => {
                            found.remove(&endpoint_id);
                        }
                        _ => {}
                    }
                }
            });
        }
        let shown: String = name.chars().take(60).collect();
        if let Ok(data) = UserData::try_from(shown) {
            endpoint.set_user_data_for_address_lookup(Some(data));
        }
        let peers = std::fs::read(dir.join("peers.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<PeerFile>(&b).ok())
            .map(|f| f.peers)
            .unwrap_or_default();
        Ok(Arc::new(Self { endpoint, found, _mdns: mdns, dir: dir.to_path_buf(), name, peers: Mutex::new(peers), pairing: Mutex::default(), invite: Mutex::new(None), igen: AtomicU64::new(0), rt: tokio::runtime::Handle::current() }))
    }

    fn gate(&self) -> std::sync::MutexGuard<'_, PairGate> {
        self.pairing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// La puerta y la invitación se tocan juntas y siempre en este orden
    /// (primero la puerta): `open_pairing` corre en el hilo de la ventana o
    /// en el de búsqueda y `close_pairing` en el de la ventana; si se cruzaran
    /// a medias, un cierre podría llevarse el código que se acaba de abrir.
    /// En el resto del archivo nunca se anidan al revés.
    fn gate_and_invite(&self) -> (MutexGuard<'_, PairGate>, MutexGuard<'_, Option<InviteState>>) {
        (self.pairing.lock().unwrap_or_else(|e| e.into_inner()), self.invite.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Abre el vínculo por `window`: mientras tanto se atiende a un equipo que
    /// pida vincularse. Lo llama la app cuando el usuario está vinculando.
    /// Además genera un código corto nuevo para vincular desde otra red
    /// ([`Node::invite_code`]) y lo publica en el directorio; reemplaza al
    /// anterior (que se despublica al tiro) y al cerrarse, vencerse o
    /// vincularse, el código se olvida.
    pub fn open_pairing(self: &Arc<Self>, window: Duration) {
        let shown = match InviteCode::generate() {
            Ok(code) => code.display(),
            Err(e) => {
                tracing::warn!("no se pudo generar el código de invitación: {e:#}");
                self.gate().open_until = Some(Instant::now() + window);
                return;
            }
        };
        let old = {
            let (mut gate, mut invite) = self.gate_and_invite();
            gate.open_until = Some(Instant::now() + window);
            let gen = self.igen.fetch_add(1, Ordering::Relaxed) + 1;
            invite.replace(InviteState { code: shown.clone(), key: None, gen, published: false })
        };
        // El anterior deja de valer de inmediato, sin esperar a que su bucle
        // lo note (como muy tarde, en el próximo turno).
        self.unpublish_taken(old);
        let this = self.clone();
        self.rt.spawn(async move {
            this.publish_invite_loop(shown).await;
        });
    }

    /// Mientras siga vigente este código, publica la invitación en el
    /// directorio: el primer intento va en cuanto termina la derivación y, si
    /// falla, se reintenta con espera corta creciente (no con el turno de un
    /// minuto). Al salir, que deje de valer también ahí (y aquí se olvida).
    /// La puerta no se reabre para el mismo código (abrir genera otro), así
    /// que con la puerta cerrada no hay nada que esperar: se sale y se limpia.
    async fn publish_invite_loop(self: Arc<Self>, code: String) {
        let Some(invite) = InviteCode::parse(&code) else { return };
        // La derivación es lenta: fuera del hilo de red.
        let key = match tokio::task::spawn_blocking(move || invite.mailbox_key()).await {
            Ok(key) => key,
            Err(_) => {
                // Sin llave no hay nada que publicar: se olvida si sigue vigente.
                let mut current = self.invite.lock().unwrap_or_else(|e| e.into_inner());
                if current.as_ref().is_some_and(|i| i.code == code) {
                    *current = None;
                }
                return;
            }
        };
        // Guarda la llave solo si nadie cerró, reemplazó ni vinculó entremedio.
        let gen = {
            let mut invite = self.invite.lock().unwrap_or_else(|e| e.into_inner());
            match invite.as_mut().filter(|i| i.code == code) {
                Some(state) => {
                    state.key = Some(key.clone());
                    state.gen
                }
                None => return,
            }
        };
        let client = invite::relay_client(&self.endpoint);
        let (id, name) = (self.id(), self.name.clone());
        let mut published = false;
        let mut failures = 0u32;
        while self.invite_current(&code, gen) {
            // Sin puerta abierta no se publica ni se espera: abrir genera otro código.
            if !self.pairing_open() {
                break;
            }
            // En las pruebas no se toca la red real (hay una que sí, ignorada).
            #[cfg(test)]
            let ok = {
                let _ = (&client, &key, &id, &name);
                true
            };
            #[cfg(not(test))]
            let ok = match tokio::time::timeout(invite::PUBLISH_TIMEOUT, invite::publish(&client, &key, &id, &name)).await {
                Ok(Ok(())) => true,
                Ok(Err(e)) => {
                    tracing::debug!("no se publicó la invitación en el directorio: {e:#}");
                    false
                }
                Err(_) => {
                    tracing::debug!("publicar la invitación tardó demasiado");
                    false
                }
            };
            if ok {
                published = true;
                failures = 0;
                self.mark_published(&code, gen);
                tokio::time::sleep(invite::REPUBLISH_EVERY).await;
            } else {
                let wait = invite::PUBLISH_BACKOFF[failures.min(invite::PUBLISH_BACKOFF.len() as u32 - 1) as usize];
                failures += 1;
                tokio::time::sleep(wait).await;
            }
        }
        if published {
            let _ = tokio::time::timeout(invite::PUBLISH_TIMEOUT, invite::unpublish(&client, &key)).await;
        }
        self.forget_if_current(&code, gen);
    }

    /// Sigue vigente este código de esta generación: no se cerró, reemplazó ni
    /// vinculó entremedio.
    fn invite_current(&self, code: &str, gen: u64) -> bool {
        self.invite.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|i| i.code == code && i.gen == gen)
    }

    /// Marca la primera publicación: recién ahí el código se muestra.
    fn mark_published(&self, code: &str, gen: u64) {
        if let Some(state) = self.invite.lock().unwrap_or_else(|e| e.into_inner()).as_mut().filter(|i| i.code == code && i.gen == gen) {
            state.published = true;
        }
    }

    /// Olvida el código, pero solo si sigue siendo este (un cierre y una
    /// apertura cruzados no se pisan).
    fn forget_if_current(&self, code: &str, gen: u64) {
        let mut invite = self.invite.lock().unwrap_or_else(|e| e.into_inner());
        if invite.as_ref().is_some_and(|i| i.code == code && i.gen == gen) {
            *invite = None;
        }
    }

    /// Olvida el código que se saca y, si alcanzó a publicarse, lo borra del
    /// directorio (lo mejor que se pueda, sin bloquear).
    fn unpublish_taken(&self, taken: Option<InviteState>) {
        // En las pruebas no se toca la red real.
        #[cfg(not(test))]
        if let Some(key) = taken.and_then(|i| i.key) {
            let client = invite::relay_client(&self.endpoint);
            self.rt.spawn(async move {
                let _ = tokio::time::timeout(invite::PUBLISH_TIMEOUT, invite::unpublish(&client, &key)).await;
            });
        }
        #[cfg(test)]
        let _ = taken;
    }

    /// Cierra la puerta y olvida el código que haya, si sigue siendo el
    /// vigente (ver [`Node::gate_and_invite`]).
    pub fn close_pairing(&self) {
        let taken = {
            let (mut gate, mut invite) = self.gate_and_invite();
            gate.open_until = None;
            invite.take()
        };
        self.unpublish_taken(taken);
    }

    /// El código corto vigente para vincular desde otra red: solo cuando ya
    /// salió publicado al menos una vez (con su llave derivada). Antes, quien
    /// vincula muestra «preparando»; si falla, quien resuelve reintenta.
    pub fn invite_code(&self) -> Option<String> {
        if !self.pairing_open() {
            return None;
        }
        self.invite
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|i| i.published && i.key.is_some())
            .map(|i| i.code.clone())
    }

    /// Resuelve un código corto: deriva su casillero, lee el directorio y
    /// verifica la firma, y devuelve el id real y el nombre de quien espera.
    /// De ahí se sigue con [`Node::pair`]. Lento (la derivación + la red):
    /// llamarlo en tokio, fuera del hilo de UI. Reintenta unas veces con
    /// espera corta: el otro puede estar publicando todavía.
    pub async fn resolve_invite(&self, input: &str) -> Result<(EndpointId, String)> {
        let code = InviteCode::parse(input).context("ese código no tiene la forma de un código de invitación")?;
        let key = tokio::task::spawn_blocking(move || code.mailbox_key()).await.context("no se pudo derivar el código")?;
        let client = invite::relay_client(&self.endpoint);
        let mut last = anyhow!("el directorio no contestó a tiempo");
        for _ in 0..invite::RESOLVE_ATTEMPTS {
            match tokio::time::timeout(invite::RESOLVE_TIMEOUT, client.resolve(key.public())).await {
                Err(_) => last = anyhow!("el directorio no contestó a tiempo"),
                Ok(Err(e)) => {
                    tracing::debug!("no se resolvió la invitación todavía: {e:#}");
                    last = anyhow!("{e:#}");
                }
                Ok(Ok(packet)) => return invite::unpack(&packet, &key.public()),
            }
            tokio::time::sleep(invite::RESOLVE_RETRY_WAIT).await;
        }
        Err(last)
    }

    pub fn pairing_open(&self) -> bool {
        matches!(self.pairing_state(), PairingState::Open(_))
    }

    pub fn pairing_state(&self) -> PairingState {
        self.gate().state(Instant::now())
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// La carpeta de datos (identidad, vinculados y lo que llega para pegar).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn peers(&self) -> Vec<(EndpointId, Peer)> {
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        peers.iter().filter_map(|(id, p)| Some((id.parse().ok()?, p.clone()))).collect()
    }

    pub fn peer(&self, id: &EndpointId) -> Option<Peer> {
        self.peers.lock().unwrap_or_else(|e| e.into_inner()).get(&id.to_string()).cloned()
    }

    fn add_peer(&self, id: EndpointId, peer: Peer) -> Result<()> {
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        peers.insert(id.to_string(), peer);
        let file = PeerFile { peers: peers.clone() };
        write_private(&self.dir.join("peers.json"), &serde_json::to_vec_pretty(&file)?)
    }

    /// Olvida un equipo: no se acepta más hasta que se vuelva a vincular.
    pub fn forget(&self, id: &EndpointId) -> Result<()> {
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        peers.remove(&id.to_string());
        let file = PeerFile { peers: peers.clone() };
        write_private(&self.dir.join("peers.json"), &serde_json::to_vec_pretty(&file)?)
    }

    /// Los equipos con esto abierto en la red local, con su nombre. Si
    /// todavía no se ve ninguno, espera hasta `wait` a que aparezca alguno.
    pub async fn nearby(&self, wait: Duration) -> Vec<(EndpointId, String)> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let found: Vec<(EndpointId, String)> = self.found.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, name)| (*id, name.clone())).collect();
            if !found.is_empty() || tokio::time::Instant::now() >= deadline {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn dial(&self, id: EndpointId, alpn: &[u8]) -> Result<Connection> {
        tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(EndpointAddr::new(id), alpn))
            .await
            .context("el otro equipo no contestó a tiempo")?
            .map_err(|e| anyhow!("no se pudo conectar: {e:#}"))
    }

    async fn open(&self, id: EndpointId, alpn: &[u8]) -> Result<(Connection, SendStream, RecvStream)> {
        let conn = self.dial(id, alpn).await?;
        let (send, recv) = conn.open_bi().await?;
        Ok((conn, send, recv))
    }

    /// Pide vincularse con `id`. `code` es el código que muestra el otro
    /// equipo: se espera recién cuando el otro avisa que ya lo mostró.
    pub async fn pair(&self, id: EndpointId, code: impl std::future::Future<Output = Result<String>>) -> Result<Peer> {
        let conn = self.dial(id, PAIR_ALPN).await?;
        match self.ask_pair(&conn, id, code).await {
            Ok(peer) => Ok(peer),
            // Si el otro cerró sin atender, lo que importa es por qué.
            Err(e) => match pair_refusal(&conn) {
                Some(reason) => bail!("{reason}"),
                None => Err(e),
            },
        }
    }

    async fn ask_pair(&self, conn: &Connection, id: EndpointId, code: impl std::future::Future<Output = Result<String>>) -> Result<Peer> {
        let (mut send, mut recv) = conn.open_bi().await?;
        write_frame(&mut send, &PairMsg::Ask { name: self.name.clone(), os: Os::current() }).await?;
        match tokio::time::timeout(HELLO_TIMEOUT, read_frame_max::<_, PairMsg>(&mut recv, MAX_GREETING)).await.context("el otro equipo no contestó")?? {
            Some(PairMsg::CodeShown) => {}
            Some(PairMsg::Refused { reason }) => bail!("{}", clean_text(&reason, MAX_REASON)),
            other => bail!("respuesta inesperada: {other:?}"),
        }
        let code = tokio::time::timeout(CODE_TIMEOUT, code).await.context("se acabó el tiempo para escribir el código")??;
        write_frame(&mut send, &PairMsg::Code { code: code.trim().to_string() }).await?;
        match read_frame_max::<_, PairMsg>(&mut recv, MAX_GREETING).await? {
            Some(PairMsg::Done { name, os }) => {
                let peer = Peer { name: clean_name(&name), os };
                self.add_peer(id, peer.clone())?;
                Ok(peer)
            }
            Some(PairMsg::Refused { reason }) => bail!("{}", clean_text(&reason, MAX_REASON)),
            other => bail!("respuesta inesperada: {other:?}"),
        }
    }

    /// Atiende un pedido de vínculo: `show_code` muestra el código en esta
    /// pantalla. `None` si no se atendió: el vínculo no está abierto
    /// ([`Node::open_pairing`]), ya se atiende otro pedido o hubo demasiados
    /// intentos fallidos. En ese caso se cierra la conexión sin leer nada.
    pub async fn serve_pair(&self, conn: Connection, show_code: impl Fn(&str, &str)) -> Result<Option<Peer>> {
        let entered = self.gate().enter(Instant::now());
        if let Err(code) = entered {
            conn.close(code.into(), b"");
            return Ok(None);
        }
        let _turn = PairTurn(&self.pairing);
        let id = conn.remote_id();
        let (mut send, mut recv) = tokio::time::timeout(HELLO_TIMEOUT, conn.accept_bi()).await.context("no mandó nada a tiempo")??;
        let Some(PairMsg::Ask { name, os }) = tokio::time::timeout(HELLO_TIMEOUT, read_frame_max(&mut recv, MAX_GREETING)).await.context("no se presentó")?? else {
            bail!("pedido de vínculo inválido");
        };
        let name = clean_name(&name);
        let code = new_code()?;
        show_code(&name, &code);
        let answered = async {
            write_frame(&mut send, &PairMsg::CodeShown).await?;
            let typed = match tokio::time::timeout(CODE_TIMEOUT, read_frame_max::<_, PairMsg>(&mut recv, MAX_GREETING)).await {
                Ok(Ok(Some(PairMsg::Code { code }))) => code,
                _ => bail!("{name} no escribió el código a tiempo"),
            };
            if !same(&typed, &code) {
                // Un intento por conexión, y una pausa antes de contestar.
                tokio::time::sleep(Duration::from_secs(2)).await;
                write_frame(&mut send, &PairMsg::Refused { reason: "El código no coincide.".into() }).await?;
                bail!("{name} escribió un código equivocado");
            }
            let peer = Peer { name: name.clone(), os };
            self.add_peer(id, peer.clone())?;
            Ok(peer)
        }
        .await;
        let peer = match answered {
            Ok(peer) => {
                let taken = {
                    let (mut gate, mut invite) = self.gate_and_invite();
                    gate.paired();
                    invite.take()
                };
                self.unpublish_taken(taken);
                peer
            }
            Err(e) => {
                self.gate().failed(Instant::now());
                return Err(e);
            }
        };
        write_frame(&mut send, &PairMsg::Done { name: self.name.clone(), os: Os::current() }).await?;
        // Que el otro alcance a leer la respuesta antes de cerrar.
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        Ok(Some(peer))
    }

    /// Abre la sesión con un equipo vinculado: se saludan y queda lista.
    pub async fn connect(&self, id: EndpointId, hello: Msg) -> Result<Session> {
        let (conn, mut send, mut recv) = self.open(id, ALPN).await?;
        write_frame(&mut send, &hello).await?;
        let their = tokio::time::timeout(HELLO_TIMEOUT, read_frame_max::<_, Msg>(&mut recv, MAX_GREETING)).await.context("el otro equipo no saludó")??;
        let Some(their @ Msg::Hello { .. }) = their else { bail!("el otro equipo no saludó") };
        Ok(Session { conn, send, recv, hello: their })
    }

    /// Recibe una sesión ya aceptada por el endpoint: solo de equipos vinculados.
    pub async fn accept_session(&self, conn: Connection, hello: Msg) -> Result<Session> {
        if self.peer(&conn.remote_id()).is_none() {
            conn.close(1u32.into(), b"no vinculado");
            bail!("un equipo no vinculado intentó conectarse");
        }
        let (mut send, mut recv) = tokio::time::timeout(HELLO_TIMEOUT, conn.accept_bi()).await.context("no mandó nada a tiempo")??;
        let their = tokio::time::timeout(HELLO_TIMEOUT, read_frame_max::<_, Msg>(&mut recv, MAX_GREETING)).await.context("no saludó")??;
        let Some(their @ Msg::Hello { .. }) = their else { bail!("no saludó") };
        write_frame(&mut send, &hello).await?;
        Ok(Session { conn, send, recv, hello: their })
    }
}

pub struct Session {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    /// El saludo del otro ([`Msg::Hello`]).
    pub hello: Msg,
}

fn read_key(path: &Path) -> Result<Option<SecretKey>> {
    let Ok(bytes) = std::fs::read(path) else { return Ok(None) };
    let bytes: [u8; 32] = bytes.as_slice().try_into().map_err(|_| anyhow!("{} está dañada", path.display()))?;
    Ok(Some(SecretKey::from_bytes(&bytes)))
}

fn load_or_create_key(path: &Path) -> Result<SecretKey> {
    if let Some(key) = read_key(path)? {
        return Ok(key);
    }
    let key = SecretKey::generate();
    write_private(path, &key.to_bytes())?;
    Ok(key)
}

fn key_hex(key: &SecretKey) -> String {
    key.to_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn key_from_hex(hex: &str) -> Option<SecretKey> {
    let hex = hex.trim();
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(SecretKey::from_bytes(&bytes))
}

/// Guarda la clave y la lee de vuelta: el archivo se borra solo si quedó bien.
fn store_key(store: &dyn KeyStore, key: &SecretKey) -> Result<()> {
    let hex = key_hex(key);
    store.set(&hex)?;
    if store.get()?.as_deref() != Some(hex.as_str()) {
        bail!("el llavero no devolvió la clave guardada");
    }
    Ok(())
}

/// La clave de este equipo, del llavero (`store`). Una `secret.key` que haya
/// en `dir` (de antes del llavero, o de cuando no se pudo escribir en él) se
/// pasa al llavero y recién entonces se borra; si el llavero no recibe la
/// clave, se sigue con el archivo. Si el llavero no se puede leer y no hay
/// archivo, falla en vez de crear una clave nueva: con otra identidad, los
/// equipos vinculados dejarían de reconocer a este.
///
/// `dev`: compilaciones de desarrollo. El llavero de macOS trata cada
/// compilación como una app nueva y pediría permiso en cada una, así que usan
/// el archivo sin moverlo y, si la clave ya está en el llavero, dejan una
/// copia en `secret.key.dev` (como `phone-key.dev` de la pill).
fn load_identity(dir: &Path, store: &dyn KeyStore, dev: bool) -> Result<SecretKey> {
    let file = dir.join("secret.key");
    let dev_copy = dir.join("secret.key.dev");
    if dev {
        if let Some(key) = read_key(&dev_copy).ok().flatten() {
            return Ok(key);
        }
        if let Some(key) = read_key(&file)? {
            return Ok(key);
        }
    }
    let on_file = read_key(&file)?;
    let stored = store.get().map(|hex| {
        let key = hex.as_deref().and_then(key_from_hex);
        if hex.is_some() && key.is_none() {
            tracing::warn!("la clave del llavero está dañada: no se usa");
        }
        key
    });
    let key = match (stored, on_file) {
        (Ok(Some(key)), on_file) => {
            match on_file {
                // La copia que no se alcanzó a borrar.
                Some(old) if old.to_bytes() == key.to_bytes() => {
                    let _ = std::fs::remove_file(&file);
                }
                Some(_) => tracing::warn!("{} no es la clave del llavero: se usa la del llavero", file.display()),
                None => {}
            }
            key
        }
        (Ok(None), Some(key)) => {
            match store_key(store, &key) {
                Ok(()) => {
                    if let Err(e) = std::fs::remove_file(&file) {
                        tracing::warn!("no se pudo borrar {}: {e}", file.display());
                    }
                }
                Err(e) => tracing::warn!("la clave no se pudo pasar al llavero, sigue en {}: {e:#}", file.display()),
            }
            key
        }
        (Ok(None), None) => {
            let key = SecretKey::generate();
            if let Err(e) = store_key(store, &key) {
                tracing::warn!("la clave no se pudo guardar en el llavero, queda en {}: {e:#}", file.display());
                write_private(&file, &key.to_bytes())?;
            }
            key
        }
        (Err(e), Some(key)) => {
            tracing::warn!("no se pudo leer el llavero, se usa {}: {e:#}", file.display());
            key
        }
        (Err(e), None) => bail!("no se pudo leer la identidad de este equipo del llavero: {e:#}"),
    };
    if dev && !file.exists() {
        let _ = write_private(&dev_copy, &key.to_bytes());
    }
    Ok(key)
}

/// Escribe un archivo que solo lee este usuario (en Windows ya lo es la carpeta de datos).
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    // Uno que haya quedado de antes conservaría sus permisos.
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Privado desde que se crea: la clave no pasa ni un momento legible por otros.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&tmp)?.write_all(bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Por qué el otro cerró el pedido de vínculo sin atenderlo, si fue eso.
fn pair_refusal(conn: &Connection) -> Option<&'static str> {
    let Some(ConnectionError::ApplicationClosed(close)) = conn.close_reason() else { return None };
    let reasons = [
        (PAIR_CLOSED, "El otro computador no está esperando un vínculo. Toca «Permitir vincular» en él y vuelve a intentar."),
        (PAIR_BUSY, "El otro computador está atendiendo otro pedido de vínculo. Intenta de nuevo en un momento."),
        (PAIR_LOCKED, "El otro computador dejó de aceptar vínculos por varios intentos fallidos. Intenta de nuevo en unos minutos."),
    ];
    reasons.into_iter().find(|(code, _)| close.error_code == (*code).into()).map(|(_, reason)| reason)
}

fn new_code() -> Result<String> {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).map_err(|e| anyhow!("{e}"))?;
    Ok(format!("{:06}", u32::from_le_bytes(b) % 1_000_000))
}

/// Compara sin cortar en la primera diferencia.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::read_frame;

    #[test]
    fn el_codigo_tiene_seis_digitos() {
        for _ in 0..100 {
            let c = new_code().unwrap();
            assert_eq!(c.len(), 6);
            assert!(c.bytes().all(|b| b.is_ascii_digit()));
        }
        assert!(same("012345", "012345"));
        assert!(!same("012345", "012346"));
        assert!(!same("01234", "012345"));
    }

    /// Dos equipos en el mismo proceso: se vinculan con el código y abren una sesión.
    #[tokio::test]
    async fn se_vinculan_y_abren_la_sesion() {
        let base = std::env::temp_dir().join(format!("atic-kvm-test-{}", std::process::id()));
        let a = Node::start(&base.join("a"), "PC".into()).await.unwrap();
        let b = Node::start(&base.join("b"), "Mac".into()).await.unwrap();
        // El endpoint de `b` en el de `a`, sin depender del mDNS de la red.
        let b_addr = b.endpoint.addr();
        a.endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([b_addr]));
        b.open_pairing(Duration::from_secs(60));

        let (code_tx, code_rx) = std::sync::mpsc::channel::<String>();
        let server = {
            let b = b.clone();
            tokio::spawn(async move {
                let conn = b.endpoint.accept().await.unwrap().accept().unwrap().await.unwrap();
                assert_eq!(conn.alpn(), PAIR_ALPN);
                assert!(b.serve_pair(conn, move |_, code| code_tx.send(code.to_string()).unwrap()).await.unwrap().is_some());
                // Vinculado: para otro equipo hay que abrirlo de nuevo.
                assert!(!b.pairing_open());
                let conn = b.endpoint.accept().await.unwrap().accept().unwrap().await.unwrap();
                let hello = Msg::Hello { name: "Mac".into(), os: Os::Macos, screens: vec![], layout: None, caps: vec![], place: None, layout_rev: 0, layout3: None };
                let mut s = b.accept_session(conn, hello).await.unwrap();
                let got: Msg = read_frame(&mut s.recv).await.unwrap().unwrap();
                assert_eq!(got, Msg::Move { dx: 1, dy: 2 });
                write_frame(&mut s.send, &Msg::Back { along: 0.5 }).await.unwrap();
                let _ = tokio::time::timeout(Duration::from_secs(3), s.conn.closed()).await;
            })
        };
        let code = async move { Ok(tokio::task::spawn_blocking(move || code_rx.recv()).await??) };
        let peer = a.pair(b.id(), code).await.unwrap();
        assert_eq!(peer.name, "Mac");
        assert!(b.peer(&a.id()).is_some());

        let hello = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: vec![], place: None, layout_rev: 0, layout3: None };
        let mut s = a.connect(b.id(), hello).await.unwrap();
        assert!(matches!(s.hello, Msg::Hello { os: Os::Macos, .. }));
        write_frame(&mut s.send, &Msg::Move { dx: 1, dy: 2 }).await.unwrap();
        let back: Msg = read_frame(&mut s.recv).await.unwrap().unwrap();
        assert_eq!(back, Msg::Back { along: 0.5 });
        s.conn.close(0u32.into(), b"");
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(base);
    }

    /// El código corto vale mientras está abierto y publicado: al reabrir
    /// cambia (y el anterior se despublica), al cerrar se olvida, y lo mal
    /// formado falla sin tocar la red.
    #[tokio::test]
    async fn el_codigo_corto_vale_mientras_esta_abierto_y_publicado() {
        async fn wait_code(a: &Node) -> String {
            for _ in 0..200 {
                if let Some(code) = a.invite_code() {
                    // Publicado con su llave: lo que se muestra se resuelve.
                    assert!(crate::invite::InviteCode::parse(&code).is_some());
                    return code;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("el código no se publicó a tiempo");
        }

        let base = std::env::temp_dir().join(format!("atic-kvm-invite-{}", std::process::id()));
        let a = Node::start(&base.join("a"), "PC".into()).await.unwrap();
        assert_eq!(a.invite_code(), None);
        a.open_pairing(Duration::from_secs(60));
        // Todavía derivando: no se muestra nada a medias.
        assert_eq!(a.invite_code(), None);
        let code = wait_code(&a).await;
        // Reabrir genera uno nuevo.
        a.open_pairing(Duration::from_secs(60));
        let other = wait_code(&a).await;
        assert_ne!(code, other);
        a.close_pairing();
        assert_eq!(a.invite_code(), None);
        // Mal formado o un id largo: falla sin tocar la red (ni reintenta).
        let t = std::time::Instant::now();
        assert!(a.resolve_invite("corto").await.is_err());
        assert!(a.resolve_invite(&a.id().to_string()).await.is_err());
        assert!(t.elapsed() < invite::RESOLVE_RETRY_WAIT, "reintentó lo que falla sin red");
        let _ = std::fs::remove_dir_all(base);
    }

    /// Cerrar antes de que termine la derivación no deja un código a medias:
    /// el bucle lo nota y no publica nada.
    #[tokio::test]
    async fn cerrar_antes_de_publicar_no_deja_codigo() {
        let base = std::env::temp_dir().join(format!("atic-kvm-invite-cierre-{}", std::process::id()));
        let a = Node::start(&base.join("a"), "PC".into()).await.unwrap();
        a.open_pairing(Duration::from_secs(60));
        a.close_pairing();
        // Más que la derivación: si algo se publicara, ya se vería.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(a.invite_code(), None);
        assert!(!a.pairing_open());
        let _ = std::fs::remove_dir_all(base);
    }

    /// Dos equipos en la misma máquina se encuentran por mDNS aunque se
    /// pregunte después de que ya se vieron. Depende del multicast de la red
    /// (no anda en todas partes): `cargo test -p atic-kvm -- --ignored nearby`.
    #[tokio::test]
    #[ignore]
    async fn nearby_ve_a_los_que_ya_se_conocian() {
        let base = std::env::temp_dir().join(format!("atic-kvm-nearby-{}", std::process::id()));
        let a = Node::start(&base.join("a"), "PC".into()).await.unwrap();
        let b = Node::start(&base.join("b"), "Mac".into()).await.unwrap();
        // Se dan tiempo para verse antes de que nadie busque.
        tokio::time::sleep(Duration::from_secs(6)).await;
        let started = Instant::now();
        let found = a.nearby(Duration::from_secs(4)).await;
        assert!(found.iter().any(|(id, name)| *id == b.id() && name == "Mac"), "{found:?}");
        assert!(!found.iter().any(|(id, _)| *id == a.id()));
        // Ya los tenía: no espera.
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn el_vinculo_solo_se_atiende_abierto_de_a_uno_y_con_tope_de_fallos() {
        let now = Instant::now();
        let mut gate = PairGate::default();
        // Nadie lo abrió.
        assert_eq!(gate.enter(now), Err(PAIR_CLOSED));
        gate.open_until = Some(now + Duration::from_secs(60));
        assert_eq!(gate.enter(now), Ok(()));
        // De a uno: el segundo se rechaza mientras el primero no termine.
        assert_eq!(gate.enter(now), Err(PAIR_BUSY));
        gate.busy = false;
        // Pasado el plazo, cerrado otra vez.
        assert_eq!(gate.enter(now + Duration::from_secs(61)), Err(PAIR_CLOSED));

        // Al quinto fallo no se atiende a nadie por un rato, aunque se abra de nuevo.
        for _ in 0..MAX_PAIR_FAILS - 1 {
            gate.failed(now);
        }
        assert_eq!(gate.enter(now), Ok(()));
        gate.busy = false;
        gate.failed(now);
        gate.open_until = Some(now + PAIR_LOCKOUT * 2);
        assert_eq!(gate.enter(now), Err(PAIR_LOCKED));
        assert_eq!(gate.enter(now + PAIR_LOCKOUT - Duration::from_secs(1)), Err(PAIR_LOCKED));
        assert_eq!(gate.enter(now + PAIR_LOCKOUT), Ok(()));
        gate.busy = false;

        // Un vínculo logrado lo cierra y borra los fallos.
        gate.failed(now);
        gate.paired();
        assert_eq!(gate.failures, 0);
        assert_eq!(gate.enter(now + PAIR_LOCKOUT), Err(PAIR_CLOSED));
    }

    #[test]
    fn el_estado_del_vinculo_dice_cuanto_queda() {
        let now = Instant::now();
        let mut gate = PairGate::default();
        assert_eq!(gate.state(now), PairingState::Closed);
        gate.open_until = Some(now + Duration::from_secs(300));
        assert_eq!(gate.state(now + Duration::from_secs(60)), PairingState::Open(Duration::from_secs(240)));
        assert_eq!(gate.state(now + Duration::from_secs(300)), PairingState::Closed);
        // Bloqueado gana, aunque se abra de nuevo, y después queda como estaba.
        for _ in 0..MAX_PAIR_FAILS {
            gate.failed(now);
        }
        assert_eq!(gate.state(now), PairingState::Locked(PAIR_LOCKOUT));
        gate.open_until = Some(now + PAIR_LOCKOUT * 2);
        assert_eq!(gate.state(now + Duration::from_secs(1)), PairingState::Locked(PAIR_LOCKOUT - Duration::from_secs(1)));
        assert_eq!(gate.state(now + PAIR_LOCKOUT), PairingState::Open(PAIR_LOCKOUT));
    }

    /// Un llavero de mentira, que puede fallar al leer o al escribir.
    #[derive(Default)]
    struct FakeStore {
        value: Mutex<Option<String>>,
        fail_get: bool,
        fail_set: bool,
    }

    impl KeyStore for FakeStore {
        fn get(&self) -> Result<Option<String>> {
            if self.fail_get {
                bail!("llavero cerrado");
            }
            Ok(self.value.lock().unwrap().clone())
        }

        fn set(&self, hex: &str) -> Result<()> {
            if self.fail_set {
                bail!("llavero de solo lectura");
            }
            *self.value.lock().unwrap() = Some(hex.to_string());
            Ok(())
        }
    }

    fn key_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-kvm-key-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn la_clave_del_archivo_pasa_al_llavero_y_el_archivo_se_borra() {
        let dir = key_dir("migra");
        let file = dir.join("secret.key");
        let old = load_or_create_key(&file).unwrap();
        let store = FakeStore::default();
        let key = load_identity(&dir, &store, false).unwrap();
        assert_eq!(key.to_bytes(), old.to_bytes());
        assert_eq!(store.value.lock().unwrap().as_deref(), Some(key_hex(&old).as_str()));
        assert!(!file.exists());
        // Después sale del llavero, la misma.
        assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), old.to_bytes());
        assert!(!file.exists());

        // Una copia igual que no se alcanzó a borrar se borra; una distinta se deja.
        write_private(&file, &old.to_bytes()).unwrap();
        assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), old.to_bytes());
        assert!(!file.exists());
        let other = load_or_create_key(&file).unwrap();
        assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), old.to_bytes());
        assert_eq!(read_key(&file).unwrap().unwrap().to_bytes(), other.to_bytes());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn si_el_llavero_falla_la_identidad_no_se_pierde() {
        // No se puede escribir: la clave sigue en el archivo, la misma cada vez.
        let dir = key_dir("solo-lectura");
        let file = dir.join("secret.key");
        let old = load_or_create_key(&file).unwrap();
        let store = FakeStore { fail_set: true, ..Default::default() };
        for _ in 0..2 {
            assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), old.to_bytes());
            assert!(file.exists());
        }
        // Una nueva, sin poder escribir en el llavero, queda en el archivo.
        std::fs::remove_file(&file).unwrap();
        let new = load_identity(&dir, &store, false).unwrap();
        assert_eq!(read_key(&file).unwrap().unwrap().to_bytes(), new.to_bytes());
        assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), new.to_bytes());

        // No se puede leer: con archivo se usa el archivo; sin él no se inventa otra.
        let store = FakeStore { fail_get: true, ..Default::default() };
        assert_eq!(load_identity(&dir, &store, false).unwrap().to_bytes(), new.to_bytes());
        assert!(file.exists());
        std::fs::remove_file(&file).unwrap();
        assert!(load_identity(&dir, &store, false).is_err());
        assert!(!file.exists());
        assert!(store.value.lock().unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn una_clave_nueva_va_al_llavero_y_no_al_disco() {
        let dir = key_dir("nueva");
        let store = FakeStore::default();
        let key = load_identity(&dir, &store, false).unwrap();
        assert_eq!(store.value.lock().unwrap().as_deref(), Some(key_hex(&key).as_str()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(key_from_hex(&key_hex(&key)).unwrap().to_bytes(), key.to_bytes());
        assert!(key_from_hex("abc").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn en_desarrollo_no_se_mueve_el_archivo_y_se_copia_lo_del_llavero() {
        // Con archivo: se usa tal cual y el llavero ni se toca.
        let dir = key_dir("dev");
        let file = dir.join("secret.key");
        let old = load_or_create_key(&file).unwrap();
        let closed = FakeStore { fail_get: true, fail_set: true, ..Default::default() };
        assert_eq!(load_identity(&dir, &closed, true).unwrap().to_bytes(), old.to_bytes());
        assert!(file.exists());
        assert!(!dir.join("secret.key.dev").exists());

        // Ya en el llavero (la instalada la pasó): se lee una vez y queda la copia.
        std::fs::remove_file(&file).unwrap();
        let store = FakeStore::default();
        store.set(&key_hex(&old)).unwrap();
        assert_eq!(load_identity(&dir, &store, true).unwrap().to_bytes(), old.to_bytes());
        assert_eq!(load_identity(&dir, &closed, true).unwrap().to_bytes(), old.to_bytes());
        // La instalada no mira la copia de desarrollo.
        assert!(load_identity(&dir, &closed, false).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Un equipo que nadie abrió para vincular cierra el pedido sin mostrar
    /// código; abierto, atiende uno solo a la vez.
    #[tokio::test]
    async fn sin_abrir_el_vinculo_no_se_muestra_codigo() {
        let base = std::env::temp_dir().join(format!("atic-kvm-gate-{}", std::process::id()));
        let a = Node::start(&base.join("a"), "PC".into()).await.unwrap();
        let b = Node::start(&base.join("b"), "Mac".into()).await.unwrap();
        let c = Node::start(&base.join("c"), "Otro".into()).await.unwrap();
        for node in [&a, &c] {
            node.endpoint.address_lookup().unwrap().add(iroh::address_lookup::MemoryLookup::from_endpoint_info([b.endpoint.addr()]));
        }
        let accept = |b: Arc<Node>| async move { b.endpoint.accept().await.unwrap().accept().unwrap().await.unwrap() };
        let never = || async { anyhow::Ok(std::future::pending::<String>().await) };

        // Cerrado: ni código ni vínculo, y quien pide sabe por qué.
        let server = {
            let b = b.clone();
            tokio::spawn(async move {
                let conn = accept(b.clone()).await;
                b.serve_pair(conn, |_, _| panic!("no debería mostrar un código")).await.unwrap()
            })
        };
        let refused = a.pair(b.id(), never()).await.unwrap_err();
        assert!(refused.to_string().contains("no está esperando"), "{refused:#}");
        assert_eq!(server.await.unwrap(), None);
        assert!(b.peers().is_empty());

        // Abierto: el primero recibe su código; el segundo, mientras tanto, no.
        b.open_pairing(Duration::from_secs(60));
        let (shown_tx, shown_rx) = tokio::sync::oneshot::channel::<()>();
        let shown_tx = Mutex::new(Some(shown_tx));
        let first = {
            let b = b.clone();
            tokio::spawn(async move {
                let conn = accept(b.clone()).await;
                let show = move |_: &str, _: &str| {
                    let _ = shown_tx.lock().unwrap().take().unwrap().send(());
                };
                b.serve_pair(conn, show).await
            })
        };
        let asking = {
            let a = a.clone();
            let id = b.id();
            tokio::spawn(async move { a.pair(id, never()).await })
        };
        shown_rx.await.unwrap();
        let second = {
            let b = b.clone();
            tokio::spawn(async move {
                let conn = accept(b.clone()).await;
                b.serve_pair(conn, |_, _| panic!("no debería mostrar un segundo código")).await.unwrap()
            })
        };
        let busy = c.pair(b.id(), never()).await.unwrap_err();
        assert!(busy.to_string().contains("otro pedido"), "{busy:#}");
        assert_eq!(second.await.unwrap(), None);

        // El primero se va sin escribir el código: cuenta como intento fallido.
        asking.abort();
        let _ = asking.await;
        a.endpoint.close().await;
        assert!(first.await.unwrap().is_err());
        assert_eq!(b.gate().failures, 1);
        assert!(!b.gate().busy);
        let _ = std::fs::remove_dir_all(base);
    }
}
