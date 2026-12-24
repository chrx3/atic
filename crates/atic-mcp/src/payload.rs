//! Tipos del protocolo HTTP del hub de la pill.
//! Si cambias el contrato, cambia los dos lados a la vez.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Plan,
    Patch,
    Review,
    Apply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    Running,
    Done,
    Failed,
    Cancelled,
    Timeout,
    PermissionTimeout,
    /// El hijo se detuvo a pedir un permiso: lo contesta el usuario en Atic Code
    /// (con `atic_permission` se puede rechazar).
    PermissionRequired,
    /// El hijo sigue en su turno pero lleva mucho rato sin dar señales: puede
    /// estar pegado. No terminó ni se detuvo; el `hint` dice qué hacer.
    Stalled,
    /// El tope de subagentes está lleno: el hijo espera un cupo y arranca solo.
    Queued,
}

/// Un permiso que el hijo tiene esperando.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingPermission {
    pub id: String,
    pub tool: String,
    pub description: String,
    /// Input de la herramienta en JSON compacto y recortado.
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub session: String,
    pub backend: String,
    pub status: OutcomeStatus,
    pub text: String,
    pub hint: Option<String>,
    pub elapsed_s: u64,
    /// Lo que Atic avisa al delegar (un predeterminado ignorado, la cuota justa).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Permisos sin contestar. Un hub viejo no lo manda: por eso `default`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<PendingPermission>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    /// `Some(false)` = instalado pero sin sesión iniciada. Ausente en hubs
    /// viejos, y por eso opcional: el sidecar puede ser más nuevo que Atic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    pub blurb: String,
    /// Cuánto queda de su cuota y cuántos subagentes caben. Ausente si no se puede leer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Value>,
    /// Las cuentas del proveedor: su `id` sirve como `account` al delegar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Value>,
    /// Las suscripciones de OpenCode (Go, Zen, claves) y su estado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscriptions: Option<Value>,
}

/// Ponerle nombre a una sesión viva.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameRequest {
    pub session: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub session: String,
    pub backend: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnRequest {
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Esfuerzo del agente hijo: uno de los `efforts` que lista `atic_list_models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Aislamiento del hijo: `worktree` o `shared`. El hub aplica su defecto por rol si falta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    /// Rutas o globs que el hijo declara poseer, relativas al repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owns: Option<Vec<String>>,
    /// Rama o commit desde donde nace el worktree. Vacío = HEAD actual del padre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Conservar el worktree al cerrar al hijo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// `manual` (por defecto) o `auto`: fusionar al pedirlo o al terminar el grupo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrate: Option<String>,
    /// Id de la cuenta del proveedor (`accounts` de `atic_list_agents`); sin
    /// valor, la del padre si es el mismo proveedor, si no la del proyecto o
    /// la predeterminada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default)]
    pub depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptRequest {
    /// Id de la sesión o su nombre.
    pub session: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Quién pregunta, para que el mensaje llegue firmado a la otra consola.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegateRequest {
    #[serde(default = "por_defecto_auto")]
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Esfuerzo del agente hijo: uno de los `efforts` que lista `atic_list_models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Aislamiento del hijo: `worktree` o `shared`. El hub aplica su defecto por rol si falta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    /// Rutas o globs que el hijo declara poseer, relativas al repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owns: Option<Vec<String>>,
    /// Rama o commit desde donde nace el worktree. Vacío = HEAD actual del padre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Conservar el worktree al cerrar al hijo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    /// `manual` (por defecto) o `auto`: fusionar al pedirlo o al terminar el grupo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default)]
    pub depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Id de la cuenta del proveedor (`accounts` de `atic_list_agents`); sin
    /// valor, la del padre si es el mismo proveedor, si no la del proyecto o
    /// la predeterminada.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

fn por_defecto_auto() -> String {
    "auto".into()
}

/// Lista mis worktrees. `sessions` filtra; vacío o ausente = todos los que delegué.
/// Nombres en `snake_case` tal cual los espera el hub (`/v1/worktrees`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct WorktreesRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<String>>,
}

