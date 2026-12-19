//! Acciones de Atic: el catálogo (`atic_actions`), su ejecución (`atic_run`) y
//! los atajos del celular (`atic_phone_*`).
//!
//! El hub de la pill expone `GET /v1/actions` y `POST /v1/actions/run`; acá se
//! traduce eso a herramientas MCP. Como en `tools.rs` y `editor.rs`, los fallos
//! salen como error de HERRAMIENTA (`isError`), nunca de protocolo.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars;
use rmcp::{tool, tool_router, ErrorData as McpError};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::editor::Imagen;
use crate::hub_client::{self, HubFallo};
use crate::tools::AticServer;

// --- Parámetros ---

/// Filtros de `atic_actions`.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListarAcciones {
    /// Prefijo del dominio (p. ej. `phone`, `atic`, `clipboard`). Vacío = todas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Texto a buscar en id, título o descripción. Vacío = sin filtro.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    /// Id de una acción concreta: devuelve solo esa y su JSON Schema de entrada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Entrada libre: su forma depende de la acción y la da `atic_actions`.
fn esquema_entrada(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object",
        "description": "Entrada de la acción, según el JSON Schema que devuelve atic_actions. Sin valor se manda {}."
    })
}

/// Ejecuta una acción de Atic por su id.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EjecutarAccion {
    /// Id de la acción, de `atic_actions` (p. ej. `phone.send_file`, `atic.status`).
    pub id: String,
    /// Entrada de la acción, según su JSON Schema.
    #[serde(default)]
    #[schemars(schema_with = "esquema_entrada")]
    pub input: Value,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchivoAlCelular {
    /// Ruta absoluta del archivo en este equipo.
    pub path: String,
    /// Id del celular; sin valor, el conectado (o el primero si hay varios).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnlaceAlCelular {
    /// Enlace que se abre en el celular.
    pub url: String,
    /// Id del celular; sin valor, el conectado (o el primero si hay varios).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextoAlCelular {
    /// Texto que se manda al celular.
    pub text: String,
    /// Id del celular; sin valor, el conectado (o el primero si hay varios).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SonarCelular {
    /// Id del celular; sin valor, el conectado (o el primero si hay varios).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// `false` detiene el sonido; sin valor (o `true`), lo hace sonar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SinParametros {}

// --- Respuesta del catálogo ---

#[derive(Debug, Deserialize)]
struct Accion {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    risk: String,
    #[serde(default)]
    available: bool,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Catalogo {
    #[serde(default)]
    actions: Vec<Accion>,
}

/// Texto compacto para el modelo: una línea por acción y, si corresponde, su
/// esquema de entrada.
fn texto_de_acciones(acciones: &[Accion], mostrar_esquema: bool) -> String {
    if acciones.is_empty() {
        return "Atic no tiene acciones que calcen con ese filtro.".to_string();
    }
    let mut lineas = vec![format!("Acciones de Atic ({}):", acciones.len())];
    for accion in acciones {
        let disponibilidad = if accion.available {
            "disponible".to_string()
        } else {
            let motivo = accion
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .unwrap_or("sin motivo");
            format!("no disponible: {motivo}")
        };
        lineas.push(format!(
            "- {} — {} · riesgo {} · {}",
            accion.id, accion.title, accion.risk, disponibilidad
        ));
        if !accion.description.trim().is_empty() {
            lineas.push(format!("  {}", accion.description.trim()));
        }
        if mostrar_esquema {
            let esquema = serde_json::to_string(&accion.input).unwrap_or_else(|_| "{}".to_string());
            lineas.push(format!("  input: {esquema}"));
        }
    }
    if !mostrar_esquema {
        lineas.push(
            "Hay más de 5 acciones: pasa `id` a atic_actions para ver el JSON Schema de entrada de una, o ejecútala con atic_run.".to_string(),
        );
    }
    lineas.join("\n")
}

/// Mensaje de error para `atic_run` y las `atic_phone_*`, según el código del hub.
fn mensaje_de_fallo(id: &str, fallo: HubFallo) -> String {
    match &fallo {
        HubFallo::Error(e) => match e.code.as_str() {
            "not_found" => format!(
                "Atic no conoce la acción «{id}» (not_found): {}. Busca el id con atic_actions (sin `id` lista todas; filtra con `domain` o `q`).",
                e.message
            ),
            "unavailable" => format!(
                "La acción «{id}» no está disponible ahora (unavailable): {}",
                e.message
            ),
            "bad_request" => format!(
                "La entrada para «{id}» no es válida (bad_request): {}. Revisa su JSON Schema con atic_actions pasando `id`.",
                e.message
            ),
            "denied" => format!(
                "El usuario no permitió ejecutar «{id}» (denied): {}. No insistas sin preguntarle.",
                e.message
            ),
            "failed" => format!("La acción «{id}» falló (failed): {}", e.message),
            _ => fallo.mensaje(),
        },
        _ => fallo.mensaje(),
    }
}

// --- Funciones compartidas por las herramientas ---

pub async fn listar_acciones(p: &ListarAcciones) -> Result<CallToolResult, McpError> {
    let hub = match hub_client::locate().await {
        Ok(h) => h,
        Err(e) => return AticServer::error(e),
    };
    let valor = match hub.actions(p.domain.as_deref(), p.q.as_deref()).await {
        Ok(v) => v,
        Err(e) => return AticServer::error(e),
    };
    let catalogo: Catalogo = match serde_json::from_value(valor) {
        Ok(c) => c,
        Err(e) => {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Atic devolvió un catálogo de acciones que no se entiende: {e}."
            ))]))
        }
    };
    let mut acciones = catalogo.actions;
    let id_pedido = p
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(id) = id_pedido {
        acciones.retain(|a| a.id == id);
        if acciones.is_empty() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "No hay ninguna acción con id «{id}». Llama a atic_actions sin `id` para ver las disponibles (puedes filtrar con `domain` o `q`)."
            ))]));
        }
    }
    let mostrar_esquema = id_pedido.is_some() || acciones.len() <= 5;
    let mut texto = texto_de_acciones(&acciones, mostrar_esquema);
    if let Some(aviso) = hub.aviso() {
        texto.push_str(&format!("\nAviso: {aviso}"));
    }
    Ok(CallToolResult::success(vec![ContentBlock::text(texto)]))
}

