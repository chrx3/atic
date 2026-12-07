//! Vincular equipos en redes distintas con un código corto, sin servidor
//! propio: se usa como directorio el pkarr de n0 que iroh ya usa
//! (`Endpoint::builder(presets::N0)` en [`crate::link`]).
//!
//! - Quien espera el vínculo genera un código legible de ~43 bits, p. ej.
//!   `K7Q-4MX-9TP` (sin caracteres ambiguos: sin 0/O, 1/I/L, y sin S/Z/B/G
//!   que se confunden con 5/2/8/6 al dictarlos).
//! - Del código se deriva una `SecretKey` (el casillero) con una derivación
//!   lenta (cientos de ms): probar códigos al azar no sirve. Esa llave NO es
//!   la identidad del equipo, y el código nunca se publica ni se manda.
//! - Quien espera publica, firmado con la llave del casillero, un paquete
//!   pkarr con su id real y su nombre, con TTL corto. Quien vincula deriva la
//!   misma llave, lo lee, verifica la firma y sigue con el vínculo normal
//!   ([`crate::link::Node::pair`], con su código de 6 dígitos de siempre).
//! - Un código solo vale mientras está abierto: al cerrarse, vencerse o
//!   vincularse se olvida (y se publica un paquete vacío si se puede).

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use iroh::{address_lookup::{N0_DNS_PKARR_RELAY_PROD, N0_DNS_PKARR_RELAY_STAGING, PkarrRelayClient}, Endpoint, EndpointId, SecretKey};
use iroh_dns::{endpoint_info::{EndpointData, EndpointInfo, UserData}, pkarr::SignedPacket};

use crate::proto::clean_name;

/// Lo que vive el código abierto en el directorio (5 min, como la ventana).
pub const INVITE_TTL: u32 = 300;
/// Cada cuánto se republica mientras sigue abierto.
pub const REPUBLISH_EVERY: Duration = Duration::from_secs(60);
/// Si publicar falla, se reintenta con esta espera creciente (2, 5, 10 y de
/// ahí 30 s): el código aparece en cuanto el directorio lo tiene, sin esperar
/// el turno de 60 s.
pub const PUBLISH_BACKOFF: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10), Duration::from_secs(30)];
/// Cuántas veces resuelve quien vincula antes de rendirse (el otro puede
/// estar publicando todavía) y cuánto espera entre intentos.
pub const RESOLVE_ATTEMPTS: u32 = 3;
pub const RESOLVE_RETRY_WAIT: Duration = Duration::from_secs(2);
/// Lo más que se espera al publicar o al borrar del directorio.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(15);
/// Lo más que se espera al resolver un código (incluye la red).
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Cuántas vueltas da la derivación: en un equipo normal, cientos de ms.
pub const KDF_ROUNDS: usize = 5_000_000;
/// De qué está derivado el casillero (que no se confunda con otra cosa).
const KDF_DOMAIN: &[u8] = b"atic-kvm-invite-v1";
/// Lo que va firmado en el paquete, antes del id y el nombre.
const PAYLOAD_V1: &str = "v1";
/// Sin 0/O, 1/I/L, y sin las letras que se confunden con dígitos al
/// dictarlas (S/5, Z/2, B/8, G/6): quedan 27. 9 letras dan 27^9 (~43 bits,
/// de sobra sobre los ~40 que hacen falta para que no se adivine).
const ALPHABET: &[u8] = b"ACDEFHJKMNPQRTUVWXY23456789";
/// 9 letras de 27 (~43 bits), en grupos de 3: `K7Q-4MX-9TP`.
pub const CODE_LEN: usize = 9;

/// Un código corto ya normalizado (9 letras del alfabeto, sin guiones).
#[derive(Clone, PartialEq, Eq)]
pub struct InviteCode(String);

/// Redactado a propósito: el código solo vive en la pantalla, nunca en el registro.
impl std::fmt::Debug for InviteCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteCode(..)")
    }
}

