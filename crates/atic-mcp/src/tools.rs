//! Herramientas del servidor `atic`: proxy delgado al hub.
//!
//! Cada tool: localiza al hub (si Atic está cerrado, el copy de `hub_missing`,
//! no un stack), arma el pedido con padre/profundidad/raíz/host desde el env y
//! los args y devuelve el `Outcome` como JSON. Quién pide lo decide el hub por
//! el token (`hub_client`): el padre y la profundidad que van en el pedido solo
//! le sirven para quien pide desde fuera de Atic Code. Solo en modo de espera usa el
//! presupuesto del host y manda progreso cada 5 s. Los errores van como `CallToolResult`
//! con `isError`: el modelo lee mejor eso que un error JSON-RPC.

use std::time::Duration;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ProgressNotificationParam, ProgressToken};
use rmcp::schemars;
use rmcp::{tool, tool_router, ErrorData as McpError};
use rmcp::{Peer, RoleServer};
use serde::Deserialize;

use crate::budget::wait_budget;
use crate::hub_client::{self, Hub, HubFallo};
use crate::payload;

/// De dónde viene el pedido: `ATIC_SESSION` si Atic lo arrancó, o un id
/// externo con el pid del sidecar si el padre es la app original.
fn padre(host: Option<&str>) -> String {
    if let Ok(sesion) = std::env::var("ATIC_SESSION") {
        if !sesion.trim().is_empty() {
            return sesion;
        }
    }
    format!(
        "external:{}:{}",
        host.unwrap_or("unknown"),
        std::process::id()
    )
}

fn profundidad() -> u8 {
    std::env::var("ATIC_DELEGATE_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn raiz() -> Option<String> {
    std::env::var("ATIC_ROOT")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// Presupuesto ya recortado al host para este `tools/call`.
fn presupuesto(ctx_host: Option<&str>, flag: Option<u64>, cliente: Option<String>) -> u64 {
    wait_budget(ctx_host, flag, cliente.as_deref())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModoServidor {
    Completo,
    Editor,
    Delegate,
}

#[derive(Clone)]
pub struct AticServer {
    host: Option<String>,
    wait_flag: Option<u64>,
    modo: ModoServidor,
}

impl AticServer {
    pub fn new(host: Option<String>, wait_flag: Option<u64>) -> Self {
        Self {
            host,
            wait_flag,
            modo: ModoServidor::Completo,
        }
    }

    /// Servidor que ofrece solo las herramientas del editor (`--editor`).
    pub fn solo_editor() -> Self {
        Self {
            host: None,
            wait_flag: None,
            modo: ModoServidor::Editor,
        }
    }

    pub fn con_modo(host: Option<String>, wait_flag: Option<u64>, modo: ModoServidor) -> Self {
        Self { host, wait_flag, modo }
    }

    /// Limita tanto el listado como las llamadas al modo elegido al arrancar.
    fn rutas(&self) -> ToolRouter<AticServer> {
        match self.modo {
            ModoServidor::Completo => {
                AticServer::tool_router()
                    + AticServer::actions_router()
                    + AticServer::phone_router()
                    + AticServer::editor_router()
                    + AticServer::app_router()
            }
            ModoServidor::Editor => AticServer::editor_router(),
            ModoServidor::Delegate => AticServer::tool_router() + AticServer::actions_router() + AticServer::app_router(),
        }
    }

    /// Lo que se publica en `tools/list`, con esquemas que acepta cualquier proveedor.
    fn listado(&self) -> Vec<rmcp::model::Tool> {
        self.rutas().list_all().into_iter().map(crate::esquema::portatil).collect()
    }

    /// Nombre del cliente: `_meta.clientInfo` (spec nueva) o el `initialize`
    /// legacy vía el peer. Para el presupuesto sin `--host`.
    fn cliente(ctx: &rmcp::service::RequestContext<RoleServer>) -> Option<String> {
        if let Some(info) = ctx.meta.client_info() {
            if !info.name.trim().is_empty() {
                return Some(info.name);
            }
        }
        ctx.peer
            .peer_info()
            .map(|info| info.client_info.name.clone())
            .filter(|n| !n.trim().is_empty())
    }

    /// Corre el futuro mandando `notifications/progress` cada 5 s si el request
    /// trae `progressToken`. Sin token, no se manda nada.
    ///
    /// Si la tarea se cae (un panic adentro del pedido al hub), devuelve un
    /// error de tool en vez de paniquear: el sidecar es el servidor MCP del
    /// host, y matarlo deja al agente sin ninguna tool hasta que lo reinicie.
    pub(crate) async fn con_progreso<F>(
        peer: Peer<RoleServer>,
        token: Option<ProgressToken>,
        etiqueta: String,
        futuro: F,
    ) -> Result<CallToolResult, McpError>
    where
        F: std::future::Future<Output = Result<CallToolResult, McpError>> + Send + 'static,
    {
        let Some(token) = token else {
            return futuro.await;
        };
        let mut futuro = tokio::task::spawn(futuro);
        let mut pasados = 0u64;
        loop {
            tokio::select! {
                salida = &mut futuro => {
                    return salida.unwrap_or_else(|_| {
                        Ok(CallToolResult::error(vec![ContentBlock::text(
                            "La llamada a Atic se cortó antes de responder. Vuelve a intentarlo.",
                        )]))
                    });
                }
                _ = tokio::time::sleep(Duration::from_secs(5)) => {
                    pasados += 5;
                    let mut aviso = ProgressNotificationParam::new(token.clone(), pasados as f64);
                    aviso.message = Some(format!("{etiqueta} ({pasados} s)"));
                    let _ = peer.notify_progress(aviso).await;
                }
            }
        }
    }

    pub(crate) fn error(fallo: HubFallo) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::error(vec![ContentBlock::text(
            fallo.mensaje(),
        )]))
    }

    pub(crate) fn exito<T: serde::Serialize>(hub: &Hub, valor: &T) -> Result<CallToolResult, McpError> {
        // Nada de texto vacío en silencio: si la respuesta no serializa, el
        // modelo tiene que leer por qué, no un `""`.
        let aviso = hub.aviso();
        match con_aviso(valor, aviso) {
            Ok(texto) => Ok(CallToolResult::success(vec![ContentBlock::text(texto)])),
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Atic no pudo armar la respuesta: {e}. Vuelve a intentarlo."
            ))])),
        }
    }
}

/// El resultado como texto, con el `warning` si se perdió la conexión con Atic
/// Code: el único punto por donde salen los resultados que pasaron por el hub.
fn con_aviso<T: serde::Serialize>(valor: &T, aviso: Option<&str>) -> Result<String, serde_json::Error> {
    let mut json = serde_json::to_value(valor)?;
    if let (Some(aviso), Some(mapa)) = (aviso, json.as_object_mut()) {
        mapa.insert("warning".to_string(), serde_json::Value::String(aviso.to_string()));
    }
    serde_json::to_string(&json)
}

