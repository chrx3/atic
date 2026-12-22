//! Los mensajes entre los dos equipos: frames JSON con su largo delante
//! (`[u32 BE][JSON]`), en un solo bi-stream por sesión.

use anyhow::{bail, Context, Result};
use atic_core::migrate::{Item, Want};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::layout::{Layout3, Rect, Side};

/// La sesión de mouse y teclado. Un cambio incompatible cambia la versión.
pub const ALPN: &[u8] = b"atic/kvm/1";
/// El vínculo con código (una conexión corta por intento).
pub const PAIR_ALPN: &[u8] = b"atic/kvm-pair/1";

/// Por qué se cierra un pedido de vínculo sin atenderlo (el código con que se
/// cierra la conexión): nadie abrió el vínculo en este equipo, ya se atiende
/// otro pedido, o hubo demasiados intentos fallidos.
pub const PAIR_CLOSED: u32 = 10;
pub const PAIR_BUSY: u32 = 11;
pub const PAIR_LOCKED: u32 = 12;

/// Lo más grande que cruza es una imagen copiada ([`Msg::ClipImage`]).
const MAX_FRAME: u32 = 32 * 1024 * 1024;
/// Tope del saludo y de todo el vínculo: se leen antes de saber quién es el
/// otro, así que un desconocido no alcanza a hacer reservar los 32 MB.
pub const MAX_GREETING: u32 = 16 * 1024;
/// Lo más largo del nombre de un equipo (se muestra y se guarda en `peers.json`).
pub const MAX_NAME: usize = 60;
/// Un texto copiado que pase de esto no se comparte.
pub const MAX_CLIP_TEXT: usize = 1024 * 1024;
/// Ni una imagen cuyo PNG pase de esto.
pub const MAX_CLIP_PNG: usize = 20 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Macos,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Other
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Right,
    Middle,
    /// Los botones laterales (atrás y adelante en el navegador).
    Back,
    Forward,
}