impl InviteCode {
    /// Uno nuevo, al azar (~43 bits, con `getrandom`).
    pub fn generate() -> Result<Self> {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).map_err(|e| anyhow!("{e}"))?;
        let mut v = u64::from_le_bytes(b) & ((1 << 45) - 1);
        let mut code = [0u8; CODE_LEN];
        for c in code.iter_mut() {
            *c = ALPHABET[(v % ALPHABET.len() as u64) as usize];
            v /= ALPHABET.len() as u64;
        }
        // En ASCII: el alfabeto lo es.
        Ok(Self(String::from_utf8(code.to_vec()).map_err(|e| anyhow!("{e}"))?))
    }

    /// Lo que escribió el usuario: mayúsculas, sin espacios ni guiones. `None`
    /// si no tiene la forma de un código (el id largo se distingue solo).
    pub fn parse(input: &str) -> Option<Self> {
        let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'-').map(|b| b.to_ascii_uppercase()).collect();
        if clean.len() != CODE_LEN || !clean.iter().all(|b| ALPHABET.contains(b)) {
            return None;
        }
        String::from_utf8(clean).ok().map(Self)
    }

    /// Para mostrarlo y dictarlo: `K7Q-4MX-9TP`.
    pub fn display(&self) -> String {
        // ASCII: los cortes caen en letras.
        format!("{}-{}-{}", &self.0[..3], &self.0[3..6], &self.0[6..9])
    }

    /// Ya normalizado, para derivar o comparar.
    pub fn normalized(&self) -> &str {
        &self.0
    }

    /// La llave del casillero: lenta a propósito (cientos de ms). Llamarla
    /// fuera del hilo de UI o de red (`spawn_blocking`).
    pub fn mailbox_key(&self) -> SecretKey {
        let mut h = blake3::Hasher::new();
        h.update(KDF_DOMAIN);
        h.update(self.0.as_bytes());
        let mut out = h.finalize();
        for _ in 0..KDF_ROUNDS {
            out = blake3::hash(out.as_bytes());
        }
        SecretKey::from_bytes(out.as_bytes())
    }
}

/// El cliente del directorio (el relay pkarr de n0), con el TLS del endpoint.
/// Respeta `IROH_FORCE_STAGING_RELAYS`, como el que arma `presets::N0`.
pub fn relay_client(endpoint: &Endpoint) -> PkarrRelayClient {
    let relay = match std::env::var("IROH_FORCE_STAGING_RELAYS") {
        Ok(value) if !value.is_empty() => N0_DNS_PKARR_RELAY_STAGING,
        _ => N0_DNS_PKARR_RELAY_PROD,
    };
    PkarrRelayClient::new(relay.parse().expect("el relay del directorio es una URL válida"), endpoint.tls_config().clone(), Default::default())
}

/// Lo que va en el `user_data` del paquete: la versión, el id real (en hex,
/// que es lo que lee `EndpointId::from_str`) y el nombre (en base64 URL sin
/// relleno: iroh corta el atributo en cada `=`, y el nombre puede traer
/// espacios). Cabe en los 245 bytes del `UserData`: el
/// nombre se corta si hace falta.
fn payload(id: &EndpointId, name: &str) -> Result<String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let name = clean_name(name);
    let name = cut_to_bytes(&name, 129);
    let text = format!("{PAYLOAD_V1} {id} {}", URL_SAFE_NO_PAD.encode(name.as_bytes()));
    UserData::try_from(text.clone()).map(|_| text).map_err(|_| anyhow!("el nombre no cabe en el paquete"))
}

fn cut_to_bytes(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Lo que publica quien espera el vínculo, firmado con la llave del
/// casillero (NO con la identidad del equipo).
pub fn pack(mailbox: &SecretKey, id: &EndpointId, name: &str, ttl: u32) -> Result<SignedPacket> {
    let mut data = EndpointData::default();
    data.set_user_data(Some(payload(id, name)?.parse().map_err(|_| anyhow!("el nombre no cabe en el paquete"))?));
    let info = EndpointInfo::from_parts(mailbox.public(), data);
    info.to_pkarr_signed_packet(mailbox, ttl).map_err(|e| anyhow!("{e:#}"))
}

/// Lee y verifica lo publicado: tiene que estar firmado por la llave del
/// casillero que sale del código, y traer el id y el nombre.
pub fn unpack(packet: &SignedPacket, mailbox: &EndpointId) -> Result<(EndpointId, String)> {
    if packet.public_key() != *mailbox {
        anyhow::bail!("el paquete no es del casillero de este código");
    }
    let info = EndpointInfo::from_pkarr_signed_packet(packet).map_err(|e| anyhow!("paquete ilegible: {e:#}"))?;
    if info.endpoint_id != *mailbox {
        anyhow::bail!("el paquete no es del casillero de este código");
    }
    let text = info.data.user_data().map(|d| d.to_string()).context("el paquete no trae a quién vincular")?;
    parse_payload(&text)
}

fn parse_payload(text: &str) -> Result<(EndpointId, String)> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let mut parts = text.split(' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(PAYLOAD_V1), Some(id), Some(name), None) => {
            let id: EndpointId = id.parse().map_err(|_| anyhow!("el paquete trae un id ilegible"))?;
            let name = String::from_utf8(URL_SAFE_NO_PAD.decode(name).map_err(|_| anyhow!("el paquete trae un nombre ilegible"))?)
                .map_err(|_| anyhow!("el paquete trae un nombre ilegible"))?;
            Ok((id, clean_name(&name)))
        }
        _ => anyhow::bail!("el paquete no trae a quién vincular"),
    }
}