// --- Parámetros de cada tool (schemas con `additionalProperties: false`) ---

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModoTurno {
    #[default]
    Async,
    Wait,
}

impl ModoTurno {
    fn as_str(self) -> &'static str {
        match self {
            Self::Async => "async",
            Self::Wait => "wait",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RolDelegado {
    Implementation,
    Research,
    Review,
    Design,
    Test,
    General,
}

impl RolDelegado {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Implementation => "implementation",
            Self::Research => "research",
            Self::Review => "review",
            Self::Design => "design",
            Self::Test => "test",
            Self::General => "general",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DelegateKind {
    Plan,
    Patch,
    Review,
    Apply,
}

impl DelegateKind {
    fn into_payload(self) -> payload::Kind {
        match self {
            Self::Plan => payload::Kind::Plan,
            Self::Patch => payload::Kind::Patch,
            Self::Review => payload::Kind::Review,
            Self::Apply => payload::Kind::Apply,
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub enum BackendId {
    #[serde(rename = "claude-code", alias = "claude")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "opencode")]
    Opencode,
    #[serde(rename = "grok")]
    Grok,
    #[serde(rename = "antigravity")]
    Antigravity,
}

impl BackendId {
    fn as_str(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub enum BackendOrAuto {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "claude-code", alias = "claude")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "opencode")]
    Opencode,
    #[serde(rename = "grok")]
    Grok,
    #[serde(rename = "antigravity")]
    Antigravity,
}

impl BackendOrAuto {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
            Self::Grok => "grok",
            Self::Antigravity => "antigravity",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    BypassPermissions,
    DontAsk,
}

impl PermissionMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::BypassPermissions => "bypassPermissions",
            Self::DontAsk => "dontAsk",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Aislamiento {
    Worktree,
    Shared,
}

impl Aislamiento {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Shared => "shared",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModoIntegracion {
    Manual,
    Auto,
}

impl ModoIntegracion {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListarModelos {
    /// Id del harness (`claude-code`, `codex`, `cursor`, `opencode`).
    pub backend: BackendId,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListarSesiones {
    /// Id del harness (`claude-code`, `codex`, `opencode`, `cursor`, `grok`,
    /// `antigravity`). Vacío = todas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendId>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbrirSesion {
    pub backend: BackendId,
    /// Carpeta donde trabaja el subagente (relativa a la tuya o absoluta). Debe existir y estar
    /// dentro del proyecto de esta conversación, o ser un worktree del mismo repositorio: una
    /// carpeta fuera del proyecto, como la temporal de tu CLI, se rechaza. Sin `cwd` trabaja en
    /// la tuya; si necesitas una carpeta aparte, créala dentro del proyecto. Un hijo que escribe
    /// y va aislado (lo normal) arranca en esa misma subcarpeta, pero dentro de su worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Id del modelo, de `atic_list_models`. Atic también reconoce el nombre
    /// como lo diría una persona («Luna 6»); si no calza con ninguno, la
    /// llamada falla con la lista de ids válidos. Vacío = el predeterminado
    /// del modo vigente (ver `selection` en `atic_list_models`); un `model`
    /// explícito siempre gana.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cuánto razona el agente hijo: uno de los `efforts` del modelo en
    /// `atic_list_models` (p. ej. `low`, `medium`, `high`, `xhigh`, `max`). Más
    /// esfuerzo es más lento y gasta más cuota: `low` para retoques y
    /// preguntas simples, `high` para trabajo normal, `xhigh` o `max` para
    /// migraciones y errores difíciles. Vacío = el del agente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Sin valor, el agente hereda el modo de permisos de quien lo abre. Atic
    /// nunca le da más que eso: un modo que deja hacer más se recorta al del
    /// padre. Los permisos que pida los contesta el usuario en Atic Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `worktree` (lo normal al implementar) le da al hijo su propia carpeta y
    /// rama; `shared` comparte tu checkout, solo para leer o revisar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Aislamiento>,
    /// Rutas o globs que el hijo declara poseer, relativas al repo (p. ej.
    /// `apps/atic/src/code/git*.rs`). Si otro hijo declara lo mismo, el hub te
    /// avisa en vez de bloquearte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owns: Option<Vec<String>>,
    /// Rama o commit desde donde nace el worktree del hijo. Vacío = tu HEAD actual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Conserva el worktree del hijo al cerrarlo, aunque ya esté fusionado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// `manual` (por defecto) fusiona cuando lo pidas con `atic_integrate`;
    /// `auto` fusiona solo al terminar el último hijo vivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrate: Option<ModoIntegracion>,
    /// Id de la cuenta del proveedor (`accounts` de `atic_list_agents`); sin
    /// valor, la del padre si es el mismo proveedor, si no la del proyecto o
    /// la predeterminada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MandarMensaje {
    /// Id de la sesión o el nombre que tenga (`atic_rename` se lo pone).
    pub session: String,
    pub text: String,
    /// `async` por defecto; usa `wait` solo si este turno necesita el resultado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "modo_async")]
    pub mode: Option<ModoTurno>,
    /// Compatibilidad: `false` equivale a async y `true` a wait; `mode` tiene prioridad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub wait: Option<bool>,
}

fn modo_async() -> Option<ModoTurno> {
    Some(ModoTurno::Async)
}

impl MandarMensaje {
    fn modo(&self) -> ModoTurno {
        self.mode.unwrap_or_else(|| {
            if self.wait == Some(true) { ModoTurno::Wait } else { ModoTurno::Async }
        })
    }
}

/// Ponerle nombre a una sesión para poder llamarla por él.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Renombrar {
    /// Id de la sesión, o el nombre que tenga ahora.
    pub session: String,
    /// El nombre nuevo, corto y sin espacios de más.
    pub label: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delegar {
    /// Id del harness o `"auto"` (por defecto). Usa `kind` solo con backend `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendOrAuto>,
    /// `plan` | `patch` | `review` | `apply`. Solo se usa con `"auto"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DelegateKind>,
    /// Carpeta donde trabaja el subagente (relativa a la tuya o absoluta). Debe existir. Puede
    /// ser cualquiera de las carpetas del proyecto o un worktree del mismo repositorio. Si
    /// queda fuera del proyecto, Atic le pregunta al usuario y el subagente arranca solo si
    /// acepta (su resultado te llega igual, como mensaje); las de llaves, credenciales o del
    /// sistema se rechazan. Sin `cwd` trabaja en la tuya. Un hijo que escribe y va aislado (lo
    /// normal) arranca en esa misma subcarpeta, pero dentro de su worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub text: String,
    /// `async` por defecto; usa `wait` solo si este turno necesita el resultado.
    #[serde(default)]
    pub mode: ModoTurno,
    /// Rol del subagente en este encargo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<RolDelegado>,
    /// Sin valor, el agente hereda el modo de permisos de quien lo abre. Atic
    /// nunca le da más que eso: un modo que deja hacer más se recorta al del
    /// padre. Los permisos que pida los contesta el usuario en Atic Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// Id del modelo, de `atic_list_models`. Atic también reconoce el nombre
    /// como lo diría una persona («Luna 6»); si no calza con ninguno, la
    /// llamada falla con la lista de ids válidos. Vacío = el predeterminado
    /// del modo vigente (ver `selection` en `atic_list_models`); un `model`
    /// explícito siempre gana.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cuánto razona el agente hijo: uno de los `efforts` del modelo en
    /// `atic_list_models` (p. ej. `low`, `medium`, `high`, `xhigh`, `max`). Más
    /// esfuerzo es más lento y gasta más cuota: `low` para retoques y
    /// preguntas simples, `high` para trabajo normal, `xhigh` o `max` para
    /// migraciones y errores difíciles. Vacío = el del agente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `worktree` (lo normal al implementar) le da al hijo su propia carpeta y
    /// rama; `shared` comparte tu checkout, solo para leer o revisar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Aislamiento>,
    /// Rutas o globs que el hijo declara poseer, relativas al repo (p. ej.
    /// `apps/atic/src/code/git*.rs`). Si otro hijo declara lo mismo, el hub te
    /// avisa en vez de bloquearte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owns: Option<Vec<String>>,
    /// Rama o commit desde donde nace el worktree del hijo. Vacío = tu HEAD actual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Conserva el worktree del hijo al cerrarlo, aunque ya esté fusionado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// `manual` (por defecto) fusiona cuando lo pidas con `atic_integrate`;
    /// `auto` fusiona solo al terminar el último hijo vivo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrate: Option<ModoIntegracion>,
    /// Id de la cuenta del proveedor (`accounts` de `atic_list_agents`); sin
    /// valor, la del padre si es el mismo proveedor, si no la del proyecto o
    /// la predeterminada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EsperarTurno {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeerRespuesta {
    /// Id de la sesión del subagente (la que devolvió atic_delegate).
    pub session: String,
    /// Desde qué carácter leer; sin valor, desde el principio. Usa el `offset`
    /// del aviso de recorte o el `next_offset` de la lectura anterior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Cuántos caracteres leer (por defecto 16000, máximo 48000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CortarTurno {
    pub session: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPermiso {
    Allow,
    AllowAlways,
    Deny,
}

impl DecisionPermiso {
    fn into_payload(self) -> payload::PermissionAnswer {
        match self {
            Self::Allow => payload::PermissionAnswer::Allow,
            Self::AllowAlways => payload::PermissionAnswer::AllowAlways,
            Self::Deny => payload::PermissionAnswer::Deny,
        }
    }
}

/// Rechazar (o, si tu modo ya no pregunta, aprobar) un permiso que pidió una
/// sesión que tú abriste. Lo normal es que lo conteste el usuario en Atic Code.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContestarPermiso {
    /// Id de la sesión hija o el nombre que tenga.
    pub session: String,
    /// Id del permiso (viene en `permissions` de atic_wait / atic_delegate).
    /// Se puede omitir si hay uno solo pendiente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    /// `deny` siempre se puede. `allow` funciona cuando el usuario dejó que
    /// decidas por tus subagentes (`orchestrator_decides`) o cuando tu propio
    /// modo de permisos ya no pregunta (si no, falla con `needs_user` y lo
    /// contesta el usuario). `allow_always` vale como `allow` (solo esta vez).
    pub decision: DecisionPermiso,
    /// Con `deny`: lo que le dices al subagente, por ejemplo tu respuesta a su
    /// pregunta (AskUserQuestion) o qué hacer en vez de lo que pidió.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Cerrar la sesión entera y liberar el proceso del agente.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CerrarSesion {
    /// Id de la sesión o el nombre que tenga.
    pub session: String,
}

/// Qué worktrees mostrar. Nombres en `snake_case` tal cual los espera el hub.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ListarWorktrees {
    /// Sesiones hijas a mostrar. Vacío = todas las que delegaste tú.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<String>>,
}

/// Fusionar ramas de hijos en la rama de integración.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Integrar {
    /// Sesiones a fusionar. Vacío = todos los hijos terminados sin fusionar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<String>>,
    /// Mensaje para los commits de fusión.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Si una rama conflicta, se la encarga a un agente resolvedor. Por defecto
    /// true: pásalo en false para resolver los conflictos tú.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_conflicts: Option<bool>,
}

/// Cómo va la integración del padre. Barata y sin efectos.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct EstadoIntegracion {
    /// Clave de la conversación padre. Vacío = tú.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// Encargar la revisión independiente de la rama de un hijo.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Revisar {
    /// La sesión del hijo cuya rama se revisa. Tiene que trabajar en su propio worktree.
    pub session: String,
    /// Agente que revisa. Vacío = el que elija Atic, de preferencia distinto del autor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Modelo del revisor. Vacío = el del rol `review`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Esfuerzo de razonamiento del revisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Sacar hijos de la integración pendiente.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Descartar {
    /// Sesiones a descartar. No puede ir vacío: mira cuáles hay con `atic_worktrees`.
    pub sessions: Vec<String>,
    /// Borra también su rama.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_branch: Option<bool>,
    /// Borra también su worktree (con cambios, te pide confirmación).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_worktree: Option<bool>,
    /// Borra aunque tenga trabajo sin fusionar. Solo si el usuario lo pidió expresamente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

/// Las comprobaciones del proyecto que corre Atic.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Comprobar {
    /// Solo estos checks, por su nombre en `.atic/checks.json`; sin valor, los que tocan
    /// lo que cambiaste.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<String>>,
    /// Cuánto esperar esta llamada, en segundos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

/// Anotar algo que la persona tiene que probar.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct PedirPrueba {
    /// Qué probar, corto (hasta 120 caracteres). Repetirlo actualiza la entrada.
    pub title: String,
    /// De 1 a 8 pasos, uno por elemento (hasta 400 caracteres cada uno).
    pub steps: Vec<String>,
    /// Qué debería pasar si está bien.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    /// Cómo abrirlo, en una sola línea. La persona lo copia: Atic nunca lo ejecuta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// Los pedidos malos se frenan acá, antes de llamar al hub: un `owns` con un
/// string vacío o un `atic_discard` sin sesiones es error del pedido, no del hub.
fn validar_owns(owns: Option<&Vec<String>>) -> Result<(), String> {
    if owns.is_some_and(|rutas| rutas.iter().any(|r| r.trim().is_empty())) {
        return Err("owns trae una ruta vacía: quítala o escribe una ruta o glob relativo al repo, como `apps/atic/src/code/git*.rs`.".to_string());
    }
    Ok(())
}

fn validar_discard(sessions: &[String]) -> Result<(), String> {
    if sessions.is_empty() {
        return Err("Pasa al menos una sesión en `sessions`: sin sesiones no hay nada que descartar. Mira cuáles hay con `atic_worktrees`.".to_string());
    }
    if sessions.iter().any(|s| s.trim().is_empty()) {
        return Err("sessions trae un id vacío: quítalo o pasa los ids que te dio `atic_worktrees`.".to_string());
    }
    Ok(())
}

/// Los largos los revisa Atic; acá solo lo que no tiene sentido mandar.
fn validar_prueba(title: &str, steps: &[String]) -> Result<(), String> {
    if title.trim().is_empty() {
        return Err("title no puede ir vacío.".to_string());
    }
    if steps.is_empty() || steps.len() > 8 || steps.iter().any(|s| s.trim().is_empty()) {
        return Err("steps lleva de 1 a 8 pasos, ninguno vacío.".to_string());
    }
    Ok(())
}

/// Vacío = todas: un `Some([])` viaja como ausencia para que el hub aplique su defecto.
fn todas_o_algunas(sessions: Option<Vec<String>>) -> Option<Vec<String>> {
    sessions.filter(|v| !v.is_empty())
}

#[tool_router]
impl AticServer {
    #[tool(
        name = "atic_list_agents",
        description = "Lista los agentes disponibles y si tienen sesión iniciada. Llámala una vez por conversación antes del primer atic_delegate. Cada uno puede traer `quota`: lo que queda de su ventana más apretada, cuándo se renueva y cuántos subagentes típicos caben (`children_that_fit`); antes de lanzar varios, no lances más de los que caben."
    )]
    async fn atic_list_agents(&self) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        match hub.agents().await {
            Ok(lista) => Self::exito(&hub, &lista),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_list_models",
        description = "Lista los modelos que acepta un agente (id, nombre) y los `efforts` que admite (esfuerzo de razonamiento, de menor a mayor). Llámala cuando el usuario nombre un modelo, antes de pasarlo en `model` a atic_spawn o atic_delegate: el id que va en `model` es el de esta lista. Para elegir cuánto razona el hijo, pasa uno de `efforts` en `effort`. Además trae `selection` con el modo vigente y los predeterminados; sin `selection`, vale el modo orquestador."
    )]
    async fn atic_list_models(
        &self,
        params: Parameters<ListarModelos>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        match hub.models(params.0.backend.as_str()).await {
            Ok(lista) => Self::exito(&hub, &lista),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_list_sessions",
        description = "Lista tus sesiones de agente vivas en Atic: la tuya y las que tú delegaste (no las demás conversaciones del usuario), con id, backend, carpeta y si están trabajando. Sirve para seguir una conversación con atic_prompt, que también vuelve a levantar sola una sesión cerrada con su conversación."
    )]
    async fn atic_list_sessions(
        &self,
        params: Parameters<ListarSesiones>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        match hub
            .sessions(params.0.backend.as_ref().map(|b| b.as_str()))
            .await
        {
            Ok(lista) => Self::exito(&hub, &lista),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_spawn",
        description = "Abre una sesión nueva de un agente en una carpeta, sin mandarle nada todavía. Devuelve el id de sesión. Si ya hay una viva del mismo agente en esa carpeta, falla y te dice cuál usar."
    )]
    async fn atic_spawn(
        &self,
        params: Parameters<AbrirSesion>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        if let Err(detalle) = validar_owns(p.owns.as_ref()) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(detalle)]));
        }
        let pedido = payload::SpawnRequest {
            backend: p.backend.as_str().to_string(),
            cwd: p.cwd,
            model: p.model,
            effort: p.effort,
            permission_mode: p.permission_mode.map(|m| m.as_str().to_string()),
            label: p.label,
            isolation: p.isolation.map(|i| i.as_str().to_string()),
            owns: p.owns,
            base: p.base,
            keep: p.keep,
            integrate: p.integrate.map(|m| m.as_str().to_string()),
            account: p.account,
            parent: Some(padre(self.host.as_deref())),
            depth: profundidad(),
            root: raiz(),
            host: self.host.clone(),
        };
        match hub.spawn(&pedido).await {
            Ok(s) => Self::exito(&hub, &s),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_prompt",
        description = "Manda un mensaje a una sesión por id o nombre. Si se había cerrado (con atic_close o sola por inactividad), se vuelve a levantar sola con su conversación al mandarle este mensaje. Por defecto no espera: el resultado te llega solo como mensaje cuando termine; termina tu turno. Usa mode: \"wait\" solo si este turno necesita el resultado. Guarda session para atic_cancel."
    )]
    async fn atic_prompt(
        &self,
        ctx: rmcp::service::RequestContext<RoleServer>,
        params: Parameters<MandarMensaje>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let modo = params.0.modo();
        let espera_s = (modo == ModoTurno::Wait)
            .then(|| presupuesto(self.host.as_deref(), self.wait_flag, Self::cliente(&ctx)));
        let pedido = payload::PromptRequest {
            session: params.0.session.clone(),
            text: params.0.text.clone(),
            from: Some(padre(self.host.as_deref())),
            mode: Some(modo.as_str().to_string()),
            wait_s: espera_s,
        };
        let Some(espera_s) = espera_s else {
            return match hub.prompt(&pedido, 0).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            };
        };
        let token = ctx.meta.get_progress_token();
        let etiqueta = "Esperando al agente…".to_string();
        let peer = ctx.peer.clone();
        Self::con_progreso(peer, token, etiqueta, async move {
            match hub.prompt(&pedido, espera_s).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            }
        })
        .await
    }

    #[tool(
        name = "atic_rename",
        description = "Le pone nombre a una sesión viva para poder llamarla así después (por ejemplo «agy»). Devuelve el nombre que quedó, que lleva un número al final si ya había otra sesión con ese."
    )]
    async fn atic_rename(&self, params: Parameters<Renombrar>) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let pedido = payload::RenameRequest {
            session: params.0.session.clone(),
            label: params.0.label.clone(),
        };
        match hub.rename(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_delegate",
        description = "Encarga una tarea a otro agente (Claude, Codex, Cursor, OpenCode, Grok, Antigravity) como subagente. Recibe solo text, sin tu historial: escribe un encargo que baste solo (objetivo, rutas, lo descartado, qué entregar). Por defecto no espera: devuelve el id de la sesión y su resultado te llega solo como mensaje cuando termine; termina tu turno. Usa mode: \"wait\" solo si este turno necesita el resultado. Guarda session para atic_cancel. Si ya hay muchos subagentes trabajando, devuelve status queued: queda en cola y arranca solo al liberarse un cupo. Si pasa mucho rato sin dar señales, te llega un aviso de que parece pegado (stalled): no terminó ni se detuvo; sigue sin él, espéralo o córtalo con atic_cancel. Cuando un subagente termine y ya no lo necesites, ciérralo con atic_close (libera su memoria); si lo necesitas de nuevo, mándale otro mensaje con atic_prompt y se vuelve a levantar solo con su conversación. Atic además cierra solo a los subagentes quietos (a los ~60 s de terminar)."
    )]
    async fn atic_delegate(
        &self,
        ctx: rmcp::service::RequestContext<RoleServer>,
        params: Parameters<Delegar>,
    ) -> Result<CallToolResult, McpError> {
        // El `kind` solo rutea con `"auto"`: con un `backend` explícito se ignora en vez
        // de fallar (los modelos lo mandan junto con `role` y un error les cuesta un turno).
        let mut params = params;
        if params
            .0
            .backend
            .as_ref()
            .is_some_and(|b| !matches!(b, BackendOrAuto::Auto))
        {
            params.0.kind = None;
        }
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        if let Err(detalle) = validar_owns(p.owns.as_ref()) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(detalle)]));
        }
        let espera_s = (p.mode == ModoTurno::Wait)
            .then(|| presupuesto(self.host.as_deref(), self.wait_flag, Self::cliente(&ctx)));
        let pedido = payload::DelegateRequest {
            backend: p
                .backend
                .map(|b| b.as_str().to_string())
                .unwrap_or_else(|| "auto".to_string()),
            kind: p.kind.map(|k| k.into_payload()),
            cwd: p.cwd,
            text: p.text,
            mode: Some(p.mode.as_str().to_string()),
            role: p.role.map(|r| r.as_str().to_string()),
            permission_mode: p.permission_mode.map(|m| m.as_str().to_string()),
            model: p.model,
            effort: p.effort,
            label: p.label,
            isolation: p.isolation.map(|i| i.as_str().to_string()),
            owns: p.owns,
            base: p.base,
            keep: p.keep,
            integrate: p.integrate.map(|m| m.as_str().to_string()),
            account: p.account,
            parent: Some(padre(self.host.as_deref())),
            depth: profundidad(),
            root: raiz(),
            host: self.host.clone(),
            wait_s: espera_s,
        };
        let Some(espera_s) = espera_s else {
            return match hub.delegate(&pedido, 0).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            };
        };
        let token = ctx.meta.get_progress_token();
        let etiqueta = "Esperando al agente…".to_string();
        let peer = ctx.peer.clone();
        Self::con_progreso(peer, token, etiqueta, async move {
            match hub.delegate(&pedido, espera_s).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            }
        })
        .await
    }

    #[tool(
        name = "atic_wait",
        description = "Espera el resultado de un turno sin mandar otro mensaje. No la llames sobre una tarea async en curso antes de que su resultado te despierte. Si recibes status timeout con hint, sigue el hint y termina tu turno. Si recibes stalled, el subagente lleva mucho rato sin dar señales y puede estar pegado: no terminó ni se detuvo; sigue el hint (seguir sin él, o cortarlo con atic_cancel y delegar de nuevo) y no lo esperes en bucle. Si recibes permission_required, sigue el hint: si dice que te toca decidir a ti (porque el usuario dejó que decidas por tus subagentes o tu modo no pregunta), contéstalo con atic_permission; si le toca al usuario en Atic Code, termina tu turno."
    )]
    async fn atic_wait(
        &self,
        ctx: rmcp::service::RequestContext<RoleServer>,
        params: Parameters<EsperarTurno>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let tope = presupuesto(self.host.as_deref(), self.wait_flag, Self::cliente(&ctx));
        let espera_s = params.0.timeout_s.unwrap_or(tope).min(tope);
        let pedido = payload::WaitRequest {
            session: params.0.session.clone(),
            wait_s: Some(espera_s),
        };
        let token = ctx.meta.get_progress_token();
        let etiqueta = "Esperando al agente…".to_string();
        let peer = ctx.peer.clone();
        Self::con_progreso(peer, token, etiqueta, async move {
            match hub.wait(&pedido, espera_s).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            }
        })
        .await
    }

    #[tool(
        name = "atic_permission",
        description = "Rechaza (deny) o aprueba (allow) un permiso que pidió una sesión que tú abriste. Sigue el hint que llega con el permiso. Lo normal es que lo conteste el usuario en Atic Code: no lo apruebes por él; allow funciona cuando el usuario dejó que decidas por tus subagentes (`orchestrator_decides`) o cuando tu propio modo de permisos ya no pregunta (si no, falla con `needs_user` y lo contesta el usuario). Si el hint dice que te toca decidir a ti, contéstalo con `allow` o `deny`; a una pregunta del subagente se le responde con `deny` y tu respuesta en `message`. La lista `permissions` de atic_delegate, atic_prompt o atic_wait (status permission_required) trae el id, la herramienta y lo que quiere hacer."
    )]
    async fn atic_permission(
        &self,
        params: Parameters<ContestarPermiso>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        let pedido = payload::PermissionRequest {
            session: p.session,
            permission_id: p.permission_id,
            decision: p.decision.into_payload(),
            message: p.message,
            from: Some(padre(self.host.as_deref())),
        };
        match hub.permission(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_read",
        description = "Lee un trozo de la última respuesta de un subagente tuyo, sin darle otro turno. Úsala cuando su resultado llegó recortado («recortado: van N de M caracteres»): pasa offset con ese N y sigue con next_offset hasta que sea null. Para no gastar contexto, lee solo lo que necesites."
    )]
    async fn atic_read(
        &self,
        params: Parameters<LeerRespuesta>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        let pedido = payload::ReadRequest {
            session: p.session,
            offset: p.offset,
            limit: p.limit,
        };
        match hub.read(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_cancel",
        description = "Interrumpe el turno en curso de una sesión. La sesión sigue viva. Si el subagente estaba en cola esperando un cupo, lo saca de la cola."
    )]
    async fn atic_cancel(
        &self,
        params: Parameters<CortarTurno>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let pedido = payload::CancelRequest {
            session: params.0.session,
        };
        match hub.cancel(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_close",
        description = "Cierra la sesión y libera su proceso. A diferencia de atic_cancel (que solo corta el turno), esto elimina la sesión: úsala cuando ya no la necesites o para destrabar un already_running. Cuando un subagente termine y ya no lo necesites, ciérralo con esta herramienta (libera su memoria); si lo necesitas de nuevo, mándale otro mensaje con atic_prompt y se vuelve a levantar solo con su conversación. No se puede deshacer."
    )]
    async fn atic_close(
        &self,
        params: Parameters<CerrarSesion>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let pedido = payload::CloseRequest {
            session: params.0.session,
        };
        match hub.close(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_worktrees",
        description = "Muestra tus worktrees de subagentes: rama, carpeta y estado (aislado, sucio, fusionado, en conflicto), y cuáles ya entraron en la integración. Úsala después de que terminen los hijos de implementación, antes de fusionar. Solo ves lo que delegaste tú."
    )]
    async fn atic_worktrees(
        &self,
        params: Parameters<ListarWorktrees>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let pedido = payload::WorktreesRequest {
            sessions: todas_o_algunas(params.0.sessions),
        };
        match hub.worktrees(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_integrate",
        description = "Fusiona las ramas de tus hijos terminados en una rama de integración (atic/integration/…), en orden de término. Sin `sessions` fusiona todos los terminados sin fusionar. Si una rama conflicta, aborta esa fusión y, salvo que pases `resolve_conflicts` en false, se la encarga a un agente resolvedor. Tu checkout no se toca: el conjunto queda en el worktree de integración."
    )]
    async fn atic_integrate(
        &self,
        params: Parameters<Integrar>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        let pedido = payload::IntegrateRequest {
            sessions: todas_o_algunas(p.sessions),
            message: p.message,
            resolve_conflicts: p.resolve_conflicts,
        };
        match hub.integrate(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_integration_status",
        description = "Muestra cómo va tu integración: rama, worktree, qué ya se fusionó, qué está pendiente y qué sigue en conflicto. Barata y sin efectos: llámala cuando quieras."
    )]
    async fn atic_integration_status(
        &self,
        params: Parameters<EstadoIntegracion>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let pedido = payload::IntegrationStatusRequest {
            parent: params.0.parent,
        };
        match hub.integration_status(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_review",
        description = "Encarga a un revisor independiente, con contexto limpio y sin permiso de escribir, la rama de un hijo que ya terminó. Contesta de inmediato: el veredicto (aprobado, cambios pedidos o no concluyente) te llega solo como mensaje; no lo esperes ni consultes en bucle. No toca la rama ni la carpeta del hijo, y gasta cuota como cualquier delegación."
    )]
    async fn atic_review(
        &self,
        params: Parameters<Revisar>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        let pedido = payload::ReviewRequest {
            session: p.session,
            backend: p.backend,
            model: p.model,
            effort: p.effort,
        };
        match hub.review(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_discard",
        description = "Saca hijos de la integración pendiente: sus ramas no se fusionan. Con `delete_branch` borra su rama y con `remove_worktree` su worktree (con trabajo sin fusionar se niega, salvo `force: true`, que solo usas si el usuario lo pidió). No se puede deshacer."
    )]
    async fn atic_discard(
        &self,
        params: Parameters<Descartar>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        if let Err(detalle) = validar_discard(&p.sessions) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(detalle)]));
        }
        let pedido = payload::DiscardRequest {
            sessions: p.sessions,
            delete_branch: p.delete_branch,
            remove_worktree: p.remove_worktree,
            force: p.force,
        };
        match hub.discard(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }

    #[tool(
        name = "atic_check",
        description = "Corre las comprobaciones que el proyecto declara en .atic/checks.json (tests, lint, build…) en tu carpeta, por la cola de Atic: una compilación pesada a la vez en todo el equipo. Úsala en vez de compilar o probar todo por tu cuenta. Devuelve status (passed, failed, running, not_approved, no_checks, unchecked, cancelled), un resumen con el final de la salida y la ruta del log completo. Con running vuelve a llamarla (sin tocar archivos) para seguir esperando. not_approved: la persona tiene que aprobar los comandos en Atic Code; no los apruebes ni los corras tú en su lugar. Solo dentro de Atic Code."
    )]
    async fn atic_check(
        &self,
        ctx: rmcp::service::RequestContext<RoleServer>,
        params: Parameters<Comprobar>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let tope = presupuesto(self.host.as_deref(), self.wait_flag, Self::cliente(&ctx));
        let espera_s = params.0.timeout_s.unwrap_or(tope).min(tope);
        let pedido = payload::CheckRequest {
            only: params.0.only.unwrap_or_default(),
            wait_s: Some(espera_s),
        };
        let token = ctx.meta.get_progress_token();
        let etiqueta = "Comprobando…".to_string();
        let peer = ctx.peer.clone();
        Self::con_progreso(peer, token, etiqueta, async move {
            match hub.check(&pedido, espera_s).await {
                Ok(r) => Self::exito(&hub, &r),
                Err(e) => Self::error(e),
            }
        })
        .await
    }

    #[tool(
        name = "atic_request_test",
        description = "Anota en «Por probar» algo que terminaste y no pudiste comprobar tú, pero la persona sí (un arrastre de verdad, cómo se ve una pantalla, un equipo que no tienes). No la uses para lo que puedes probar solo (tests, compilar, correr un comando): pruébalo. El mismo título desde tu conversación actualiza la entrada, y si la persona responde que falló te llega como mensaje. Solo dentro de Atic Code."
    )]
    async fn atic_request_test(
        &self,
        params: Parameters<PedirPrueba>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return Self::error(e),
        };
        let p = params.0;
        if let Err(detalle) = validar_prueba(&p.title, &p.steps) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(detalle)]));
        }
        let pedido = payload::TestRequest {
            title: p.title,
            steps: p.steps,
            expected: p.expected,
            command: p.command,
        };
        match hub.request_test(&pedido).await {
            Ok(r) => Self::exito(&hub, &r),
            Err(e) => Self::error(e),
        }
    }
}

