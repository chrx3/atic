//! Varias cuentas por proveedor (Claude Code, Codex, agy) en Atic Code.
//!
//! La cuenta «de siempre» es implícita (id `"default"`, sin env): no toca el
//! disco ni el llavero. Las cuentas extra viven en
//! `<datos de Atic>/accounts/<proveedor>/<id>` (ver `crate::paths`): cada una
//! con su carpeta de configuración (`CLAUDE_CONFIG_DIR` / `CODEX_HOME`).
//! agy no tiene carpeta: una sola sesión activa en el llavero; cambiar de
//! cuenta es guardar el item activo como `atic:agy:<id>` y restaurar el elegido.
//!
//! Este módulo es lógica pura + disco/llavero, sin gpui: la UI (fase B) lo usa
//! desde Ajustes y el selector de cuenta. `resolve` fija la prioridad
//! (explícita > chat > proyecto > predeterminada > de siempre).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Los proveedores con varias cuentas. OpenCode, Cursor y Grok siguen con una.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountProvider {
    Claude,
    Codex,
    Agy,
}

impl AccountProvider {
    /// El id de carpeta y de config (`"claude"`, `"codex"`, `"agy"`).
    pub fn id(self) -> &'static str {
        match self {
            AccountProvider::Claude => "claude",
            AccountProvider::Codex => "codex",
            AccountProvider::Agy => "agy",
        }
    }

    /// El proveedor de un id de config o CLI (`None` si no tiene multicuenta).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(AccountProvider::Claude),
            "codex" => Some(AccountProvider::Codex),
            "agy" | "antigravity" => Some(AccountProvider::Agy),
            _ => None,
        }
    }

    /// El proveedor de un CLI de chat (`None` es Claude).
    pub fn from_cli(cli: Option<&str>) -> Self {
        match cli.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "codex" => AccountProvider::Codex,
            "agy" | "antigravity" => AccountProvider::Agy,
            _ => AccountProvider::Claude,
        }
    }

    /// La variable de entorno que aísla la cuenta (`None` es agy: va por llavero).
    pub fn env_var(self) -> Option<&'static str> {
        match self {
            AccountProvider::Claude => Some("CLAUDE_CONFIG_DIR"),
            AccountProvider::Codex => Some("CODEX_HOME"),
            AccountProvider::Agy => None,
        }
    }
}

/// Una cuenta extra de un proveedor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentAccount {
    /// De qué proveedor es.
    pub provider: AccountProvider,
    /// Id corto (`"personal"`, `"trabajo"`). `"default"` es la de siempre.
    pub id: String,
    /// El nombre que se ve en la UI.
    pub name: String,
    /// Carpeta propia (`None` es la de siempre, sin env).
    pub dir: Option<PathBuf>,
    /// La que se usa si el chat y el proyecto no dicen otra.
    pub default: bool,
    /// Lo compartido con la cuenta principal por symlinks (nombres de
    /// `SHARED_CLAUDE` / `SHARED_CODEX`).
    pub share: Vec<String>,
}

impl Default for AccountProvider {
    fn default() -> Self {
        AccountProvider::Claude
    }
}

impl Default for AgentAccount {
    fn default() -> Self {
        Self { provider: AccountProvider::Claude, id: String::new(), name: String::new(), dir: None, default: false, share: Vec::new() }
    }
}

impl AgentAccount {
    /// La cuenta «de siempre»: sin carpeta ni env.
    pub fn implicit() -> Self {
        Self { provider: AccountProvider::Claude, id: "default".into(), name: String::new(), dir: None, default: true, share: Vec::new() }
    }

    /// ¿Es la de siempre (sin carpeta propia)?
    pub fn is_implicit(&self) -> bool {
        self.dir.is_none() || self.id == "default"
    }
}

/// Lo que el diálogo «Agregar cuenta» ofrece compartir con la principal (Claude).
pub const SHARED_CLAUDE: &[&str] = &["settings.json", "CLAUDE.md", "skills", "agents", "plugins", "commands"];
/// Lo mismo para Codex.
pub const SHARED_CODEX: &[&str] = &["config.toml", "AGENTS.md", "prompts"];
/// Tope de `session_accounts` (id de sesión → cuenta): sesiones viejas fuera.
pub const SESSION_ACCOUNTS_CAP: usize = 500;