pub async fn ejecutar_accion(id: &str, input: Value) -> Result<CallToolResult, McpError> {
    let hub = match hub_client::locate().await {
        Ok(h) => h,
        Err(e) => return AticServer::error(e),
    };
    let respuesta = match hub.run_action(id, &input).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                mensaje_de_fallo(id, e),
            )]))
        }
    };
    if respuesta.get("ok").and_then(Value::as_bool) == Some(false) {
        let detalle = respuesta
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("la acción no devolvió detalle");
        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
            "La acción «{id}» falló: {detalle}."
        ))]));
    }
    let resultado = respuesta.get("result").cloned().unwrap_or(Value::Null);
    let (resultado, imagenes) = separar_imagenes(resultado);
    let mut salida = AticServer::exito(&hub, &resultado)?;
    // Primero el texto del resultado y luego cada imagen con su caption, como las del editor.
    for imagen in imagenes {
        salida.content.push(ContentBlock::image(imagen.data, imagen.mime));
        if let Some(caption) = imagen.caption.filter(|c| !c.trim().is_empty()) {
            salida.content.push(ContentBlock::text(caption));
        }
    }
    Ok(salida)
}

/// Si el `result` de una acción trae `images` (`[{mime, data, caption?}]`, `data` en base64),
/// las saca para devolverlas como imágenes MCP y deja el resto del resultado como texto, sin
/// el base64 (que llenaría el contexto del modelo). Sin imágenes válidas, el resultado queda tal cual.
fn separar_imagenes(resultado: Value) -> (Value, Vec<Imagen>) {
    let imagenes: Vec<Imagen> = resultado
        .get("images")
        .and_then(Value::as_array)
        .map(|lista| {
            lista
                .iter()
                .filter_map(|i| serde_json::from_value::<Imagen>(i.clone()).ok())
                .filter(|i| !i.data.is_empty() && i.mime.starts_with("image/"))
                .collect()
        })
        .unwrap_or_default();
    if imagenes.is_empty() {
        return (resultado, imagenes);
    }
    let mut resto = resultado;
    if let Some(mapa) = resto.as_object_mut() {
        mapa.remove("images");
    }
    (resto, imagenes)
}

fn input_de<T: serde::Serialize>(p: &T) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
    if let Value::Object(m) = &mut v {
        m.retain(|_, x| !x.is_null());
    }
    v
}

// --- Herramientas ---