/// Lo que va por la sesión. El equipo con el mouse manda casi todo; el otro
/// solo saluda y devuelve el cursor ([`Msg::Back`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    /// Lo primero que manda cada lado. `layout`: de qué lado de quien recibe
    /// está quien saluda, si quien saluda comparte con él (el PC con el Mac a
    /// su derecha manda `left`): así el otro puede devolver el cursor por el
    /// lado correcto sin configurarlo. Solo va al compartir, porque las
    /// versiones anteriores lo leen como «el otro comparte conmigo».
    ///
    /// Desde [`CAP_LAYOUT2`] también van `place` (lo mismo que `layout`, con
    /// la misma convención, pero siempre que haya un lado elegido) y
    /// `layout_rev` (cuándo se eligió, ver [`Msg::Layout`]). Un saludo de
    /// antes llega sin `caps`, `place` ni `layout_rev`.
    Hello {
        name: String,
        os: Os,
        screens: Vec<Rect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<Side>,
        /// Lo que entiende quien saluda ([`CAP_LAYOUT2`], [`CAP_PING`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caps: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<Side>,
        #[serde(default, skip_serializing_if = "is_zero")]
        layout_rev: u64,
        /// El documento de orden completo ([`CAP_LAYOUT3`]), si lo hay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout3: Option<Layout3>,
    },
    /// El cursor entra por `side` de las pantallas de quien recibe, a `along`
    /// (0 a 1) del largo de ese borde.
    Enter { side: Side, along: f64 },
    /// El cursor del otro se acerca al borde por el que entraría aquí: `side` es el lado de ESTE equipo
    /// (el que recibe) por donde entraría, `along` la fracción 0..1 de ese lado (misma semántica que
    /// Enter.along) y `near` 0..1 (1 = pegado al borde, 0 = se alejó: apagar).
    Approach { side: Side, along: f64, near: f32 },
    /// Movimiento relativo, en píxeles de quien manda (ya con su aceleración).
    Move { dx: i32, dy: i32 },
    Button { button: Button, down: bool },
    /// La rueda, en saltos (un clic de rueda es 1). `dy` positivo: hacia
    /// adelante (la página sube); `dx` positivo: a la derecha.
    Wheel { dx: f32, dy: f32 },
    /// Una tecla, como código HID (página 7, [`crate::keys`]).
    Key { hid: u16, down: bool },
    /// Quien manda recuperó el cursor sin que volviera por el borde (el atajo
    /// de emergencia): quien recibe suelta todo lo que tenga apretado.
    Leave,
    /// Quien recibe devuelve el cursor: cruzó de vuelta el borde por el que
    /// entró, a `along` de su largo.
    Back { along: f64 },
    /// Del controlado al visitante: alguien usa este equipo (o no se puede
    /// inyectar); el cursor vuelve a donde salió, como con [`Msg::Back`].
    /// Solo a quien anunció [`CAP_YIELD`]; a uno viejo se le manda `Back`.
    Yield { reason: YieldReason },
    /// Se copió texto en el otro equipo.
    ClipText { text: String },
    /// Se copió una imagen en el otro equipo: PNG en base64.
    ClipImage { png: String },
    /// Quien manda cambió de qué lado está el otro ([`CAP_LAYOUT2`]). Misma
    /// convención que `layout` del saludo: `side` es de qué lado de quien
    /// recibe está quien manda (el PC que puso al Mac a su derecha manda
    /// `left`), así que quien recibe lo guarda tal cual. `rev`: milisegundos
    /// desde 1970 de ese cambio. Gana el `rev` mayor y, si empatan, el lado
    /// del equipo con el id mayor; quien pierde adopta el del otro.
    Layout { side: Side, rev: u64 },
    /// El documento de orden completo (solo a quien anunció [`CAP_LAYOUT3`]).
    Layout3 { doc: Layout3 },
    /// El cursor que este equipo recibe empuja hacia fuera por `side` (de ESTE equipo) a `along`:
    /// quien manda decide a dónde va (vuelve, pasa a otro equipo o se queda). Solo a quien anunció
    /// [`CAP_LAYOUT3`]; a uno viejo, [`Msg::Back`] como hoy.
    Exit { side: Side, along: f64 },
    /// Mientras el cursor está en el otro, cada segundo ([`CAP_PING`]): si no
    /// contesta, el mouse y el teclado vuelven a este equipo.
    Ping,
    Pong,
    /// Quien recibe contesta a [`Msg::Ping`], además del `Pong`, mientras de verdad tiene el
    /// cursor del otro ([`CAP_HELD`]). Si no llega, quien manda recupera el mouse y el teclado:
    /// un `Pong` solo prueba que el otro está vivo, no que esté controlado.
    Held,
    /// Quien recibe no puede mover el mouse ni el teclado donde está ([`CAP_BLOCKED`]):
    /// Windows no deja con una ventana de administrador adelante o con su pantalla segura
    /// (el aviso de permisos de administrador). `None`: ya puede. Quien manda lo muestra,
    /// porque la pantalla segura tapa todo en la del otro.
    Blocked {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<Blocked>,
    },
    /// Quien mira y controla: el puntero en fracción 0..1 del monitor compartido (x a la derecha, y hacia abajo).
    PointerAt { x: f64, y: f64 },
    /// Quien comparte le dice a quien mira si puede controlar ahora.
    Control { state: ControlState },
    /// Pide un permiso, a quien anunció [`CAP_ASK`]: controlar su pantalla (quien la mira o
    /// está por mirarla) o compartir el portapapeles.
    Ask { what: Access },
    /// Si quien lo manda comparte el portapapeles con este equipo, a quien anunció
    /// [`CAP_ASK`]: al conectarse y cada vez que cambia.
    Grants { clipboard: bool },
    /// Antes de lo copiado, a quien anunció [`CAP_CLIP2`]: qué es y su número
    /// (`ts`: milisegundos desde 1970 de la copia).
    ClipMeta { seq: u64, kind: crate::clip::ClipItemKind, size: u64, ts: u64 },
    /// Quien recibe ya dejó en su portapapeles lo copiado con ese número.
    ClipAck { seq: u64 },
    /// El traspaso de reuniones a otro equipo (solo a quien anunció [`CAP_MIGRATE`]).
    Migrate { msg: MigrateMsg },
}

/// Lo que se dicen dos equipos para pasar reuniones de uno a otro. Todo lo que
/// llega es de afuera: no se usa como ruta y tiene topes
/// ([`MigrateMsg::within_limits`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum MigrateMsg {
    /// Del que manda: lo que puede mandar.
    Offer { session: u64, items: Vec<Item> },
    /// Del que recibe: si acepta, y lo que le falta.
    Answer { session: u64, accept: bool, want: Vec<Want> },
    /// Del que recibe: ya importó la reunión (o no pudo).
    ItemDone { session: u64, item: String, ok: bool, reason: Option<String> },
    /// Del que manda: ya no va nada más.
    Finished { session: u64 },
    /// Cualquiera de los dos.
    Cancel { session: u64 },
    /// De una versión más nueva: no se entiende y se ignora.
    #[serde(other)]
    Other,
}

/// Lo más de reuniones que se ofrecen (o se piden) de una vez.
pub const MAX_MIGRATE_ITEMS: usize = 20_000;
/// Lo más de archivos de una reunión.
pub const MAX_MIGRATE_FILES: usize = 5_000;

