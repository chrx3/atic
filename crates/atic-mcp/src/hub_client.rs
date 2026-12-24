//! Cliente HTTP del hub: lee `hub.json` en cada llamada y pega con token.
//!
//! Se lee en cada `tools/call` y no al arrancar porque Atic puede cerrarse y
//! abrirse entre turno y turno; el `health` de 1 s cubre el pid muerto.
//!
//! Hay dos tokens. El de `hub.json` lo lee cualquiera: con él se pide como
//! alguien de fuera de Atic Code. Una conversación de Atic Code trae además el
//! suyo en `ATIC_HUB_TOKEN`: con ese, el hub sabe qué conversación pide (quién
//! es el padre, a qué profundidad está) sin fiarse de lo que diga el pedido.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use directories::ProjectDirs;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::payload::HubError;

/// Sin Atic Code no hay quién apruebe permisos.
pub const HUB_MISSING: &str = "Atic Code no está abierto: ábrelo para delegar (sin Atic no hay quién apruebe los permisos del otro agente).";

/// El hub de esta conversación no contesta y el de la otra copia de Atic no la conoce: repetir
/// el pedido con el token de su `hub.json` dejaría subagentes sueltos allá.
pub const HUB_AJENO: &str = "El Atic de esta conversación no está abierto, y la otra copia de Atic que sí lo está no la conoce. No mandé el pedido, para no crear subagentes sueltos allá: vuelve a abrir el Atic de esta conversación y repite la llamada.";

/// Aviso que lleva el resultado cuando el pedido salió con el token de
/// `hub.json` porque el hub ya no conocía el de la conversación (Atic se
/// reinició): se pidió como alguien de fuera.
pub const AVISO_CONEXION: &str = "Tu conversación perdió la conexión con Atic Code (se reinició): esta llamada se hizo como externa. Un subagente nuevo no cuelga de esta conversación, se abre como conversación suelta en el proyecto activo y su resultado no te despierta. Abre una conversación nueva para delegar normal.";

#[derive(Debug, Clone)]
pub struct Hub {
    base: String,
    token: String,
    /// El token de `hub.json`, cuando `token` es el de la conversación: el
    /// respaldo si el hub ya no conoce ese (Atic se reinició).
    compartido: Option<String>,
    /// Se pone en `true` si un pedido se repitió con el respaldo: desde
    /// entonces, todo sale como alguien de fuera.
    respaldo_usado: Arc<AtomicBool>,
    /// Es el hub de la otra compilación, porque el propio no contestó: a una conversación que
    /// no conoce no se le repite el pedido como alguien de fuera.
    de_la_otra: bool,
    cliente: reqwest::Client,
}

/// Con qué token se pide y cuál queda de respaldo: el de la conversación
/// (`ATIC_HUB_TOKEN`) primero, si viene; si no, el de `hub.json` a secas.
fn elegir_tokens(de_sesion: Option<String>, de_hub_json: String) -> (String, Option<String>) {
    match de_sesion.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
        Some(sesion) if sesion != de_hub_json => (sesion, Some(de_hub_json)),
        _ => (de_hub_json, None),
    }
}

/// Lo que el hub retiene un turno pedido con el token de `hub.json` (de fuera de una
/// conversación): espera al hijo hasta su `waitS` por defecto y le suma su margen
/// (`WAIT_DEFAULT` + `WAIT_MARGIN` en `apps/atic/src/code/hub.rs`). Sin una
/// conversación a la que despertar, el resultado tiene que volver en la respuesta.
const RETENCION_EXTERNA_S: u64 = 600 + 30;
/// Lo que se espera de más a que llegue la respuesta, sobre lo que el hub retiene.
const MARGEN_S: u64 = 15;
/// Un turno que no espera, pedido por una conversación: el hub contesta al lanzarlo.
const LANZAR_S: u64 = 30;

/// Cuánto esperar la respuesta de `delegate` o `prompt`. Con `espera_s` (modo
/// `wait`), lo pedido; sin él, un pedido de la conversación (`externo` falso) solo
/// lanza el turno, pero uno de fuera queda esperando al hijo en el hub: cortarlo a
/// los 30 s dejaba al subagente creado y al modelo con «error sending request».
fn limite_turno(espera_s: Option<u64>, externo: bool) -> u64 {
    match espera_s {
        Some(espera) => espera.saturating_add(MARGEN_S),
        None if externo => RETENCION_EXTERNA_S + MARGEN_S,
        None => LANZAR_S,
    }
}