/// Un id válido: corto, sin rutas ni espacios (para nombre de carpeta).
pub fn is_valid_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 64
        && !id.contains(['/', '\\', ' ', '.', ':'])
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// El id seguro para una carpeta a partir de un nombre (`"Mi cuenta"` → `"mi-cuenta"`).
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if c == '-' || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "cuenta".to_string() } else { out }
}

/// La raíz de las cuentas extra de un proveedor (`.../accounts/<proveedor>`).
pub fn accounts_root(provider: AccountProvider) -> Option<PathBuf> {
    Some(crate::paths::atic_data_dir()?.join("accounts").join(provider.id()))
}

/// La carpeta de una cuenta extra (`.../accounts/<proveedor>/<id>`).
pub fn account_dir(provider: AccountProvider, id: &str) -> Option<PathBuf> {
    if !is_valid_id(id) || id == "default" {
        return None;
    }
    Some(accounts_root(provider)?.join(id))
}

/// Las cuentas extra en disco (id → carpeta), ordenadas.
pub fn installed_account_dirs(provider: AccountProvider) -> Vec<(String, PathBuf)> {
    let Some(root) = accounts_root(provider) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&root) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            is_valid_id(&name).then(|| (name, p))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Las carpetas de configuración de Claude que hay que recorrer (la de siempre
/// más las de cada cuenta extra con dir): para el notch, `link.rs` y el historial.
pub fn claude_config_dirs(extra: &[AgentAccount]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::paths::home().map(PathBuf::from) {
        dirs.push(home.join(".claude"));
    }
    for account in extra.iter().filter(|a| a.id != "default") {
        if let Some(dir) = account.dir.clone().or_else(|| account_dir(AccountProvider::Claude, &account.id).and_then(|d| d.is_dir().then_some(d))) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    for (_, dir) in installed_account_dirs(AccountProvider::Claude) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Lo mismo para Codex (`~/.codex` más cada `CODEX_HOME` extra).
pub fn codex_home_dirs(extra: &[AgentAccount]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::paths::home().map(PathBuf::from) {
        dirs.push(home.join(".codex"));
    }
    for account in extra.iter().filter(|a| a.id != "default") {
        if let Some(dir) = account.dir.clone().or_else(|| account_dir(AccountProvider::Codex, &account.id).and_then(|d| d.is_dir().then_some(d))) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    for (_, dir) in installed_account_dirs(AccountProvider::Codex) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// El env que aísla una cuenta (`CLAUDE_CONFIG_DIR` / `CODEX_HOME`; agy va por
/// llavero y no tiene env). La de siempre no aporta nada.
pub fn env_for(provider: AccountProvider, account: &AgentAccount) -> Vec<(String, String)> {
    let (Some(var), Some(dir)) = (provider.env_var(), account.dir.clone()) else { return Vec::new() };
    if account.is_implicit() {
        return Vec::new();
    }
    vec![(var.to_string(), dir.to_string_lossy().into_owned())]
}

/// El env de la cuenta que rige un chat (para `params["env"]` y los procesos).
/// `project` es la cuenta fijada en el proyecto, `default_id` la predeterminada.
pub fn env_for_chat(provider: AccountProvider, chat_account: Option<&str>, project: Option<&str>, accounts: &[AgentAccount]) -> Vec<(String, String)> {
    let Some(id) = resolve(provider, None, chat_account, project, accounts) else { return Vec::new() };
    if id == "default" {
        return Vec::new();
    }
    let account = accounts.iter().find(|a| a.id == id);
    let dir = account.and_then(|a| a.dir.clone()).or_else(|| account_dir(provider, &id));
    match (provider.env_var(), dir) {
        (Some(var), Some(dir)) => vec![(var.to_string(), dir.to_string_lossy().into_owned())],
        _ => Vec::new(),
    }
}

/// Qué cuenta rige: explícita > chat > proyecto > predeterminada > de siempre.
/// Devuelve el id (`"default"` es la implícita). Pura, sin I/O.
pub fn resolve(provider: AccountProvider, explicit: Option<&str>, chat: Option<&str>, project: Option<&str>, accounts: &[AgentAccount]) -> Option<String> {
    let _ = provider;
    let clean = |v: Option<&str>| v.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(id) = clean(explicit) {
        return Some(id);
    }
    if let Some(id) = clean(chat) {
        return Some(id);
    }
    if let Some(id) = clean(project) {
        return Some(id);
    }
    if let Some(def) = accounts.iter().find(|a| a.default).map(|a| a.id.clone()).filter(|id| !id.is_empty()) {
        return Some(def);
    }
    Some("default".to_string())
}

/// Junta el env de la cuenta con el que ya trae `params["env"]` (el del worktree
/// del hijo): no se pisa entre sí. Los valores son texto.
pub fn merge_env_into(params: &mut serde_json::Value, extra: &[(String, String)]) {
    if extra.is_empty() {
        return;
    }
    let obj = params.get_mut("env").and_then(|v| v.as_object_mut());
    match obj {
        Some(map) => {
            for (name, value) in extra {
                map.insert(name.clone(), serde_json::Value::String(value.clone()));
            }
        }
        None => {
            let mut map = serde_json::Map::new();
            for (name, value) in extra {
                map.insert(name.clone(), serde_json::Value::String(value.clone()));
            }
            if let Some(obj) = params.as_object_mut() {
                obj.insert("env".to_string(), serde_json::Value::Object(map));
            }
        }
    }
}

/// Junta dos envs en memoria (worktree + cuenta), sin pisar de más: la cuenta gana.
pub fn merge_env_vec(mut base: Vec<(String, String)>, extra: &[(String, String)]) -> Vec<(String, String)> {
    for (name, value) in extra {
        if let Some(slot) = base.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value.clone();
        } else {
            base.push((name.clone(), value.clone()));
        }
    }
    base
}

/// Prepara la carpeta de una cuenta: la crea y enlaza lo compartido desde la
/// principal (`~/.claude` / `~/.codex`). Cada entrada de `share` es opcional:
/// lo que falte en la principal se salta. En Windows, donde el symlink pide
/// permiso, se copia o se usa junction (dirs) como respaldo.
pub fn prepare_dir(provider: AccountProvider, account: &AgentAccount) -> Result<PathBuf, String> {
    let dir = account.dir.clone().or_else(|| account_dir(provider, &account.id)).ok_or_else(|| "id de cuenta inválido".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("no se pudo crear la carpeta de la cuenta: {e}"))?;
    let home = crate::paths::home().map(PathBuf::from).ok_or_else(|| "sin carpeta del usuario".to_string())?;
    let base = match provider {
        AccountProvider::Claude => home.join(".claude"),
        AccountProvider::Codex => home.join(".codex"),
        AccountProvider::Agy => return Ok(dir),
    };
    for name in &account.share {
        let from = base.join(name);
        let to = dir.join(name);
        if to.exists() || to.is_symlink() || !from.exists() {
            continue;
        }
        if let Err(e) = link_or_copy(&from, &to) {
            tracing::warn!(origen = %from.display(), destino = %to.display(), %e, "cuentas: no se pudo compartir, se sigue sin eso");
        }
    }
    Ok(dir)
}

fn link_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if from.is_dir() {
            // Junction como respaldo si el symlink pide permiso de admin.
            if std::os::windows::fs::symlink_dir(from, to).is_ok() {
                return Ok(());
            }
            return junction_or_copy(from, to);
        }
        if std::os::windows::fs::symlink_file(from, to).is_ok() {
            return Ok(());
        }
        std::fs::copy(from, to).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(from, to)
    }
}

#[cfg(windows)]
fn junction_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    // `mklink /J`: sin permiso de symlink igual deja una unión de directorios.
    let status = std::process::Command::new("cmd").args(["/C", "mklink", "/J", &to.to_string_lossy(), &from.to_string_lossy()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    if status.is_ok_and(|s| s.success()) {
        return Ok(());
    }
    copy_dir(from, to)
}

#[cfg(windows)]
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if src.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// El `.credentials.json` de una carpeta de Claude (siempre archivo, nunca el
/// llavero: el nombre del item del llavero para otra `CLAUDE_CONFIG_DIR` no
/// está verificado —probablemente `Claude Code-credentials-<8 hex de sha256(dir)>`—
/// así que la cuota por cuenta se lee de `<dir>/.credentials.json`).
pub fn claude_credentials_path(dir: &Path) -> PathBuf {
    dir.join(".credentials.json")
}

/// El `auth.json` de un `CODEX_HOME`.
pub fn codex_auth_path(home: &Path) -> PathBuf {
    home.join("auth.json")
}

// --- Correo y plan por cuenta (fixtures sintéticos en los tests) ---

/// Lo que se sabe de una cuenta de Claude (`claude auth status` con su env).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeIdentity {
    pub email: Option<String>,
    pub plan: Option<String>,
    pub org: Option<String>,
    pub signed_in: bool,
}

/// `claude auth status` en JSON: `loggedIn`, a veces `email`, `subscriptionType` y `orgName`.
pub fn parse_claude_identity(text: &str) -> Option<ClaudeIdentity> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let v: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let signed_in = v.get("loggedIn")?.as_bool()?;
    let email = v.get("email").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    let plan = v.get("subscriptionType").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    let org = v.get("orgName").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    Some(ClaudeIdentity { email, plan, org, signed_in })
}

/// Lo que se sabe de una cuenta de Codex (`$CODEX_HOME/auth.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexIdentity {
    pub email: Option<String>,
    pub plan: Option<String>,
}