impl MigrateMsg {
    /// Si las listas caben en los topes. Se mira al mandar y al recibir.
    pub fn within_limits(&self) -> bool {
        match self {
            MigrateMsg::Offer { items, .. } => items.len() <= MAX_MIGRATE_ITEMS && items.iter().all(|i| i.files.len() <= MAX_MIGRATE_FILES),
            MigrateMsg::Answer { want, .. } => want.len() <= MAX_MIGRATE_ITEMS && want.iter().all(|w| w.files.len() <= MAX_MIGRATE_FILES),
            _ => true,
        }
    }
}

/// [`Msg`] se compara entero, y lo que viaja en un `Offer` no trae `PartialEq`:
/// se compara lo que iría por el cable.
impl PartialEq for MigrateMsg {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}

/// Lo que se le puede pedir a otro equipo ([`Msg::Ask`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Control,
    Clipboard,
    /// De una versión más nueva: no se entiende y no se contesta.
    #[serde(other)]
    Other,
}

/// Si quien mira una pantalla ajena puede controlarla ahora.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    /// No puede: no hay vista, no se le dio permiso, no hay monitor compartido
    /// o el otro equipo no entiende el control.
    Off,
    /// Puede: está mirando, tiene permiso y hay monitor compartido.
    On,
    /// Puede en general, pero en pausa porque alguien está usando el equipo
    /// que comparte hace menos de 1,5 s: vuelve solo a `On`.
    Paused,
    /// De una versión más nueva: no se entiende; se trata como `Off`.
    #[serde(other)]
    Other,
}

/// Por qué el equipo controlado devuelve el cursor ([`Msg::Yield`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum YieldReason {
    /// Alguien está usando el equipo controlado.
    LocalUse,
    /// Había uso local hace un instante: no se lo deja entrar.
    Busy,
    /// No se puede inyectar ahí (como [`Blocked`]).
    Blocked,
    /// De una versión más nueva: no se entiende; se trata como uso local.
    #[serde(other)]
    Other,
}

/// Por qué quien recibe no puede mover el mouse ni el teclado ([`Msg::Blocked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// Una ventana de un proceso de administrador está adelante.
    Admin,
    /// La pantalla segura: el aviso de permisos de administrador, Ctrl+Alt+Supr.
    Secure,
}

/// Entiende [`Msg::Layout`] y los campos nuevos del saludo.
pub const CAP_LAYOUT2: &str = "layout2";
/// Contesta [`Msg::Ping`].
pub const CAP_PING: &str = "ping";
/// Manda y entiende [`Msg::Held`] (supone [`CAP_PING`]).
pub const CAP_HELD: &str = "held";
/// Manda y entiende las imágenes del portapapeles por su propia corriente.
pub const CAP_CLIP_STREAM: &str = "clip_stream";
/// Entiende [`Msg::Blocked`].
pub const CAP_BLOCKED: &str = "blocked";
/// Manda y entiende [`Msg::Yield`]: puede ceder el cursor cuando alguien usa
/// el equipo controlado (o no dejar entrar si se lo está usando).
pub const CAP_YIELD: &str = "yield";
/// Sirve su pantalla por `atic/video/2` a los equipos vinculados.
pub const CAP_SCREEN: &str = "screen";
/// Quien mira la pantalla de otro puede controlarla ([`Msg::PointerAt`] y [`Msg::Control`]).
pub const CAP_SCREEN_CONTROL: &str = "screen_control";
/// Entiende [`Msg::Ask`] y [`Msg::Grants`]: se le puede pedir un permiso en el momento.
pub const CAP_ASK: &str = "ask";
/// Entiende Msg::Approach.
pub const CAP_APPROACH: &str = "approach";
/// Manda y entiende el protocolo de archivos `xfer2`: corriente bidi con
/// `Resume`/`Progress`/`Ack`/`Cancel`, progreso, cancelación y reanudación.
pub const CAP_XFER2: &str = "xfer2";
/// Entiende [`Msg::Layout3`], [`Msg::Exit`] y `layout3` del saludo.
pub const CAP_LAYOUT3: &str = "layout3";
/// Manda y entiende [`Msg::ClipMeta`] y [`Msg::ClipAck`] del portapapeles.
pub const CAP_CLIP2: &str = "clip2";
/// Entiende [`Msg::Migrate`] y los envíos `Purpose::Migration`. A quien no la
/// anuncia no se le manda nada de eso (leería un propósito que no conoce).
pub const CAP_MIGRATE: &str = "migrate";
/// Lo que entiende esta versión (va en el saludo).
pub fn caps() -> Vec<String> {
    vec![CAP_LAYOUT2.into(), CAP_PING.into(), CAP_HELD.into(), CAP_CLIP_STREAM.into(), CAP_BLOCKED.into(), CAP_SCREEN.into(), CAP_YIELD.into(), CAP_SCREEN_CONTROL.into(), CAP_ASK.into(), CAP_APPROACH.into(), CAP_LAYOUT3.into(), CAP_XFER2.into(), CAP_CLIP2.into(), CAP_MIGRATE.into()]
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Lo que va por la conexión de vínculo ([`PAIR_ALPN`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PairMsg {
    /// Quien quiere vincularse se presenta; el otro muestra un código.
    Ask { name: String, os: Os },
    /// El código ya está en la pantalla del otro.
    CodeShown,
    /// El código que escribió el usuario.
    Code { code: String },
    /// Vinculados: el nombre y el sistema de quien mostró el código.
    Done { name: String, os: Os },
    Refused { reason: String },
}

/// Los bytes de un mensaje ya encuadrado (el largo y el JSON), listos para
/// escribir. Sirve para juntar varios mensajes y mandarlos en un solo envío.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).context("mensaje demasiado grande")?;
    if len > MAX_FRAME {
        bail!("mensaje de {len} bytes supera el tope");
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(&body);
    Ok(buf)
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> Result<()> {
    w.write_all(&encode_frame(msg)?).await?;
    w.flush().await?;
    Ok(())
}

/// `None` si el otro cerró limpio entre dos mensajes.
pub async fn read_frame<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(r: &mut R) -> Result<Option<T>> {
    read_frame_max(r, MAX_FRAME).await
}

/// Como [`read_frame`], con un tope propio para el largo.
pub async fn read_frame_max<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(r: &mut R, max: u32) -> Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len);
    if len > max {
        bail!("mensaje de {len} bytes supera el tope");
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body).context("mensaje ilegible")?))
}