#[derive(Debug)]
pub enum HubFallo {
    /// Atic cerrado o inalcanzable: se contesta con el copy, no con un stack.
    Ausente,
    /// El hub contestó `{ "error": … }`: se propaga tal cual al modelo.
    Error(HubError),
    /// Solo contesta el hub de la otra copia de Atic, que no conoce esta conversación.
    OtroAtic,
    /// Red rota a mitad de llamada.
    Red(String),
}

impl HubFallo {
    pub fn mensaje(&self) -> String {
        match self {
            HubFallo::Ausente => HUB_MISSING.to_string(),
            HubFallo::OtroAtic => HUB_AJENO.to_string(),
            // Con Atic Code cerrado el hub de la pill contesta `code_closed` en
            // las rutas de delegación: el modelo tiene que leer el mismo copy.
            HubFallo::Error(e) if e.code == "code_closed" => HUB_MISSING.to_string(),
            HubFallo::Error(e) => {
                // El agente necesita el código y `data` para resolver casos
                // como `ambiguous_session` sin tener que adivinar qué pasó.
                // Un `bad_request` ya lo dice todo en el mensaje: sus datos
                // solo lo repetirían en JSON, así que no se agregan.
                let mut texto = format!("Atic respondió con un error ({}): {}", e.code, e.message);
                if let Some(data) = e.data.as_ref().filter(|_| e.code != "bad_request") {
                    texto.push_str(&format!("\nDatos: {data}"));
                }
                texto
            }
            HubFallo::Red(m) => format!("No se pudo hablar con Atic: {m}."),
        }
    }
}

/// El hub de la otra compilación, al lado, que se prueba si el de `ruta` no está o no contesta.
/// Sin `ATIC_HUB_JSON`, de la publicada a la de desarrollo (un cliente de fuera con solo esa
/// abierta). Con él, solo desde el `hub-dev.json` que pone la de desarrollo (si la conversación
/// siguió viva en la publicada, que compartía el proceso del agente): otros nombres no tienen
/// respaldo.
fn hub_de_al_lado(ruta: &std::path::Path, por_entorno: bool) -> Option<std::path::PathBuf> {
    let otro = match ruta.file_name()?.to_str()? {
        "hub-dev.json" => "hub.json",
        "hub.json" if !por_entorno => "hub-dev.json",
        _ => return None,
    };
    Some(ruta.with_file_name(otro))
}

/// Ruta de `hub.json` y si la puso `ATIC_HUB_JSON` (Atic Code de desarrollo, o los tests con
/// uno de mentira); sin él, la de siempre.
fn hub_json_path() -> Option<(std::path::PathBuf, bool)> {
    if let Some(var) = std::env::var_os("ATIC_HUB_JSON") {
        let p = std::path::PathBuf::from(var);
        if !p.as_os_str().is_empty() {
            return Some((p, true));
        }
    }
    ProjectDirs::from("com", "ciat", "atic").map(|d| (d.data_dir().join("hub.json"), false))
}

/// Cliente HTTP compartido por todas las llamadas.
///
/// Uno por proceso y no uno por `tools/call`: `reqwest::Client` es un pool de
/// conexiones, y armarlo de nuevo en cada request tiraba el pool a la basura
/// (además de que cada `locate()` hacía su propio cliente para el health).
fn cliente() -> &'static reqwest::Client {
    static CLIENTE: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENTE.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Localiza al hub y comprueba que respira (`GET /v1/health`, 1 s).
pub async fn locate() -> Result<Hub, HubFallo> {
    let (ruta, por_entorno) = hub_json_path().ok_or(HubFallo::Ausente)?;
    ubicar(&ruta, por_entorno, std::env::var("ATIC_HUB_TOKEN").ok()).await
}

/// `locate` con lo del entorno ya leído.
async fn ubicar(ruta: &std::path::Path, por_entorno: bool, de_sesion: Option<String>) -> Result<Hub, HubFallo> {
    let hub = localizar(ruta, de_sesion.clone()).await;
    match hub_de_al_lado(ruta, por_entorno) {
        Some(otra) if hub.is_err() => localizar(&otra, de_sesion).await.map(|hub| Hub { de_la_otra: true, ..hub }),
        _ => hub,
    }
}

