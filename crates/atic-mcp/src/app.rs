//! `atic_app`: ver la app que se está cambiando. Es un proxy de `/v1/app`: Atic Code abre la
//! copia, comprueba la aprobación de la persona y saca las capturas; aquí solo viaja el pedido y
//! las imágenes salen como contenido MCP.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars;
use rmcp::{tool, tool_router, ErrorData as McpError, Peer, RoleServer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::actions::separar_imagenes;
use crate::hub_client;
use crate::tools::AticServer;

/// Lo que puede tardar el hub: espera a que la copia esté lista y fotografía.
const ESPERA_S: u64 = 135;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccionApp {
    Start,
    Screenshot,
    Log,
    Stop,
}

/// Un recorte, en fracciones de la captura (0 a 1).
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Recorte {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PedidoApp {
    /// `start` (compila si hace falta y abre la copia), `screenshot`, `log` o `stop`.
    pub action: AccionApp,
    /// Una de las `variants` de `.atic/app.json` (p. ej. claro u oscuro). Vacío = la primera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Web: otra ruta del mismo servidor, p. ej. `/ajustes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Web: ancho de la ventana del navegador, en píxeles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Web: alto de la ventana del navegador, en píxeles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Escritorio: cuál de las ventanas (0 = la más grande).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u32>,
    /// Recorte para mirar un detalle con más resolución.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Recorte>,
    /// `log`: cuántas líneas (80 por defecto).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
}

#[tool_router(router = app_router, vis = "pub(crate)")]
impl AticServer {
    #[tool(
        name = "atic_app",
        description = "Mira la app que estás cambiando: abre una copia APARTE (la que usa la persona no se toca), le saca capturas y te las devuelve. No hay clics ni teclado. El proyecto la declara en `.atic/app.json`: `kind` (`desktop`, `web` o `terminal`), `run` (el comando, sin shell), `build` opcional, `env`, `ready` (`log`, `port`, `window`, `timeoutS`) y `variants` (`name`, `env`, `args`, `colorScheme`), con `${WORKTREE}`, `${REPO}`, `${TMP}` (carpeta temporal de esa ejecución, para aislar los datos) y `${PORT}` (puerto libre). Si el archivo no existe, escríbelo. La primera vez (y cada vez que cambie) la persona tiene que aprobarlo en Atic Code: no puedes aprobarlo tú. Acciones: `start`, `screenshot` (pasa `variant` para claro u oscuro), `log` y `stop`. Después de cambiar el código, `start` la vuelve a compilar y abrir. Ciérrala con `stop` al terminar. Solo dentro de Atic Code."
    )]
    async fn atic_app(
        &self,
        params: Parameters<PedidoApp>,
        ctx: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let hub = match hub_client::locate().await {
            Ok(h) => h,
            Err(e) => return AticServer::error(e),
        };
        let token = ctx.meta.get_progress_token();
        let peer: Peer<RoleServer> = ctx.peer.clone();
        let pedido = params.0;
        AticServer::con_progreso(peer, token, "Mirando la app…".to_string(), async move {
            match hub.app(&pedido, ESPERA_S).await {
                Ok(respuesta) => {
                    let (resto, imagenes) = separar_imagenes(respuesta);
                    let mut salida = AticServer::exito::<Value>(&hub, &resto)?;
                    for imagen in imagenes {
                        salida.content.push(ContentBlock::image(imagen.data, imagen.mime));
                        if let Some(pie) = imagen.caption.filter(|c| !c.trim().is_empty()) {
                            salida.content.push(ContentBlock::text(pie));
                        }
                    }
                    Ok(salida)
                }
                Err(e) => AticServer::error(e),
            }
        })
        .await
    }
}