/// Lo que llega por la sesión: un mensaje, o uno que esta versión no conoce.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Msg(Msg),
    /// De una versión más nueva del otro (un tipo que aquí no existe): se
    /// salta sin cortar la sesión. El largo va delante, así que el siguiente
    /// se lee bien.
    Unknown,
}

/// Como [`read_frame`], para la sesión: un mensaje que no se entiende no la corta.
pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Incoming>> {
    let Some(value) = read_frame::<_, serde_json::Value>(r).await? else { return Ok(None) };
    Ok(Some(match serde_json::from_value::<Msg>(value) {
        Ok(msg) => Incoming::Msg(msg),
        Err(e) => {
            tracing::debug!("mensaje desconocido, se salta: {e}");
            Incoming::Unknown
        }
    }))
}

/// Un texto que manda el otro equipo, antes de mostrarlo o guardarlo: sin
/// caracteres de control ni los que cambian el sentido de lectura (con ellos
/// un nombre se lee distinto de lo que es), y a lo más `max` caracteres.
pub fn clean_text(text: &str, max: usize) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let clean: String = text.chars().filter(|c| !hidden(*c)).collect();
    clean.trim().chars().take(max).collect()
}

/// El nombre de un equipo como lo manda el otro, listo para mostrar.
pub fn clean_name(name: &str) -> String {
    let name = clean_text(name, MAX_NAME);
    if name.is_empty() {
        "(sin nombre)".into()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Los mensajes del traspaso van y vuelven, uno de una versión más nueva se
    /// lee como `Other` y los topes dejan fuera las listas desmesuradas.
    #[test]
    fn los_mensajes_del_traspaso_van_y_vuelven_con_topes() {
        for msg in [
            MigrateMsg::Offer { session: 1, items: vec![] },
            MigrateMsg::Answer { session: u64::MAX, accept: true, want: vec![Want { id: "a".into(), files: vec!["mic.wav".into()] }] },
            MigrateMsg::ItemDone { session: 1, item: "a".into(), ok: false, reason: Some("sin espacio".into()) },
            MigrateMsg::Finished { session: 1 },
            MigrateMsg::Cancel { session: 1 },
        ] {
            let msg = Msg::Migrate { msg };
            let json = serde_json::to_string(&msg).unwrap();
            assert!(json.starts_with(r#"{"t":"migrate","msg":{"t":""#), "{json}");
            assert_eq!(serde_json::from_str::<Msg>(&json).unwrap(), msg);
        }
        assert_eq!(serde_json::from_str::<MigrateMsg>(r#"{"t":"del_futuro","session":1}"#).unwrap(), MigrateMsg::Other);
        assert_ne!(MigrateMsg::Cancel { session: 1 }, MigrateMsg::Cancel { session: 2 });

        let want = |n: usize, files: usize| MigrateMsg::Answer { session: 1, accept: true, want: vec![Want { id: "a".into(), files: vec![String::new(); files] }; n] };
        assert!(want(1, MAX_MIGRATE_FILES).within_limits());
        assert!(!want(1, MAX_MIGRATE_FILES + 1).within_limits());
        assert!(!want(MAX_MIGRATE_ITEMS + 1, 0).within_limits());
    }

    #[tokio::test]
    async fn los_mensajes_van_y_vuelven_iguales() {
        let msgs = vec![
            Msg::Hello { name: "Mac de Chris".into(), os: Os::Macos, screens: vec![Rect { x: 0., y: 0., w: 1512., h: 982. }], layout: Some(Side::Left), caps: vec![], place: None, layout_rev: 0, layout3: None },
            Msg::Enter { side: Side::Left, along: 0.25 },
            Msg::Approach { side: Side::Left, along: 0.25, near: 0.5 },
            Msg::Move { dx: -3, dy: 7 },
            Msg::Button { button: Button::Forward, down: true },
            Msg::Wheel { dx: 0., dy: -1.5 },
            Msg::Key { hid: 0x04, down: true },
            Msg::Leave,
            Msg::Back { along: 1.0 },
            Msg::ClipText { text: "copiado ñ".into() },
            Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: Some(Side::Right), layout_rev: 1_763_000_000_000, layout3: None },
            Msg::Layout { side: Side::Top, rev: 7 },
            Msg::Layout3 { doc: Layout3 { rev: 9, devices: vec![crate::layout::DeviceRect { id: "a".into(), x: 0., y: 0., w: 100., h: 100., rot: 0 }] } },
            Msg::Exit { side: Side::Right, along: 0.25 },
            Msg::Ping,
            Msg::Pong,
            Msg::Held,
            Msg::Yield { reason: YieldReason::LocalUse },
            Msg::PointerAt { x: 0.25, y: 0.75 },
            Msg::Control { state: ControlState::On },
            Msg::Control { state: ControlState::Paused },
            Msg::Control { state: ControlState::Off },
            Msg::Ask { what: Access::Control },
            Msg::Ask { what: Access::Clipboard },
            Msg::Grants { clipboard: true },
            Msg::ClipMeta { seq: 42, kind: crate::clip::ClipItemKind::Text, size: 5, ts: 1_763_000_000_000 },
            Msg::ClipAck { seq: 42 },
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_frame(&mut buf, m).await.unwrap();
        }
        let mut r = buf.as_slice();
        for m in &msgs {
            assert_eq!(read_frame::<_, Msg>(&mut r).await.unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_frame::<_, Msg>(&mut r).await.unwrap(), None);
    }

    #[test]
    fn un_saludo_sin_layout_se_entiende() {
        let m: Msg = serde_json::from_str(r#"{"t":"hello","name":"PC","os":"windows","screens":[]}"#).unwrap();
        assert!(matches!(m, Msg::Hello { layout: None, .. }));
    }

    /// Un saludo nuevo lo entiende una versión anterior (los campos que no
    /// conoce se ignoran), y uno viejo llega sin capacidades.
    #[test]
    fn el_saludo_nuevo_y_el_viejo_se_entienden() {
        let new = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: Some(Side::Left), layout_rev: 5, layout3: None };
        let json = serde_json::to_string(&new).unwrap();
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Hello { name: String, layout: Option<Side> },
        }
        let Before::Hello { name, layout } = serde_json::from_str(&json).unwrap();
        assert_eq!((name.as_str(), layout), ("PC", None));
        let old: Msg = serde_json::from_str(r#"{"t":"hello","name":"PC","os":"windows","screens":[],"layout":"left"}"#).unwrap();
        assert_eq!(old, Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: Some(Side::Left), caps: vec![], place: None, layout_rev: 0, layout3: None });
    }

    /// La capacidad de mandar imágenes por su propia corriente va en el saludo
    /// y una versión anterior la ignora (es un campo que no conoce).
    #[test]
    fn la_capacidad_de_imagenes_la_ignora_una_version_anterior() {
        assert!(caps().iter().any(|c| c == CAP_CLIP_STREAM));
        let new = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: None, layout_rev: 0, layout3: None };
        let json = serde_json::to_string(&new).unwrap();
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Hello { name: String },
        }
        let Before::Hello { name } = serde_json::from_str(&json).unwrap();
        assert_eq!(name, "PC");
    }

    /// Un saludo nuevo con `screen` lo entiende una versión vieja (ignora `caps`),
    /// y uno viejo sin `caps` se lee con `caps` vacío (sin `screen`).
    #[test]
    fn el_saludo_con_pantalla_lo_entiende_uno_viejo() {
        assert!(caps().iter().any(|c| c == CAP_SCREEN));
        let new = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: None, layout_rev: 0, layout3: None };
        let json = serde_json::to_string(&new).unwrap();
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Hello { name: String },
        }
        let Before::Hello { name } = serde_json::from_str(&json).unwrap();
        assert_eq!(name, "PC");
        let old: Msg = serde_json::from_str(r#"{"t":"hello","name":"PC","os":"windows","screens":[]}"#).unwrap();
        let Msg::Hello { caps, .. } = old else { unreachable!() };
        assert!(caps.is_empty());
        assert!(!caps.iter().any(|c| c == CAP_SCREEN));
    }

    /// Un tipo que esta versión no conoce se salta y la sesión sigue.
    #[tokio::test]
    async fn un_mensaje_desconocido_se_salta() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &serde_json::json!({"t": "algo_del_futuro", "x": 1})).await.unwrap();
        write_frame(&mut buf, &Msg::Ping).await.unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Unknown));
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::Ping)));
        assert_eq!(read_msg(&mut r).await.unwrap(), None);
    }

    #[tokio::test]
    async fn un_frame_enorme_se_rechaza() {
        let mut buf = (MAX_FRAME + 1).to_be_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        assert!(read_frame::<_, Msg>(&mut buf.as_slice()).await.is_err());
    }

    /// El saludo y el vínculo tienen su propio tope, mucho más chico.
    #[tokio::test]
    async fn un_saludo_enorme_se_rechaza() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &PairMsg::Ask { name: "x".repeat(MAX_GREETING as usize), os: Os::Windows }).await.unwrap();
        assert!(read_frame_max::<_, PairMsg>(&mut buf.as_slice(), MAX_GREETING).await.is_err());
        // Basta el largo anunciado: no alcanza a reservar nada.
        let announced = (MAX_GREETING + 1).to_be_bytes();
        assert!(read_frame_max::<_, PairMsg>(&mut announced.as_slice(), MAX_GREETING).await.is_err());
        let mut ok = Vec::new();
        write_frame(&mut ok, &PairMsg::Ask { name: "PC".into(), os: Os::Windows }).await.unwrap();
        assert!(read_frame_max::<_, PairMsg>(&mut ok.as_slice(), MAX_GREETING).await.unwrap().is_some());
    }

    /// El saludo anuncia `yield` y una versión anterior lo ignora (está en
    /// `caps`, que aquella no conoce).
    #[test]
    fn el_saludo_con_yield_lo_entiende_uno_viejo() {
        assert!(caps().iter().any(|c| c == CAP_YIELD));
        let new = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: None, layout_rev: 0, layout3: None };
        let json = serde_json::to_string(&new).unwrap();
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Hello { name: String },
        }
        let Before::Hello { name } = serde_json::from_str(&json).unwrap();
        assert_eq!(name, "PC");
    }

    /// Un `Yield` llega a una versión vieja como mensaje desconocido: se salta
    /// y la sesión sigue (el `read_msg` de aquí lo salta igual para un tipo
    /// del futuro).
    #[tokio::test]
    async fn un_yield_llega_a_uno_viejo_como_desconocido() {
        // «Viejo» mira el JSON con su propio enum, sin `yield`: no lo entiende.
        let json = serde_json::to_string(&Msg::Yield { reason: YieldReason::Busy }).unwrap();
        assert_eq!(json, r#"{"t":"yield","reason":"busy"}"#);
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Ping,
        }
        assert!(serde_json::from_str::<Before>(&json).is_err());

        // Y al revés: lo que esta versión no conoce se salta sin cortar.
        let mut buf = Vec::new();
        write_frame(&mut buf, &serde_json::json!({"t": "yield", "reason": "del_futuro"})).await.unwrap();
        write_frame(&mut buf, &Msg::Ping).await.unwrap();
        let mut r = buf.as_slice();
        // Un motivo que no existe se lee como `Other`.
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::Yield { reason: YieldReason::Other })));
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::Ping)));
    }

    #[test]
    fn un_motivo_de_yield_desconocido_es_other() {
        let m: Msg = serde_json::from_str(r#"{"t":"yield","reason":"algo_raro"}"#).unwrap();
        assert_eq!(m, Msg::Yield { reason: YieldReason::Other });
        let m: Msg = serde_json::from_str(r#"{"t":"yield","reason":"local_use"}"#).unwrap();
        assert_eq!(m, Msg::Yield { reason: YieldReason::LocalUse });
    }

    /// El control de pantalla ajena va y vuelve por serde, con el nombre que
    /// espera la versión anterior (que no lo conoce y lo salta como mensaje
    /// desconocido).
    #[test]
    fn el_control_de_pantalla_va_y_vuelve_por_serde() {
        assert!(caps().iter().any(|c| c == CAP_SCREEN_CONTROL));
        let pointer = Msg::PointerAt { x: 0.25, y: 0.75 };
        assert_eq!(serde_json::to_string(&pointer).unwrap(), r#"{"t":"pointer_at","x":0.25,"y":0.75}"#);
        let m: Msg = serde_json::from_str(r#"{"t":"pointer_at","x":0.25,"y":0.75}"#).unwrap();
        assert_eq!(m, pointer);
        for state in [ControlState::Off, ControlState::On, ControlState::Paused] {
            let msg = Msg::Control { state };
            let json = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<Msg>(&json).unwrap(), msg);
        }
        assert_eq!(serde_json::to_string(&Msg::Control { state: ControlState::On }).unwrap(), r#"{"t":"control","state":"on"}"#);
    }

    #[test]
    fn un_estado_de_control_desconocido_es_other() {
        let m: Msg = serde_json::from_str(r#"{"t":"control","state":"del_futuro"}"#).unwrap();
        assert_eq!(m, Msg::Control { state: ControlState::Other });
        let m: Msg = serde_json::from_str(r#"{"t":"control","state":"paused"}"#).unwrap();
        assert_eq!(m, Msg::Control { state: ControlState::Paused });
    }

    /// Un saludo viejo, sin la capacidad de controlar pantallas, se sigue
    /// leyendo con `caps` vacío (y por lo tanto sin `screen_control`).
    #[test]
    fn el_saludo_viejo_sin_control_de_pantalla_se_lee_igual() {
        let old: Msg = serde_json::from_str(r#"{"t":"hello","name":"PC","os":"windows","screens":[]}"#).unwrap();
        let Msg::Hello { caps, .. } = old else { unreachable!() };
        assert!(caps.is_empty());
        assert!(!caps.iter().any(|c| c == CAP_SCREEN_CONTROL));
    }

    /// El aviso de cercanía va y vuelve por serde con el JSON esperado, va
    /// anunciado en el saludo, y una versión anterior lo recibe como mensaje
    /// desconocido (se salta sin cortar la sesión).
    #[tokio::test]
    async fn el_approach_va_y_vuelve_y_uno_viejo_lo_salta() {
        assert!(caps().iter().any(|c| c == CAP_APPROACH));
        let msg = Msg::Approach { side: Side::Left, along: 0.25, near: 0.5 };
        assert_eq!(serde_json::to_string(&msg).unwrap(), r#"{"t":"approach","side":"left","along":0.25,"near":0.5}"#);
        let m: Msg = serde_json::from_str(r#"{"t":"approach","side":"left","along":0.25,"near":0.5}"#).unwrap();
        assert_eq!(m, msg);
        assert_eq!(serde_json::to_string(&Msg::Approach { side: Side::Right, along: 1.0, near: 0.0 }).unwrap(), r#"{"t":"approach","side":"right","along":1.0,"near":0.0}"#);

        // «Viejo» mira el JSON con su propio enum, sin `approach`: no lo entiende.
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Ping,
        }
        assert!(serde_json::from_str::<Before>(&serde_json::to_string(&msg).unwrap()).is_err());

        // Y al revés: lo que esta versión no conoce se salta sin cortar.
        let mut buf = Vec::new();
        write_frame(&mut buf, &serde_json::json!({"t": "approach", "side": "left", "along": 0.25, "near": 0.5, "del_futuro": 1})).await.unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(msg)));
    }

    /// `layout3` va en el saludo y una versión anterior lo ignora (es un
    /// campo que no conoce); uno viejo llega sin él. `Exit` y `Layout3` van
    /// y vuelven por serde con el JSON esperado.
    #[tokio::test]
    async fn el_layout3_y_el_exit_van_y_vuelven_y_uno_viejo_los_salta() {
        assert!(caps().iter().any(|c| c == CAP_LAYOUT3));
        let doc = Layout3 { rev: 9, devices: vec![crate::layout::DeviceRect { id: "a".into(), x: 0., y: 0., w: 100., h: 50., rot: 90 }] };
        let new = Msg::Hello { name: "PC".into(), os: Os::Windows, screens: vec![], layout: None, caps: caps(), place: None, layout_rev: 0, layout3: Some(doc.clone()) };
        let json = serde_json::to_string(&new).unwrap();
        assert!(json.contains(r#""layout3":{"rev":9"#), "{json}");
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Hello { name: String },
        }
        let Before::Hello { name } = serde_json::from_str(&json).unwrap();
        assert_eq!(name, "PC");
        let old: Msg = serde_json::from_str(r#"{"t":"hello","name":"PC","os":"windows","screens":[]}"#).unwrap();
        assert!(matches!(old, Msg::Hello { layout3: None, .. }));

        let exit = Msg::Exit { side: Side::Right, along: 0.25 };
        assert_eq!(serde_json::to_string(&exit).unwrap(), r#"{"t":"exit","side":"right","along":0.25}"#);
        assert_eq!(serde_json::from_str::<Msg>(r#"{"t":"exit","side":"right","along":0.25}"#).unwrap(), exit);
        let layout3 = Msg::Layout3 { doc };
        assert_eq!(serde_json::from_str::<Msg>(&serde_json::to_string(&layout3).unwrap()).unwrap(), layout3);

        // «Viejo» mira el JSON con su propio enum, sin `exit` ni `layout3`: no lo entiende.
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum BeforeMsgs {
            Ping,
        }
        assert!(serde_json::from_str::<BeforeMsgs>(&serde_json::to_string(&exit).unwrap()).is_err());
        assert!(serde_json::from_str::<BeforeMsgs>(&serde_json::to_string(&layout3).unwrap()).is_err());
    }

    /// El protocolo de archivos `xfer2` va anunciado en el saludo.
    #[test]
    fn el_saludo_anuncia_xfer2() {
        assert!(caps().iter().any(|c| c == CAP_XFER2));
    }

    /// `clip2` va en el saludo, `ClipMeta`/`ClipAck` van y vuelven por serde
    /// con el JSON esperado, un tipo de copia del futuro se lee como `Other`
    /// y una versión anterior salta estos mensajes sin cortar la sesión.
    #[tokio::test]
    async fn el_clip2_va_y_vuelve_y_uno_viejo_lo_salta() {
        use crate::clip::ClipItemKind;

        assert!(caps().iter().any(|c| c == CAP_CLIP2));
        let meta = Msg::ClipMeta { seq: 42, kind: ClipItemKind::Files, size: 1234, ts: 1_763_000_000_000 };
        assert_eq!(serde_json::to_string(&meta).unwrap(), r#"{"t":"clip_meta","seq":42,"kind":"files","size":1234,"ts":1763000000000}"#);
        assert_eq!(serde_json::from_str::<Msg>(r#"{"t":"clip_meta","seq":42,"kind":"files","size":1234,"ts":1763000000000}"#).unwrap(), meta);
        let ack = Msg::ClipAck { seq: 42 };
        assert_eq!(serde_json::to_string(&ack).unwrap(), r#"{"t":"clip_ack","seq":42}"#);
        assert_eq!(serde_json::from_str::<Msg>(r#"{"t":"clip_ack","seq":42}"#).unwrap(), ack);
        // Un tipo de copia que esta versión no conoce se lee como `Other`.
        let m: Msg = serde_json::from_str(r#"{"t":"clip_meta","seq":1,"kind":"del_futuro","size":0,"ts":0}"#).unwrap();
        assert_eq!(m, Msg::ClipMeta { seq: 1, kind: ClipItemKind::Other, size: 0, ts: 0 });

        // «Viejo» mira el JSON con su propio enum, sin `clip_meta` ni
        // `clip_ack`: no los entiende y los salta (`read_msg` lo hace igual
        // para lo que esta versión no conoce).
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "snake_case")]
        enum Before {
            Ping,
        }
        assert!(serde_json::from_str::<Before>(&serde_json::to_string(&meta).unwrap()).is_err());
        assert!(serde_json::from_str::<Before>(&serde_json::to_string(&ack).unwrap()).is_err());

        let mut buf = Vec::new();
        write_frame(&mut buf, &serde_json::json!({"t": "clip_meta", "seq": 1, "kind": "text", "size": 2, "ts": 3})).await.unwrap();
        write_frame(&mut buf, &serde_json::json!({"t": "clip_ack", "seq": 1})).await.unwrap();
        write_frame(&mut buf, &Msg::Ping).await.unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::ClipMeta { seq: 1, kind: ClipItemKind::Text, size: 2, ts: 3 })));
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::ClipAck { seq: 1 })));
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Incoming::Msg(Msg::Ping)));
        assert_eq!(read_msg(&mut r).await.unwrap(), None);
    }

    #[test]
    fn el_nombre_del_otro_se_limpia_y_se_corta() {
        assert_eq!(clean_name("  Mac de Chris \n"), "Mac de Chris");
        assert_eq!(clean_name("PC\u{0}\u{1b}[31m\r\nde\tAna"), "PC[31mdeAna");
        // Sin los que dan vuelta el texto.
        assert_eq!(clean_name("PC\u{202e}gnp.exe"), "PCgnp.exe");
        // Por caracteres, no por bytes.
        assert_eq!(clean_name(&"ñ".repeat(500)), "ñ".repeat(MAX_NAME));
        assert_eq!(clean_name("\u{7}\n  "), "(sin nombre)");
    }
}