async fn localizar(ruta: &std::path::Path, de_sesion: Option<String>) -> Result<Hub, HubFallo> {
    let texto = std::fs::read_to_string(ruta).map_err(|_| HubFallo::Ausente)?;
    let json: serde_json::Value = serde_json::from_str(&texto).map_err(|_| HubFallo::Ausente)?;
    let port = json
        .get("port")
        .and_then(|p| p.as_u64())
        .ok_or(HubFallo::Ausente)?;
    let token = json
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or(HubFallo::Ausente)?
        .to_string();
    let resp = cliente()
        .get(format!("http://127.0.0.1:{port}/v1/health"))
        .header("Authorization", format!("Bearer {token}"))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .map_err(|_| HubFallo::Ausente)?;
    if !resp.status().is_success() {
        return Err(HubFallo::Ausente);
    }
    let (token, compartido) = elegir_tokens(de_sesion, token);
    Ok(Hub {
        base: format!("http://127.0.0.1:{port}"),
        token,
        compartido,
        respaldo_usado: Arc::new(AtomicBool::new(false)),
        de_la_otra: false,
        cliente: cliente().clone(),
    })
}

impl Hub {
    /// Manda el pedido que arma `armar` con el token de la conversación. Si el
    /// hub ya no lo conoce (Atic se reinició y la conversación siguió viva),
    /// lo repite con el de `hub.json`: se pide como alguien de fuera, que es
    /// menos (sin despertar al padre) pero no deja a la conversación sin delegar.
    /// Salvo que este sea el hub de la otra compilación: ahí es un error.
    ///
    /// `armar` recibe el token y si con él se pide como alguien de fuera (el de
    /// `hub.json`): el hub trata distinto esos pedidos y los plazos tienen que calzar.
    async fn enviar(
        &self,
        armar: impl Fn(&str, bool) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, HubFallo> {
        let resp = armar(&self.token, self.compartido.is_none())
            .send()
            .await
            .map_err(|e| HubFallo::Red(e.to_string()))?;
        match &self.compartido {
            Some(_) if self.de_la_otra && resp.status() == reqwest::StatusCode::UNAUTHORIZED => Err(HubFallo::OtroAtic),
            Some(compartido) if resp.status() == reqwest::StatusCode::UNAUTHORIZED => {
                self.respaldo_usado.store(true, Ordering::Relaxed);
                armar(compartido, true)
                    .send()
                    .await
                    .map_err(|e| HubFallo::Red(e.to_string()))
            }
            _ => Ok(resp),
        }
    }

    /// ¿Algún pedido ya se repitió con el token de `hub.json`? Desde entonces,
    /// el hub trata a esta conversación como alguien de fuera.
    pub fn respaldo_usado(&self) -> bool {
        self.respaldo_usado.load(Ordering::Relaxed)
    }

    /// El aviso para el resultado, si se perdió la conexión con Atic Code.
    pub fn aviso(&self) -> Option<&'static str> {
        self.respaldo_usado().then_some(AVISO_CONEXION)
    }

    async fn get<R: DeserializeOwned>(&self, ruta: &str) -> Result<R, HubFallo> {
        let resp = self
            .enviar(|token, _| {
                self.cliente
                    .get(format!("{}{ruta}", self.base))
                    .header("Authorization", format!("Bearer {token}"))
            })
            .await?;
        self.leer(resp).await
    }

    async fn post<B: Serialize, R: DeserializeOwned>(
        &self,
        ruta: &str,
        cuerpo: &B,
        espera_s: u64,
    ) -> Result<R, HubFallo> {
        self.post_con_timeout(ruta, cuerpo, espera_s.saturating_add(15)).await
    }

    async fn post_con_timeout<B: Serialize, R: DeserializeOwned>(
        &self,
        ruta: &str,
        cuerpo: &B,
        timeout_s: u64,
    ) -> Result<R, HubFallo> {
        self.post_segun(ruta, cuerpo, |_| timeout_s).await
    }

    /// Un turno (`delegate`, `prompt`): el plazo depende de con qué token salga.
    async fn post_turno<B: Serialize, R: DeserializeOwned>(
        &self,
        ruta: &str,
        cuerpo: &B,
        espera_s: Option<u64>,
    ) -> Result<R, HubFallo> {
        self.post_segun(ruta, cuerpo, |externo| limite_turno(espera_s, externo)).await
    }

    async fn post_segun<B: Serialize, R: DeserializeOwned>(
        &self,
        ruta: &str,
        cuerpo: &B,
        timeout_s: impl Fn(bool) -> u64,
    ) -> Result<R, HubFallo> {
        let resp = self
            .enviar(|token, externo| {
                self.cliente
                    .post(format!("{}{ruta}", self.base))
                    .header("Authorization", format!("Bearer {token}"))
                    .timeout(Duration::from_secs(timeout_s(externo)))
                    .json(cuerpo)
            })
            .await?;
        self.leer(resp).await
    }