/// El `auth.json` de Codex: `tokens.id_token` es un JWT (sin verificar) con
/// `email` y `https://api.openai.com/auth`.chatgpt_plan_type.
pub fn parse_codex_identity(text: &str) -> Option<CodexIdentity> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let id_token = v.pointer("/tokens/id_token").and_then(|v| v.as_str()).or_else(|| v.get("id_token").and_then(|v| v.as_str()))?;
    let payload = jwt_payload(id_token)?;
    let email = payload.get("email").and_then(|v| v.as_str()).filter(|s| s.contains('@')).map(str::to_string);
    let plan = payload
        .get("https://api.openai.com/auth")
        .and_then(|v| v.get("chatgpt_plan_type"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if email.is_none() && plan.is_none() {
        return None;
    }
    Some(CodexIdentity { email, plan })
}

/// El correo de una cuenta de agy, del `id_token` del blob del llavero.
pub fn parse_agy_email(blob_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(blob_json).ok()?;
    let id_token = v.get("id_token").and_then(|v| v.as_str())?;
    let payload = jwt_payload(id_token)?;
    payload.get("email").and_then(|v| v.as_str()).filter(|s| s.contains('@')).map(str::to_string)
}

fn jwt_payload(jwt: &str) -> Option<serde_json::Value> {
    use base64::Engine;
    let part = jwt.split('.').nth(1)?;
    let mut padded = part.replace('-', "+").replace('_', "/");
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(padded).ok()?;
    serde_json::from_slice(&bytes).ok()
}

// --- agy: guardar/restaurar el item del llavero por cuenta ---

/// El item guardado de una cuenta de agy (`atic:agy:<id>`).
pub fn agy_saved_item(id: &str) -> String {
    format!("atic:agy:{}", slug(id))
}

/// ¿Se puede cambiar de cuenta de agy con estos procesos vivos? Pura: con un
/// `agy` vivo, no (reescribiría el token por debajo).
pub fn can_switch_agy(process_names: &[&str]) -> bool {
    !process_names.iter().any(|n| n.trim().eq_ignore_ascii_case("agy") || n.trim().ends_with("/agy") || n.trim().ends_with("\\agy"))
}

/// ¿Hay un `agy` vivo ahora mismo? (para avisar antes de cambiar de cuenta).
pub fn agy_has_live_processes() -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist").output().ok().and_then(|o| String::from_utf8(o.stdout).ok()).is_some_and(|t| t.lines().any(|l| l.trim_start().to_ascii_lowercase().starts_with("agy.exe")))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("pgrep").args(["-x", "agy"]).output().map(|o| o.status.success()).unwrap_or(false)
    }
}