pub fn router(
    host: Option<String>,
    wait_flag: Option<u64>,
) -> (AticServer, ToolRouter<AticServer>) {
    let servidor = AticServer::new(host, wait_flag);
    // `#[tool_router]` genera `tool_router()` privada: solo se usa acá mismo.
    let router = AticServer::tool_router();
    (servidor, router)
}

/// Igual que [`router`], para `--editor`: solo las herramientas del editor.
pub fn router_editor() -> (AticServer, ToolRouter<AticServer>) {
    (AticServer::solo_editor(), AticServer::editor_router())
}

/// Las herramientas que lista el servidor, para los tests.
pub fn herramientas(modo: ModoServidor) -> Vec<rmcp::model::Tool> {
    AticServer::con_modo(None, None, modo).listado()
}

/// La respuesta de `tools/list`, con `ttlMs` y `cacheScope` aunque el cliente negocie una
/// versión de MCP que no los pide: OpenCode la valida con el esquema 2026-07-28, que los exige,
/// y sin ellos descarta el servidor entero. Sin caché: la lista cambia con el modo.
fn lista_de_herramientas(tools: Vec<rmcp::model::Tool>) -> rmcp::model::ListToolsResult {
    rmcp::model::ListToolsResult::with_all_items(tools)
        .with_ttl_ms(0)
        .with_cache_scope(rmcp::model::CacheScope::Private)
}