    async fn leer<R: DeserializeOwned>(&self, resp: reqwest::Response) -> Result<R, HubFallo> {
        let codigo = resp.status();
        if codigo.is_success() {
            resp.json::<R>()
                .await
                .map_err(|e| HubFallo::Red(e.to_string()))
        } else {
            let envuelto: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            match envuelto
                .get("error")
                .and_then(|e| serde_json::from_value::<HubError>(e.clone()).ok())
            {
                Some(e) => Err(HubFallo::Error(e)),
                None => Err(HubFallo::Red(format!("HTTP {codigo}"))),
            }
        }
    }

    pub async fn agents(&self) -> Result<crate::payload::AgentList, HubFallo> {
        self.get("/v1/agents").await
    }

    pub async fn models(&self, backend: &str) -> Result<serde_json::Value, HubFallo> {
        self.get(&format!("/v1/models?backend={backend}")).await
    }

    pub async fn sessions(
        &self,
        backend: Option<&str>,
    ) -> Result<crate::payload::SessionList, HubFallo> {
        let ruta = match backend {
            Some(b) => format!("/v1/sessions?backend={b}"),
            None => "/v1/sessions".to_string(),
        };
        self.get(&ruta).await
    }

    pub async fn spawn(
        &self,
        cuerpo: &crate::payload::SpawnRequest,
    ) -> Result<crate::payload::SessionOnly, HubFallo> {
        self.post("/v1/spawn", cuerpo, 30).await
    }

    pub async fn prompt(
        &self,
        cuerpo: &crate::payload::PromptRequest,
        espera_s: u64,
    ) -> Result<crate::payload::Outcome, HubFallo> {
        let espera = (cuerpo.mode.as_deref() == Some("wait")).then_some(espera_s);
        self.post_turno("/v1/prompt", cuerpo, espera).await
    }

    pub async fn rename(
        &self,
        cuerpo: &crate::payload::RenameRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/rename", cuerpo, 30).await
    }

    pub async fn delegate(
        &self,
        cuerpo: &crate::payload::DelegateRequest,
        espera_s: u64,
    ) -> Result<crate::payload::Outcome, HubFallo> {
        let espera = (cuerpo.mode.as_deref() == Some("wait")).then_some(espera_s);
        self.post_turno("/v1/delegate", cuerpo, espera).await
    }

    pub async fn wait(
        &self,
        cuerpo: &crate::payload::WaitRequest,
        espera_s: u64,
    ) -> Result<crate::payload::Outcome, HubFallo> {
        self.post("/v1/wait", cuerpo, espera_s).await
    }

    pub async fn check(
        &self,
        cuerpo: &crate::payload::CheckRequest,
        espera_s: u64,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/check", cuerpo, espera_s).await
    }

    pub async fn read(
        &self,
        cuerpo: &crate::payload::ReadRequest,
    ) -> Result<crate::payload::ReadChunk, HubFallo> {
        self.post("/v1/read", cuerpo, 30).await
    }

    pub async fn cancel(
        &self,
        cuerpo: &crate::payload::CancelRequest,
    ) -> Result<crate::payload::Cancelling, HubFallo> {
        self.post("/v1/cancel", cuerpo, 30).await
    }

    pub async fn permission(
        &self,
        cuerpo: &crate::payload::PermissionRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/permission", cuerpo, 30).await
    }

    pub async fn close(
        &self,
        cuerpo: &crate::payload::CloseRequest,
    ) -> Result<crate::payload::Closed, HubFallo> {
        self.post("/v1/close", cuerpo, 30).await
    }

    /// Worktrees de mis hijos: JSON libre que se devuelve tal cual al modelo.
    pub async fn worktrees(
        &self,
        cuerpo: &crate::payload::WorktreesRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/worktrees", cuerpo, 30).await
    }

    /// Fusiona ramas de hijos en la integración: idem, tal cual al modelo.
    pub async fn integrate(
        &self,
        cuerpo: &crate::payload::IntegrateRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/integrate", cuerpo, 30).await
    }

    /// Cómo va mi integración: idem, tal cual al modelo.
    pub async fn integration_status(
        &self,
        cuerpo: &crate::payload::IntegrationStatusRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/integration", cuerpo, 30).await
    }