/// Guarda el item activo de agy como cuenta `id` (sin borrarlo).
pub fn save_agy_account(id: &str) -> Result<(), String> {
    let current = crate::quota::os_keychain::generic_password(crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE, crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT)
        .ok_or_else(|| "agy no tiene sesión activa que guardar".to_string())?;
    crate::quota::os_keychain::set_generic_password("atic-agy", &agy_saved_item(id), &current).map_err(|e| format!("no se pudo guardar la cuenta de agy: {e}"))?;
    Ok(())
}

/// Restaura la cuenta `id` como item activo (guarda el activo antes, si lo hay).
/// Con un `agy` vivo no se cambia: devolvería el token por debajo.
pub fn restore_agy_account(id: &str) -> Result<(), String> {
    if agy_has_live_processes() {
        return Err("hay un agy abierto: ciérralo antes de cambiar de cuenta".to_string());
    }
    let saved = crate::quota::os_keychain::generic_password("atic-agy", &agy_saved_item(id)).ok_or_else(|| "esa cuenta de agy no tiene sesión guardada".to_string())?;
    // El activo se conserva como su propia cuenta si se sabe cuál es (mejor no perderlo).
    if let Some(current) = crate::quota::os_keychain::generic_password(crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE, crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT) {
        let _ = crate::quota::os_keychain::set_generic_password("atic-agy", "atic:agy:ultima-activa", &current);
    }
    crate::quota::os_keychain::set_generic_password(crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE, crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT, &saved)
        .map_err(|e| format!("no se pudo activar la cuenta de agy: {e}"))?;
    Ok(())
}