#[tool_router(router = actions_router, vis = "pub(crate)")]
impl AticServer {
    #[tool(
        name = "atic_actions",
        description = "Lista y busca las acciones de Atic: lo que saben hacer sus herramientas y el celular emparejado. Cada acción trae id, título, riesgo, si está disponible ahora (y por qué no) y, si pides una con `id` o son pocas (≤5), su JSON Schema de entrada. Ejecútala con atic_run pasando su id y la entrada. Filtra con `domain` (p. ej. `phone`) o `q`. Ejemplos de id: `phone.send_file` (mandar un archivo al celular), `phone.open_url` (abrir un enlace en el celular), `atic.status` (estado de Atic)."
    )]
    async fn atic_actions(
        &self,
        params: Parameters<ListarAcciones>,
    ) -> Result<CallToolResult, McpError> {
        listar_acciones(&params.0).await
    }

    #[tool(
        name = "atic_run",
        description = "Ejecuta una acción de Atic (de sus herramientas o del celular) por su id, con `input` según su JSON Schema. Descubre ids y esquemas con atic_actions. Devuelve el `result` de la acción; si trae «images» (p. ej. editor.frames), llegan como imágenes y no como texto. Las acciones de riesgo sensible piden confirmación al usuario; las de envío al celular corren directo. Ejemplos: `phone.send_file` con {path}, `phone.open_url` con {url}, `atic.status` sin entrada."
    )]
    async fn atic_run(
        &self,
        params: Parameters<EjecutarAccion>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let input = match p.input {
            Value::Null => json!({}),
            otro => otro,
        };
        ejecutar_accion(p.id.trim(), input).await
    }
}

#[tool_router(router = phone_router, vis = "pub(crate)")]
impl AticServer {
    #[tool(
        name = "atic_phone_send_file",
        description = "Manda un archivo de este equipo al celular emparejado. `path` es una ruta absoluta; `device` elige el celular si hay más de uno. Equivale a la acción phone.send_file."
    )]
    async fn atic_phone_send_file(
        &self,
        params: Parameters<ArchivoAlCelular>,
    ) -> Result<CallToolResult, McpError> {
        ejecutar_accion("phone.send_file", input_de(&params.0)).await
    }

    #[tool(
        name = "atic_phone_open_url",
        description = "Abre un enlace en el navegador del celular emparejado. `device` elige el celular si hay más de uno. Equivale a la acción phone.open_url."
    )]
    async fn atic_phone_open_url(
        &self,
        params: Parameters<EnlaceAlCelular>,
    ) -> Result<CallToolResult, McpError> {
        ejecutar_accion("phone.open_url", input_de(&params.0)).await
    }

    #[tool(
        name = "atic_phone_send_text",
        description = "Manda un texto al celular emparejado. `device` elige el celular si hay más de uno. Equivale a la acción phone.send_text."
    )]
    async fn atic_phone_send_text(
        &self,
        params: Parameters<TextoAlCelular>,
    ) -> Result<CallToolResult, McpError> {
        ejecutar_accion("phone.send_text", input_de(&params.0)).await
    }

    #[tool(
        name = "atic_phone_ring",
        description = "Hace sonar el celular emparejado para encontrarlo; con `on: false` lo detiene. `device` elige el celular si hay más de uno. Equivale a la acción phone.ring."
    )]
    async fn atic_phone_ring(
        &self,
        params: Parameters<SonarCelular>,
    ) -> Result<CallToolResult, McpError> {
        ejecutar_accion("phone.ring", input_de(&params.0)).await
    }

    #[tool(
        name = "atic_phone_status",
        description = "Muestra si hay un celular emparejado conectado y su estado. Equivale a la acción phone.status."
    )]
    async fn atic_phone_status(&self) -> Result<CallToolResult, McpError> {
        ejecutar_accion("phone.status", json!({})).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_imagenes_se_separan_del_resultado() {
        let resultado = json!({
            "count": 2,
            "images": [
                {"mime": "image/jpeg", "data": "AAAA", "caption": "1.5 s"},
                {"mime": "image/png", "data": "BBBB"},
            ]
        });
        let (resto, imagenes) = separar_imagenes(resultado);
        assert_eq!(resto, json!({"count": 2}));
        assert_eq!(imagenes.len(), 2);
        assert_eq!(imagenes[0].data, "AAAA");
        assert_eq!(imagenes[0].caption.as_deref(), Some("1.5 s"));
        assert_eq!(imagenes[1].mime, "image/png");
        assert_eq!(imagenes[1].caption, None);
    }

    #[test]
    fn sin_imagenes_validas_el_resultado_queda_igual() {
        for resultado in [
            json!({"ok": true}),
            json!("texto"),
            Value::Null,
            json!({"images": []}),
            json!({"images": "no es una lista"}),
            json!({"images": [{"foo": 1}, {"mime": "text/plain", "data": "x"}, {"mime": "image/png", "data": ""}]}),
        ] {
            let (resto, imagenes) = separar_imagenes(resultado.clone());
            assert_eq!(resto, resultado);
            assert!(imagenes.is_empty());
        }
    }

    #[test]
    fn las_invalidas_se_descartan_y_las_buenas_pasan() {
        let (resto, imagenes) = separar_imagenes(json!({"images": [{"foo": 1}, {"mime": "image/jpeg", "data": "AAAA"}], "path": "/tmp/a.png"}));
        assert_eq!(resto, json!({"path": "/tmp/a.png"}));
        assert_eq!(imagenes.len(), 1);
    }
}