    /// Saca hijos de la integración: idem, tal cual al modelo.
    pub async fn discard(
        &self,
        cuerpo: &crate::payload::DiscardRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/discard", cuerpo, 30).await
    }

    /// Pide la revisión independiente de la rama de un hijo.
    pub async fn review(
        &self,
        cuerpo: &crate::payload::ReviewRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/review", cuerpo, 30).await
    }

    /// `atic_app`: la copia de la app del proyecto y sus capturas.
    pub async fn app(
        &self,
        cuerpo: &crate::app::PedidoApp,
        espera_s: u64,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/app", cuerpo, espera_s).await
    }

    /// Anota algo «Por probar» para la persona.
    pub async fn request_test(
        &self,
        cuerpo: &crate::payload::TestRequest,
    ) -> Result<serde_json::Value, HubFallo> {
        self.post("/v1/request-test", cuerpo, 30).await
    }

    /// Catálogo de acciones de Atic, filtrado por dominio y texto.
    pub async fn actions(
        &self,
        domain: Option<&str>,
        q: Option<&str>,
    ) -> Result<serde_json::Value, HubFallo> {
        let resp = self
            .enviar(|token, _| {
                let mut pedido = self
                    .cliente
                    .get(format!("{}/v1/actions", self.base))
                    .header("Authorization", format!("Bearer {token}"));
                let mut filtros: Vec<(&str, &str)> = Vec::new();
                if let Some(dominio) = domain.map(str::trim).filter(|d| !d.is_empty()) {
                    filtros.push(("domain", dominio));
                }
                if let Some(texto) = q.map(str::trim).filter(|t| !t.is_empty()) {
                    filtros.push(("q", texto));
                }
                if !filtros.is_empty() {
                    pedido = pedido.query(&filtros);
                }
                pedido
            })
            .await?;
        self.leer(resp).await
    }