/// Fusiona ramas de hijos en la rama de integración (`/v1/integrate`).
/// `sessions` vacío o ausente = todos los terminados sin fusionar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct IntegrateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Con conflictos, se delega a un agente resolvedor. Por defecto true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_conflicts: Option<bool>,
}

/// Cómo va la integración del padre (`/v1/integration`). `parent` vacío = quien pide.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct IntegrationStatusRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// Revisión independiente de la rama de un hijo (`/v1/review`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ReviewRequest {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Anota algo que la persona tiene que probar (`/v1/request-test`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TestRequest {
    pub title: String,
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// Saca hijos de la integración pendiente (`/v1/discard`). `sessions` no puede ir vacío.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DiscardRequest {
    pub sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_branch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_worktree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitRequest {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

/// Correr las comprobaciones del proyecto en la carpeta de quien pide.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRequest {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

/// Un trozo de la última respuesta de un subagente, sin darle otro turno.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadRequest {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// El trozo leído: `next_offset` es desde donde seguir, o `null` si ya llegó al final.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadChunk {
    pub session: String,
    pub backend: String,
    pub offset: u64,
    pub text: String,
    pub total: u64,
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelRequest {
    pub session: String,
}

/// Qué se le contesta a un permiso del hijo. Aprobar (`Allow`) solo pasa si el
/// modo de permisos de quien contesta ya no pregunta; `AllowAlways` vale como
/// `Allow`: las reglas de «permitir siempre» solo las agrega el usuario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionAnswer {
    Allow,
    AllowAlways,
    Deny,
}

/// Contestar un permiso de una sesión hija.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    pub decision: PermissionAnswer,
    /// Con `deny`: lo que se le dice al subagente (la respuesta a su pregunta).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Quién dice contestar. El hub no se fía de esto: lo sabe por el token,
    /// y solo deja al padre de la sesión o a un ancestro.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Cerrar la sesión entera y liberar el proceso del agente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloseRequest {
    pub session: String,
}

/// Respuesta de `POST /v1/close`: `{ "session", "status": "closed" }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Closed {
    pub session: String,
    pub status: String,
}