/// Lee el blob guardado de una cuenta de agy (`None` es el item activo).
pub fn agy_blob_for(account: Option<&str>) -> Option<String> {
    match account.filter(|s| !s.trim().is_empty() && *s != "default") {
        None => crate::quota::os_keychain::generic_password(crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE, crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT),
        Some(id) => crate::quota::os_keychain::generic_password("atic-agy", &agy_saved_item(id)),
    }
}

// --- Cuentas guardadas en Configs (la fase B les pone UI) ---

/// Las cuentas de un proveedor en la lista guardada.
pub fn accounts_of<'a>(all: &'a [AgentAccount], provider: AccountProvider, configured_dirs: &HashMap<String, PathBuf>) -> Vec<AgentAccount> {
    let _ = configured_dirs;
    all.iter().filter(|a| a.provider == provider).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn el_slug_sirve_de_carpeta() {
        assert_eq!(slug("Mi Cuenta 1"), "mi-cuenta-1");
        assert_eq!(slug("  Trabajo/Personal "), "trabajo-personal");
        assert_eq!(slug(""), "cuenta");
        assert!(is_valid_id("trabajo-1"));
        assert!(!is_valid_id("con espacios"));
        assert!(!is_valid_id("con/barra"));
        assert!(!is_valid_id("default.."));
    }

    #[test]
    fn la_prioridad_es_explicita_chat_proyecto_predeterminada() {
        let accounts = vec![
            AgentAccount { provider: AccountProvider::Claude, id: "a".into(), name: "A".into(), dir: None, default: false, share: vec![] },
            AgentAccount { provider: AccountProvider::Claude, id: "b".into(), name: "B".into(), dir: None, default: true, share: vec![] },
        ];
        let p = AccountProvider::Claude;
        assert_eq!(resolve(p, Some("x"), Some("a"), Some("b"), &accounts).as_deref(), Some("x"));
        assert_eq!(resolve(p, None, Some("a"), Some("b"), &accounts).as_deref(), Some("a"));
        assert_eq!(resolve(p, None, None, Some("a"), &accounts).as_deref(), Some("a"));
        assert_eq!(resolve(p, None, None, None, &accounts).as_deref(), Some("b"));
        assert_eq!(resolve(p, None, None, None, &[]).as_deref(), Some("default"));
    }

    #[test]
    fn el_env_aisla_por_carpeta_y_la_de_siempre_no_aporta() {
        let p = AccountProvider::Claude;
        let extra = AgentAccount { provider: AccountProvider::Claude, id: "trabajo".into(), name: "Trabajo".into(), dir: Some(PathBuf::from("/tmp/cfg-trabajo")), default: false, share: vec![] };
        assert_eq!(env_for(p, &extra), vec![("CLAUDE_CONFIG_DIR".to_string(), "/tmp/cfg-trabajo".to_string())]);
        assert!(env_for(p, &AgentAccount::implicit()).is_empty());
        let agy = AgentAccount { provider: AccountProvider::Agy, id: "x".into(), name: "X".into(), dir: Some(PathBuf::from("/tmp/agy")), default: false, share: vec![] };
        assert!(env_for(AccountProvider::Agy, &agy).is_empty(), "agy va por llavero, sin env");
    }

    #[test]
    fn juntar_env_no_pisa_el_del_worktree() {
        let mut params = json!({ "env": { "CARGO_TARGET_DIR": "/tmp/t" } });
        merge_env_into(&mut params, &[("CLAUDE_CONFIG_DIR".to_string(), "/tmp/c".to_string())]);
        assert_eq!(params["env"]["CARGO_TARGET_DIR"], json!("/tmp/t"));
        assert_eq!(params["env"]["CLAUDE_CONFIG_DIR"], json!("/tmp/c"));
        let mut params = json!({});
        merge_env_into(&mut params, &[("CODEX_HOME".to_string(), "/tmp/h".to_string())]);
        assert_eq!(params["env"]["CODEX_HOME"], json!("/tmp/h"));
    }

    #[test]
    fn claude_auth_status_trae_correo_y_plan() {
        let text = r#"{"loggedIn":true,"authMethod":"oauth","email":"ana@example.com","subscriptionType":"max","orgName":"Acme"}"#;
        let id = parse_claude_identity(text).unwrap();
        assert!(id.signed_in);
        assert_eq!(id.email.as_deref(), Some("ana@example.com"));
        assert_eq!(id.plan.as_deref(), Some("max"));
        assert_eq!(id.org.as_deref(), Some("Acme"));
        assert!(parse_claude_identity(r#"{"loggedIn":false}"#).unwrap().signed_in == false);
        assert!(parse_claude_identity("sin json").is_none());
    }

    fn jwt_con(payload: serde_json::Value) -> String {
        use base64::Engine;
        let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_string(&payload).unwrap());
        format!("eyJhbGciOiJub25lIn0.{enc}.firma")
    }

    #[test]
    fn codex_auth_json_trae_correo_y_plan_del_jwt() {
        // Fixture sintético: JWT sin firmar, solo para decodificar el payload.
        let jwt = jwt_con(json!({ "email": "codex@example.com", "https://api.openai.com/auth": { "chatgpt_plan_type": "plus" } }));
        let text = json!({ "tokens": { "id_token": jwt } }).to_string();
        let id = parse_codex_identity(&text).unwrap();
        assert_eq!(id.email.as_deref(), Some("codex@example.com"));
        assert_eq!(id.plan.as_deref(), Some("plus"));
        assert!(parse_codex_identity(r#"{"tokens":{}}"#).is_none());
    }

    #[test]
    fn agy_saca_el_correo_del_id_token() {
        let jwt = jwt_con(json!({ "email": "agy@example.com" }));
        let blob = json!({ "token": { "access_token": "x" }, "id_token": jwt }).to_string();
        assert_eq!(parse_agy_email(&blob).as_deref(), Some("agy@example.com"));
        assert!(parse_agy_email(r#"{"token":{}}"#).is_none());
    }

    #[test]
    fn con_agy_vivo_no_se_cambia() {
        assert!(!can_switch_agy(&["agy", "pill"]));
        assert!(!can_switch_agy(&["/usr/local/bin/agy"]));
        assert!(can_switch_agy(&["pill", "node"]));
        assert!(can_switch_agy(&[]));
        assert_eq!(agy_saved_item("Trabajo Uno"), "atic:agy:trabajo-uno");
    }

    #[test]
    fn prepare_dir_crea_y_enlaza_lo_que_existe() {
        let root = std::env::temp_dir().join(format!("pill-accounts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // No toca el HOME real: solo se verifica la creación de la carpeta.
        let dir = root.join("accounts").join("claude").join("t1");
        let account = AgentAccount { provider: AccountProvider::Claude, id: "t1".into(), name: "T1".into(), dir: Some(dir.clone()), default: false, share: vec![] };
        // Sin HOME no falla la creación aunque no haya nada que enlazar.
        let _ = prepare_dir(AccountProvider::Agy, &account).unwrap();
        assert!(dir.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