    /// Ejecuta una acción por id con su entrada.
    pub async fn run_action(
        &self,
        id: &str,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, HubFallo> {
        let cuerpo = serde_json::json!({ "id": id, "input": input });
        self.post("/v1/actions/run", &cuerpo, 60).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_plazo_de_un_turno_calza_con_lo_que_el_hub_lo_retiene() {
        // La conversación lanza y sigue: el hub contesta al tiro.
        assert_eq!(limite_turno(None, false), LANZAR_S);
        // De fuera (sin token propio, o tras un 401), el hub espera al hijo: el
        // cliente no puede cortar antes, o el subagente queda creado y el modelo
        // recibe «error sending request».
        assert!(limite_turno(None, true) > RETENCION_EXTERNA_S);
        // Con `wait`, lo pedido más el margen, sea quien sea.
        assert_eq!(limite_turno(Some(120), false), 135);
        assert_eq!(limite_turno(Some(120), true), 135);
    }

    #[test]
    fn el_token_de_la_conversacion_va_primero_y_el_de_hub_json_de_respaldo() {
        assert_eq!(
            elegir_tokens(Some("de-sesion".into()), "compartido".into()),
            ("de-sesion".to_string(), Some("compartido".to_string()))
        );
        // Fuera de Atic Code no hay token de conversación: va el de `hub.json`, sin respaldo.
        assert_eq!(elegir_tokens(None, "compartido".into()), ("compartido".to_string(), None));
        assert_eq!(elegir_tokens(Some("  ".into()), "compartido".into()), ("compartido".to_string(), None));
        assert_eq!(elegir_tokens(Some("compartido".into()), "compartido".into()), ("compartido".to_string(), None));
    }

    #[test]
    fn el_respaldo_va_en_los_dos_sentidos_y_los_de_mentira_no_tienen() {
        let dir = std::path::Path::new("datos");
        let (publicada, desarrollo) = (dir.join("hub.json"), dir.join("hub-dev.json"));
        assert_eq!(hub_de_al_lado(&publicada, false), Some(desarrollo.clone()));
        assert_eq!(hub_de_al_lado(&desarrollo, true), Some(publicada.clone()));
        // Nombrado por `ATIC_HUB_JSON`, solo el de desarrollo tiene respaldo.
        assert_eq!(hub_de_al_lado(&publicada, true), None);
        assert_eq!(hub_de_al_lado(&dir.join("falso.json"), true), None);
    }

    /// Un hub de mentira en `ruta` que solo acepta los tokens de `validos` y avisa con cuál
    /// llegó cada pedido que no es el `health`.
    fn hub_falso(ruta: &std::path::Path, validos: &'static [&'static str]) -> std::sync::mpsc::Receiver<String> {
        use std::io::{BufRead, BufReader, Write};
        let (envio, pedidos) = std::sync::mpsc::channel();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(ruta, format!(r#"{{"port":{port},"token":"compartido","pid":1}}"#)).unwrap();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let lineas: Vec<String> = BufReader::new(&conn).lines().map_while(Result::ok).take_while(|linea| !linea.is_empty()).collect();
                let token = lineas.iter().find_map(|linea| linea.split_once("Bearer ")).map(|(_, token)| token.to_string()).unwrap_or_default();
                if !lineas.first().is_some_and(|linea| linea.contains("/v1/health")) {
                    let _ = envio.send(token.clone());
                }
                let codigo = if validos.contains(&token.as_str()) { 200 } else { 401 };
                let _ = (&conn).write_all(format!("HTTP/1.1 {codigo} X\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes());
            }
        });
        pedidos
    }

    fn carpeta(nombre: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("atic-mcp-al-lado-{}-{nombre}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn catalogo(hub: &Hub) -> Result<serde_json::Value, HubFallo> {
        hub.actions(None, None).await
    }

    #[tokio::test]
    async fn con_solo_la_otra_abierta_el_de_fuera_la_encuentra_y_la_conversacion_ajena_no_sale_suelta() {
        // De la publicada a la de desarrollo (sin `ATIC_HUB_JSON`) y al revés (con él).
        for (nombre, propio, otro, por_entorno) in [("publicada", "hub.json", "hub-dev.json", false), ("desarrollo", "hub-dev.json", "hub.json", true)] {
            let dir = carpeta(nombre);
            let pedidos = hub_falso(&dir.join(otro), &["compartido", "conocida"]);
            // Un cliente de fuera, sin token de conversación.
            let hub = ubicar(&dir.join(propio), por_entorno, None).await.expect("el de al lado respira");
            catalogo(&hub).await.expect("de fuera");
            // Una conversación que ese hub sí conoce.
            let hub = ubicar(&dir.join(propio), por_entorno, Some("conocida".into())).await.expect("respira");
            catalogo(&hub).await.expect("conocida");
            assert_eq!(pedidos.try_iter().collect::<Vec<_>>(), ["compartido", "conocida"]);
            // Una que no conoce: error claro y ni un pedido con el token compartido.
            let hub = ubicar(&dir.join(propio), por_entorno, Some("ajena".into())).await.expect("respira");
            assert!(matches!(catalogo(&hub).await, Err(HubFallo::OtroAtic)));
            assert!(!hub.respaldo_usado());
            assert_eq!(pedidos.try_iter().collect::<Vec<_>>(), ["ajena"]);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn un_hub_que_no_contesta_cede_al_de_al_lado_salvo_que_lo_nombre_el_entorno() {
        let dir = carpeta("muerto");
        // Quedó el archivo de una app que ya no está: su puerto no contesta.
        let puerto = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(dir.join("hub.json"), format!(r#"{{"port":{puerto},"token":"viejo","pid":1}}"#)).unwrap();
        let _pedidos = hub_falso(&dir.join("hub-dev.json"), &["compartido"]);
        assert!(ubicar(&dir.join("hub.json"), false, None).await.is_ok());
        assert!(matches!(ubicar(&dir.join("hub.json"), true, None).await, Err(HubFallo::Ausente)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn un_bad_request_se_lee_como_frase_sin_el_json_repetido() {
        let fallo = HubFallo::Error(HubError {
            code: "bad_request".into(),
            message: "la carpeta «/tmp/x» está fuera del proyecto.".into(),
            data: Some(serde_json::json!({"cwd": "/tmp/x", "allowed": ["/proyecto"]})),
        });
        assert_eq!(fallo.mensaje(), "Atic respondió con un error (bad_request): la carpeta «/tmp/x» está fuera del proyecto.");
    }

    #[test]
    fn error_del_hub_conserva_codigo_y_datos() {
        let fallo = HubFallo::Error(HubError {
            code: "ambiguous_session".into(),
            message: "Hay dos sesiones con ese nombre.".into(),
            data: Some(serde_json::json!({"sessions": ["s1", "s2"]})),
        });
        let texto = fallo.mensaje();
        assert!(texto.contains("ambiguous_session"));
        assert!(texto.contains("Hay dos sesiones con ese nombre."));
        assert!(texto.contains("s1"));
        assert!(texto.contains("s2"));
    }
}