/// Envoltorios de lista del hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentList {
    pub agents: Vec<AgentInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionList {
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOnly {
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cancelling {
    pub session: String,
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_cuentas_y_suscripciones_del_hub_llegan_al_agente() {
        let del_hub = serde_json::json!({ "agents": [
            { "id": "claude", "name": "Claude", "available": true, "signedIn": true, "blurb": "b",
              "accounts": [{ "id": "default", "name": "Principal", "email": null, "default": true }] },
            { "id": "opencode", "name": "OpenCode", "available": true, "blurb": "b",
              "subscriptions": [{ "id": "opencode-go", "active": true }] },
            { "id": "grok", "name": "Grok", "available": false, "blurb": "b" },
        ]});
        let lista: AgentList = serde_json::from_value(del_hub.clone()).unwrap();
        assert_eq!(serde_json::to_value(&lista).unwrap(), del_hub);
    }

    #[test]
    fn los_estados_nuevos_viajan_en_snake_case() {
        for (estado, nombre) in [
            (OutcomeStatus::Running, "running"),
            (OutcomeStatus::Cancelled, "cancelled"),
        ] {
            let valor = serde_json::json!(nombre);
            assert_eq!(serde_json::to_value(estado).unwrap(), valor);
            assert_eq!(serde_json::from_value::<OutcomeStatus>(valor).unwrap(), estado);
        }
    }

    #[test]
    fn modo_y_rol_son_opcionales_y_se_conservan() {
        let mut delegado: DelegateRequest = serde_json::from_value(serde_json::json!({
            "text": "Revisa el módulo"
        })).unwrap();
        let valor = serde_json::to_value(&delegado).unwrap();
        assert!(valor.get("mode").is_none());
        assert!(valor.get("role").is_none());
        delegado.mode = Some("async".into());
        delegado.role = Some("review".into());
        let valor = serde_json::to_value(&delegado).unwrap();
        assert_eq!(valor["mode"], "async");
        assert_eq!(valor["role"], "review");
        assert_eq!(serde_json::from_value::<DelegateRequest>(valor).unwrap(), delegado);

        let mut mensaje: PromptRequest = serde_json::from_value(serde_json::json!({
            "session": "s1", "text": "Continúa"
        })).unwrap();
        assert!(serde_json::to_value(&mensaje).unwrap().get("mode").is_none());
        mensaje.mode = Some("wait".into());
        let valor = serde_json::to_value(&mensaje).unwrap();
        assert_eq!(valor["mode"], "wait");
        assert_eq!(serde_json::from_value::<PromptRequest>(valor).unwrap(), mensaje);
    }

    #[test]
    fn un_resultado_de_ejemplo_deserializa() {
        let texto = r#"{"session":"s1","backend":"codex","status":"timeout","text":"hola","hint":"sigue","elapsed_s":51}"#;
        let r: Outcome = serde_json::from_str(texto).unwrap();
        assert_eq!(r.status, OutcomeStatus::Timeout);
        assert_eq!(r.session, "s1");
        assert!(r.permissions.is_empty(), "un hub viejo no manda permisos");
    }

    #[test]
    fn un_hijo_pegado_llega_con_su_estado_y_su_hint() {
        let texto = r#"{"session":"s1","backend":"codex","status":"stalled","text":"","hint":"córtalo con atic_cancel","elapsed_s":900}"#;
        let r: Outcome = serde_json::from_str(texto).unwrap();
        assert_eq!(r.status, OutcomeStatus::Stalled);
        assert_eq!(r.hint.as_deref(), Some("córtalo con atic_cancel"));
        assert_eq!(serde_json::to_value(&r).unwrap()["status"], "stalled");
    }

    #[test]
    fn un_permiso_pendiente_llega_con_id_y_lo_que_quiere_hacer() {
        let texto = r#"{"session":"s1","backend":"codex","status":"permission_required","text":"","hint":"contesta","elapsed_s":3,"permissions":[{"id":"p1","tool":"Bash","description":"correr ls","input":"{\"command\":\"ls\"}"}]}"#;
        let r: Outcome = serde_json::from_str(texto).unwrap();
        assert_eq!(r.status, OutcomeStatus::PermissionRequired);
        assert_eq!(r.permissions[0].id, "p1");
        assert_eq!(r.permissions[0].input, r#"{"command":"ls"}"#);
    }

    #[test]
    fn el_pedido_de_permiso_viaja_en_el_formato_del_hub() {
        let pedido = PermissionRequest {
            session: "s1".into(),
            permission_id: None,
            decision: PermissionAnswer::AllowAlways,
            message: None,
            from: Some("external:claude-code:1".into()),
        };
        let v = serde_json::to_value(&pedido).unwrap();
        assert_eq!(v["decision"], "allow_always");
        assert!(v.get("permissionId").is_none(), "sin id se omite");
        assert_eq!(v["from"], "external:claude-code:1");
    }

    #[test]
    fn los_campos_nuevos_viajan_con_los_nombres_del_contrato() {
        let pedido = DelegateRequest {
            backend: "auto".into(),
            kind: None,
            cwd: None,
            text: "implementa x".into(),
            mode: None,
            role: None,
            permission_mode: None,
            model: None,
            effort: None,
            label: None,
            isolation: Some("worktree".into()),
            owns: Some(vec!["apps/atic/src/code/git*.rs".into()]),
            base: Some("main".into()),
            keep: Some(true),
            integrate: Some("auto".into()),
            parent: None,
            depth: 0,
            root: None,
            host: None,
            account: None,
            wait_s: None,
        };
        let v = serde_json::to_value(&pedido).unwrap();
        assert_eq!(v["isolation"], "worktree");
        assert_eq!(v["owns"], serde_json::json!(["apps/atic/src/code/git*.rs"]));
        assert_eq!(v["base"], "main");
        assert_eq!(v["keep"], true);
        assert_eq!(v["integrate"], "auto");
        assert_eq!(serde_json::from_value::<DelegateRequest>(v).unwrap(), pedido);

        let apertura = SpawnRequest {
            backend: "codex".into(),
            cwd: None,
            model: None,
            effort: None,
            permission_mode: None,
            label: None,
            isolation: Some("shared".into()),
            owns: None,
            base: None,
            keep: None,
            integrate: Some("manual".into()),
            parent: None,
            depth: 0,
            root: None,
            host: None,
            account: None,
        };
        let v = serde_json::to_value(&apertura).unwrap();
        assert_eq!(v["isolation"], "shared");
        assert_eq!(v["integrate"], "manual");
        assert!(v.get("owns").is_none());
        assert_eq!(serde_json::from_value::<SpawnRequest>(v).unwrap(), apertura);
    }

    #[test]
    fn la_cuenta_viaja_solo_si_se_pide() {
        let pedido: DelegateRequest = serde_json::from_value(serde_json::json!({ "text": "hola" })).unwrap();
        assert!(pedido.account.is_none());
        let pedido: DelegateRequest = serde_json::from_value(serde_json::json!({ "text": "hola", "account": "trabajo" })).unwrap();
        assert_eq!(pedido.account.as_deref(), Some("trabajo"));
        let v = serde_json::to_value(&pedido).unwrap();
        assert_eq!(v["account"], "trabajo");
        let apertura: SpawnRequest = serde_json::from_value(serde_json::json!({ "backend": "codex", "account": "t" })).unwrap();
        assert_eq!(apertura.account.as_deref(), Some("t"));
        assert!(serde_json::to_value(&SpawnRequest { account: None, ..apertura }).unwrap().get("account").is_none());
    }

    #[test]
    fn sin_campos_nuevos_el_pedido_es_el_de_antes() {
        // Compatibilidad con hubs viejos: lo no dicho no viaja.
        let pedido: DelegateRequest = serde_json::from_value(serde_json::json!({
            "text": "Revisa el módulo"
        })).unwrap();
        assert!(pedido.isolation.is_none());
        assert!(pedido.owns.is_none());
        assert!(pedido.base.is_none());
        assert!(pedido.keep.is_none());
        assert!(pedido.integrate.is_none());
        let v = serde_json::to_value(&pedido).unwrap();
        for campo in ["isolation", "owns", "base", "keep", "integrate"] {
            assert!(v.get(campo).is_none(), "{campo} no viaja si no se dice");
        }
    }

    #[test]
    fn los_pedidos_nuevos_viajan_en_snake_case() {
        let v = serde_json::to_value(&IntegrateRequest {
            sessions: Some(vec!["s1".into()]),
            message: Some("junta todo".into()),
            resolve_conflicts: Some(false),
        }).unwrap();
        assert_eq!(v["sessions"], serde_json::json!(["s1"]));
        assert_eq!(v["message"], "junta todo");
        assert_eq!(v["resolve_conflicts"], false);

        let v = serde_json::to_value(&DiscardRequest {
            sessions: vec!["s1".into()],
            delete_branch: Some(true),
            remove_worktree: None,
            force: None,
        }).unwrap();
        assert_eq!(v["sessions"], serde_json::json!(["s1"]));
        assert_eq!(v["delete_branch"], true);
        assert!(v.get("remove_worktree").is_none());

        let v = serde_json::to_value(&WorktreesRequest { sessions: None }).unwrap();
        assert!(v.get("sessions").is_none(), "sin filtro no viaja");
        let v = serde_json::to_value(&IntegrationStatusRequest { parent: None }).unwrap();
        assert!(v.get("parent").is_none());
    }
}