/// El handler vive acá (y no en `main.rs`) porque el router generado es
/// privado del módulo: fuera de acá no se puede nombrar.
impl rmcp::ServerHandler for AticServer {
    fn get_info(&self) -> rmcp::model::ServerInfo {
        let mut info = rmcp::model::ServerInfo::default();
        info.capabilities.tools = Some(rmcp::model::ToolsCapability::default());
        info.server_info.name = if self.modo == ModoServidor::Editor { "atic-editor" } else { "atic" }.to_string();
        // `Default` trae la versión del SDK (`from_build_env` corre en `rmcp`):
        // se pisa con la del workspace.
        info.server_info.version = env!("CARGO_PKG_VERSION").to_string();
        info.instructions = Some(if self.modo == ModoServidor::Editor {
            "Editor de grabaciones de Atic: ves el video y editas el proyecto abierto en el editor. \
             Antes de editar, mira con atic_editor_frames y lee atic_editor_transcript (y atic_editor_activity \
             para clics y silencios). Edita en lotes con atic_editor_edit: cada lote es un solo paso de \
             deshacer para el usuario (Cmd+Z). Todos los tiempos son segundos del video original. \
             Si no hay editor abierto, pídele al usuario que abra una grabación en el editor de Atic."
                .to_string()
        } else if self.modo == ModoServidor::Delegate {
            "Directorio de agentes de Atic para delegar tareas a subagentes. Cuando un subagente termine y ya no lo necesites, ciérralo con atic_close (libera su memoria); si lo necesitas de nuevo, mándale otro mensaje con atic_prompt y se vuelve a levantar solo con su conversación."
                .to_string()
        } else {
            "Directorio de agentes de Atic: lista, abre y encarga turnos a otros agentes CLI. \
             Las herramientas atic_editor_* ven y editan la grabación abierta en el editor de Atic."
                .to_string()
        });
        info
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        // La lista es estática: el hub se consulta recién en `tools/call`,
        // porque OpenCode corta el listado a los 5 s.
        Ok(lista_de_herramientas(self.listado()))
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        self.rutas().call(tcc).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_lista_lleva_ttl_y_alcance_para_opencode() {
        let lista = serde_json::to_value(lista_de_herramientas(herramientas(ModoServidor::Delegate))).unwrap();
        assert_eq!(lista["ttlMs"], serde_json::json!(0));
        assert_eq!(lista["cacheScope"], serde_json::json!("private"));
        assert!(lista["tools"].as_array().is_some_and(|t| !t.is_empty()));
    }

    fn esquema_de(modo: ModoServidor, nombre: &str) -> serde_json::Value {
        let herramienta = herramientas(modo)
            .into_iter()
            .find(|t| t.name == nombre)
            .unwrap_or_else(|| panic!("falta la herramienta {nombre}"));
        serde_json::to_value(&herramienta.input_schema).unwrap()
    }

    fn sin_restillos(herramienta: &str, valor: &serde_json::Value) {
        match valor {
            serde_json::Value::Object(mapa) => {
                if mapa.get("type") == Some(&serde_json::json!("array")) {
                    assert!(mapa.get("items").is_some_and(|i| i.is_object()), "{herramienta}: arreglo sin items");
                }
                for clave in ["$ref", "$defs", "$schema", "anyOf", "oneOf"] {
                    assert!(!mapa.contains_key(clave), "{herramienta}: lleva {clave}");
                }
                assert!(!mapa.get("type").is_some_and(|t| t.is_array()), "{herramienta}: type es una lista");
                assert!(!mapa.get("format").and_then(|f| f.as_str()).is_some_and(|f| f.starts_with("uint")), "{herramienta}: formato con uint");
                if let Some(serde_json::Value::Array(valores)) = mapa.get("enum") {
                    assert!(valores.iter().all(|v| v.is_string()), "{herramienta}: enum no es de strings");
                }
                mapa.values().for_each(|v| sin_restillos(herramienta, v));
            }
            serde_json::Value::Array(lista) => lista.iter().for_each(|v| sin_restillos(herramienta, v)),
            _ => {}
        }
    }

    #[test]
    fn isolation_e_integrate_solo_aceptan_lo_del_contrato() {
        for valor in ["worktree", "shared"] {
            let pedido: Delegar = serde_json::from_value(serde_json::json!({
                "text": "hola", "isolation": valor
            })).unwrap();
            assert!(matches!(
                pedido.isolation,
                Some(Aislamiento::Worktree) | Some(Aislamiento::Shared)
            ));
        }
        assert!(serde_json::from_value::<Delegar>(serde_json::json!({
            "text": "hola", "isolation": "nube"
        })).is_err(), "isolation desconocido se rechaza");
        for valor in ["manual", "auto"] {
            assert!(serde_json::from_value::<Delegar>(serde_json::json!({
                "text": "hola", "integrate": valor
            })).is_ok());
        }
        assert!(serde_json::from_value::<Delegar>(serde_json::json!({
            "text": "hola", "integrate": "siempre"
        })).is_err(), "integrate desconocido se rechaza");
        assert!(serde_json::from_value::<AbrirSesion>(serde_json::json!({
            "backend": "codex", "isolation": "nube"
        })).is_err(), "atic_spawn también lo rechaza");
    }

    #[test]
    fn las_nuevas_rechazan_campos_desconocidos() {
        for (nombre, texto) in [
            ("ListarWorktrees", r#"{"sessions":[],"otro":1}"#),
            ("Integrar", r#"{"message":"x","otro":1}"#),
            ("EstadoIntegracion", r#"{"parent":"c1","otro":1}"#),
            ("Descartar", r#"{"sessions":["s1"],"otro":1}"#),
        ] {
            let valor: serde_json::Value = serde_json::from_str(texto).unwrap();
            let pasa = match nombre {
                "ListarWorktrees" => serde_json::from_value::<ListarWorktrees>(valor).is_ok(),
                "Integrar" => serde_json::from_value::<Integrar>(valor).is_ok(),
                "EstadoIntegracion" => serde_json::from_value::<EstadoIntegracion>(valor).is_ok(),
                _ => serde_json::from_value::<Descartar>(valor).is_ok(),
            };
            assert!(!pasa, "{nombre} aceptó un campo desconocido");
        }
        assert!(serde_json::from_value::<Descartar>(serde_json::json!({})).is_err(), "descartar sin sessions se rechaza");
        assert!(serde_json::from_value::<Delegar>(serde_json::json!({
            "text": "hola", "isolation": "worktree", "raro": 1
        })).is_err(), "delegar con campo desconocido se rechaza");
    }

    #[test]
    fn validar_owns_y_discard_frenan_el_pedido_malo() {
        assert!(validar_owns(None).is_ok());
        assert!(validar_owns(Some(&vec!["a/b.rs".to_string()])).is_ok());
        assert!(validar_owns(Some(&vec!["a/b.rs".to_string(), " ".to_string()])).is_err());
        assert!(validar_discard(&["s1".to_string()]).is_ok());
        assert!(validar_discard(&[]).is_err(), "descartar sin sesiones es error");
        assert!(validar_discard(&[" ".to_string()]).is_err());
        assert!(todas_o_algunas(None).is_none());
        assert!(todas_o_algunas(Some(vec![])).is_none(), "vacío = todas");
        assert_eq!(todas_o_algunas(Some(vec!["s1".to_string()])), Some(vec!["s1".to_string()]));
    }

    #[test]
    fn comprobar_no_exige_argumentos() {
        let esquema = esquema_de(ModoServidor::Delegate, "atic_check");
        assert_eq!(esquema["additionalProperties"], serde_json::json!(false));
        assert!(esquema["required"].as_array().is_none_or(|requeridos| requeridos.is_empty()));
        sin_restillos("atic_check", &esquema);
    }

    #[test]
    fn la_prueba_pide_titulo_y_de_uno_a_ocho_pasos() {
        let paso = "Abre la ventana".to_string();
        assert!(validar_prueba("Arrastre", std::slice::from_ref(&paso)).is_ok());
        assert!(validar_prueba(" ", std::slice::from_ref(&paso)).is_err());
        assert!(validar_prueba("Arrastre", &[]).is_err());
        assert!(validar_prueba("Arrastre", &vec![paso.clone(); 9]).is_err());
        assert!(validar_prueba("Arrastre", &[paso, " ".to_string()]).is_err());

        let esquema = esquema_de(ModoServidor::Delegate, "atic_request_test");
        assert_eq!(esquema["additionalProperties"], serde_json::json!(false));
        assert_eq!(esquema["required"], serde_json::json!(["title", "steps"]));
        assert_eq!(esquema["properties"]["steps"]["type"], "array");
        sin_restillos("atic_request_test", &esquema);
    }

    #[test]
    fn los_esquemas_nuevos_sirven_a_todos_los_proveedores() {
        for nombre in ["atic_delegate", "atic_spawn", "atic_worktrees", "atic_integrate", "atic_integration_status", "atic_discard", "atic_review"] {
            let esquema = esquema_de(ModoServidor::Delegate, nombre);
            assert_eq!(esquema["additionalProperties"], serde_json::json!(false), "{nombre}: sin additionalProperties");
            sin_restillos(nombre, &esquema);
        }
        let delegado = esquema_de(ModoServidor::Delegate, "atic_delegate");
        assert_eq!(delegado["properties"]["isolation"]["enum"], serde_json::json!(["worktree", "shared"]));
        assert_eq!(delegado["properties"]["integrate"]["enum"], serde_json::json!(["manual", "auto"]));
        assert_eq!(delegado["properties"]["owns"]["type"], "array");
        assert_eq!(delegado["properties"]["keep"]["type"], "boolean");
        let descartar = esquema_de(ModoServidor::Delegate, "atic_discard");
        assert_eq!(descartar["required"], serde_json::json!(["sessions"]));
        assert_eq!(descartar["properties"]["delete_branch"]["type"], "boolean");
        assert_eq!(descartar["properties"]["remove_worktree"]["type"], "boolean");
        let integrar = esquema_de(ModoServidor::Delegate, "atic_integrate");
        assert_eq!(integrar["properties"]["resolve_conflicts"]["type"], "boolean");
    }

    #[test]
    fn claude_es_alias_de_claude_code_y_no_ensucia_el_esquema() {
        let pedido: ListarModelos = serde_json::from_value(serde_json::json!({ "backend": "claude" })).unwrap();
        assert_eq!(pedido.backend.as_str(), "claude-code");
        let pedido: ListarModelos = serde_json::from_value(serde_json::json!({ "backend": "claude-code" })).unwrap();
        assert_eq!(pedido.backend.as_str(), "claude-code");
        let delegado: Delegar = serde_json::from_value(serde_json::json!({ "text": "hola", "backend": "claude" })).unwrap();
        assert_eq!(delegado.backend.map(|b| b.as_str()), Some("claude-code"));
        // El esquema sigue publicando solo `claude-code`: el alias va solo en la deserialización.
        let modelos = esquema_de(ModoServidor::Delegate, "atic_list_models");
        assert_eq!(modelos["properties"]["backend"]["enum"], serde_json::json!(["claude-code", "codex", "cursor", "opencode", "grok", "antigravity"]));
        let delegado = esquema_de(ModoServidor::Delegate, "atic_delegate");
        assert_eq!(
            delegado["properties"]["backend"]["enum"],
            serde_json::json!(["auto", "claude-code", "codex", "cursor", "opencode", "grok", "antigravity"])
        );
    }

    #[test]
    fn el_aviso_solo_aparece_si_se_perdio_la_conexion() {
        let valor = serde_json::json!({ "session": "s1", "status": "running" });
        let con = con_aviso(&valor, Some("se perdió")).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&con).unwrap()["warning"], "se perdió");
        let sin = con_aviso(&valor, None).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&sin).unwrap().get("warning").is_none());
        // Lo que no es un objeto viaja tal cual, sin `warning`.
        assert_eq!(con_aviso(&vec!["s1"], Some("se perdió")).unwrap(), r#"["s1"]"#);
    }

    #[test]
    fn los_esquemas_viejos_no_cambiaron() {
        let delegado = esquema_de(ModoServidor::Delegate, "atic_delegate");
        assert_eq!(delegado["required"], serde_json::json!(["text"]));
        assert_eq!(delegado["properties"]["mode"]["default"], "async");
        assert!(delegado["properties"].get("role").is_some());
        // Los campos nuevos son opcionales: no entran en `required`.
        for campo in ["isolation", "owns", "base", "keep", "integrate", "account"] {
            assert!(delegado["properties"].get(campo).is_some(), "falta {campo}");
            assert!(!delegado["required"].as_array().unwrap().contains(&serde_json::json!(campo)), "{campo} no puede ser obligatorio");
        }
        let prompt = esquema_de(ModoServidor::Delegate, "atic_prompt");
        assert_eq!(prompt["required"], serde_json::json!(["session", "text"]));
        assert!(prompt["properties"].get("wait").is_none());
    }
}