/// Publica el vínculo en el directorio (lo mejor que se pueda: sin red o con
/// el relay caído, el vínculo local y por id siguen funcionando igual).
pub async fn publish(client: &PkarrRelayClient, mailbox: &SecretKey, id: &EndpointId, name: &str) -> Result<()> {
    let packet = pack(mailbox, id, name, INVITE_TTL)?;
    client.publish(&packet).await.map_err(|e| anyhow!("{e:#}"))?;
    Ok(())
}

/// Que el código deje de valer también en el directorio: se publica un paquete
/// vacío firmado con la misma llave (lo mejor que se pueda).
pub async fn unpublish(client: &PkarrRelayClient, mailbox: &SecretKey) -> Result<()> {
    let info = EndpointInfo::from_parts(mailbox.public(), EndpointData::default());
    let packet = info.to_pkarr_signed_packet(mailbox, INVITE_TTL).map_err(|e| anyhow!("{e:#}"))?;
    client.publish(&packet).await.map_err(|e| anyhow!("{e:#}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_codigo_tiene_la_forma_y_se_lee_normalizado() {
        for _ in 0..50 {
            let code = InviteCode::generate().unwrap();
            assert_eq!(code.normalized().len(), CODE_LEN);
            assert!(code.normalized().bytes().all(|b| ALPHABET.contains(&b)));
            let shown = code.display();
            assert_eq!(shown.len(), CODE_LEN + 2);
            assert_eq!(&shown[3..4], "-");
            assert_eq!(&shown[7..8], "-");
            // Lo mostrado se vuelve a leer igual.
            assert_eq!(InviteCode::parse(&shown).unwrap(), code);
        }
        // Minúsculas, espacios y guiones dan lo mismo.
        assert_eq!(InviteCode::parse("k7q-4mx-9tp").unwrap().normalized(), "K7Q4MX9TP");
        assert_eq!(InviteCode::parse("  k7q 4mx 9tp ").unwrap().normalized(), "K7Q4MX9TP");
        assert_eq!(InviteCode::parse("K7Q4MX9TP").unwrap().normalized(), "K7Q4MX9TP");
        // Lo que no tiene la forma no es un código (el id largo se distingue solo).
        assert!(InviteCode::parse("").is_none());
        assert!(InviteCode::parse("K7Q-4MX-9T").is_none());
        assert!(InviteCode::parse("K7Q-4MX-9TPP").is_none());
        // Ambiguos y basura no valen: ni 0/O/1/I/L ni las letras que se
        // confunden con dígitos al dictarlas (S/5, Z/2, B/8, G/6).
        assert!(InviteCode::parse("K70-4MX-9TP").is_none());
        assert!(InviteCode::parse("K7Q-4IX-9TP").is_none());
        assert!(InviteCode::parse("K7L-4MX-9TP").is_none());
        assert!(InviteCode::parse("K7S-4MX-9TP").is_none());
        assert!(InviteCode::parse("K7Q-4MZ-9TP").is_none());
        assert!(InviteCode::parse("K7B-4MX-9TP").is_none());
        assert!(InviteCode::parse("K7Q-4MG-9TP").is_none());
        assert!(InviteCode::parse("K7Q-4MX-9T!").is_none());
        assert!(InviteCode::parse("K7Q-4MX-9TX ").is_some());
        // Un id de endpoint no se confunde con un código.
        let id = SecretKey::generate().public();
        assert!(InviteCode::parse(&id.to_string()).is_none());
        assert!(InviteCode::parse(&id.to_z32()).is_none());
    }

    #[test]
    fn la_derivacion_es_estable_y_distinta_por_codigo() {
        let a = InviteCode::parse("K7Q-4MX-9TP").unwrap();
        // La normalización no cambia la llave.
        for twin in ["k7q-4mx-9tp", "K7Q4MX9TP", " k7q 4mx-9tp "] {
            assert_eq!(a.mailbox_key().to_bytes(), InviteCode::parse(twin).unwrap().mailbox_key().to_bytes());
        }
        // Códigos distintos, llaves distintas.
        let b = InviteCode::parse("K7Q-4MX-9TQ").unwrap();
        assert_ne!(a.mailbox_key().to_bytes(), b.mailbox_key().to_bytes());
        // La llave del casillero no es ninguna identidad conocida.
        let own = SecretKey::generate();
        assert_ne!(a.mailbox_key().to_bytes(), own.to_bytes());
        // Publica como id del paquete, y el código nunca aparece en claro.
        assert_eq!(a.mailbox_key().public().to_string().len(), 64);
    }

    #[test]
    fn el_paquete_lleva_el_id_y_el_nombre_y_se_rechaza_el_ajeno() {
        let code = InviteCode::parse("K7Q-4MX-9TP").unwrap();
        let mailbox = code.mailbox_key();
        let id = SecretKey::generate().public();
        let packet = pack(&mailbox, &id, "Mac de Chris", INVITE_TTL).unwrap();
        // Va firmado por el casillero, no por el equipo.
        assert_eq!(packet.public_key(), mailbox.public());
        assert_eq!(unpack(&packet, &mailbox.public()).unwrap(), (id, "Mac de Chris".into()));
        // Nombres con espacios y paréntesis van y vuelven.
        let packet = pack(&mailbox, &id, "PC (oficina) ñ", INVITE_TTL).unwrap();
        assert_eq!(unpack(&packet, &mailbox.public()).unwrap().1, "PC (oficina) ñ");
        // Con un largo que en base64 normal llevaría relleno `=`: iroh corta ahí.
        let packet = pack(&mailbox, &id, "Equipo de prueba", INVITE_TTL).unwrap();
        assert_eq!(unpack(&packet, &mailbox.public()).unwrap().1, "Equipo de prueba");
        // Firmado por otra llave: se rechaza.
        let other = InviteCode::parse("AAAAAAAAA").unwrap().mailbox_key();
        let foreign = pack(&other, &id, "Otro", INVITE_TTL).unwrap();
        assert!(unpack(&foreign, &mailbox.public()).is_err());
        // Vacío (el que se publica al cerrar): no trae a quién vincular.
        let empty = EndpointInfo::from_parts(mailbox.public(), EndpointData::default())
            .to_pkarr_signed_packet(&mailbox, INVITE_TTL)
            .unwrap();
        assert!(unpack(&empty, &mailbox.public()).is_err());
        // Basura no pasa.
        assert!(parse_payload("v1").is_err());
        assert!(parse_payload("v1 no-es-un-id eA==").is_err());
        assert!(parse_payload("v2 abc eA== extra").is_err());
    }

    /// Entre dos redes de verdad, por el relay de n0: quien espera publica y
    /// quien vincula resuelve. Toca la red real: `cargo test -p atic-kvm -- --ignored invite_red`.
    #[tokio::test]
    #[ignore]
    async fn invite_red_publica_y_resuelve_por_el_relay_de_n0() {
        let endpoint = Endpoint::builder(iroh::endpoint::presets::N0).bind().await.unwrap();
        let client = relay_client(&endpoint);
        let code = InviteCode::generate().unwrap();
        let mailbox = tokio::task::spawn_blocking({
            let code = code.clone();
            move || code.mailbox_key()
        })
        .await
        .unwrap();
        let id = endpoint.id();
        publish(&client, &mailbox, &id, "Equipo de prueba").await.unwrap();
        let packet =
            tokio::time::timeout(RESOLVE_TIMEOUT, client.resolve(mailbox.public())).await.unwrap().unwrap();
        assert_eq!(unpack(&packet, &mailbox.public()).unwrap().0, id);
        unpublish(&client, &mailbox).await.unwrap();
        // Borrado: ya no resuelve a quién vincular (o no resuelve nada).
        let mut gone = false;
        for _ in 0..RESOLVE_ATTEMPTS {
            match tokio::time::timeout(RESOLVE_TIMEOUT, client.resolve(mailbox.public())).await {
                Err(_) | Ok(Err(_)) => {
                    gone = true;
                    break;
                }
                Ok(Ok(packet)) => {
                    if unpack(&packet, &mailbox.public()).is_err() {
                        gone = true;
                        break;
                    }
                    tokio::time::sleep(RESOLVE_RETRY_WAIT).await;
                }
            }
        }
        assert!(gone, "el directorio sigue resolviendo el código borrado");
    }
}
