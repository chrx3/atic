// Copiado de `apps/desktop/src-tauri/src/agents/claude_usage.rs` (Atic) sin cambios de
// lógica: solo las rutas entre módulos. Si Atic lo cambia, copiar de nuevo.

//! Uso / cupos de la cuenta Claude (suscripción Pro/Max).
//!
//! El CLI solo muestra esto con `/usage` en una sesión interactiva. Atic lee
//! el mismo endpoint OAuth no documentado que usa el CLI
//! (`GET /api/oauth/usage`) con el token de `~/.claude/.credentials.json`
//! o, en macOS, el llavero `Claude Code-credentials`.
//!
//! Si el access token está vencido o la API responde 401, se refresca una vez
//! (client_id público de Claude Code) y se escribe el token rotado de vuelta
//! preservando el resto del JSON — Claude Code comparte ese archivo o llavero.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::skills::config_dir;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA: &str = "oauth-2025-04-20";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const TOKEN_URL_PRIMARY: &str = "https://platform.claude.com/v1/oauth/token";
const TOKEN_URL_LEGACY: &str = "https://console.anthropic.com/v1/oauth/token";
const FALLBACK_CLI_VERSION: &str = "2.1.223";
/// Skew antes de considerar el access token vencido.
const EXPIRY_SKEW_MS: i64 = 60_000;
/// Evita golpear la API en cada tick del poll del modal (~10–15 s).
const CACHE_TTL: Duration = Duration::from_secs(12);

/// Una ventana de cupo (sesión 5 h, semanal, etc.).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    /// Porcentaje ya consumido, 0..=100.
    pub utilization: f64,
    /// RFC3339 UTC, si la API lo manda.
    pub resets_at: Option<String>,
}

/// Uso extra de pago (créditos opcionales).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraUsage {
    pub is_enabled: bool,
    pub monthly_limit: Option<f64>,
    pub used_credits: Option<f64>,
    pub utilization: Option<f64>,
    pub currency: Option<String>,
}

/// Una ventana semanal de un modelo que no tiene campo propio.
///
/// La API suma modelos —primero Opus, después Sonnet, ahora Fable— y cada uno
/// llega como un `seven_day_<modelo>` nuevo. Con un campo fijo por modelo, cada
/// alta era un parche acá y otro en la vista; recogiéndolos por prefijo, el que
/// venga aparece solo.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelWindow {
    /// Lo que sigue a `seven_day_` en la clave de la API (`opus`, `fable`, …).
    pub model: String,
    #[serde(flatten)]
    pub window: UsageWindow,
}

/// Snapshot de cupos de la cuenta, listo para la UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeAccountUsage {
    pub five_hour: Option<UsageWindow>,
    pub seven_day: Option<UsageWindow>,
    pub seven_day_opus: Option<UsageWindow>,
    pub seven_day_sonnet: Option<UsageWindow>,
    /// Las semanales por modelo que no son Opus ni Sonnet, en orden de la API.
    pub seven_day_models: Vec<ModelWindow>,
    pub extra_usage: Option<ExtraUsage>,
    /// Plan legible (`max`, `pro`, `max 20x`, …) si figura en credenciales.
    pub plan: Option<String>,
    /// Epoch ms en que se obtuvo este snapshot.
    pub fetched_at: i64,
}

struct Cache {
    at: Instant,
    value: Result<ClaudeAccountUsage, String>,
}

/// Caché por carpeta de cuenta: cada `CLAUDE_CONFIG_DIR` tiene su token y su
/// sello, si no una cuenta pisaría a la otra en el poll del modal.
static CACHE: OnceLock<Mutex<std::collections::HashMap<String, Cache>>> = OnceLock::new();

fn cache() -> &'static Mutex<std::collections::HashMap<String, Cache>> {
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn cache_key_for(dir: Option<&Path>) -> String {
    dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Consulta el uso de la cuenta. Cachea ~12 s para el poll del modal.
pub fn fetch_account_usage() -> Result<ClaudeAccountUsage, String> {
    // La cuenta de siempre va sin carpeta: así se busca su archivo y, si no está, el llavero.
    // Con la carpeta por defecto (`~/.claude`) solo se miraba el archivo, que en macOS no existe
    // (la sesión vive en el llavero), y la cuenta principal salía «sin sesión».
    fetch_account_usage_in(None)
}

/// Lo mismo para la carpeta de una cuenta extra: su `<dir>/.credentials.json` o, en macOS,
/// su entrada del llavero (`os_keychain::claude_keychain_service_for`).
pub fn fetch_account_usage_in(dir: Option<&Path>) -> Result<ClaudeAccountUsage, String> {
    let key = cache_key_for(dir);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.get(&key) {
            if c.at.elapsed() < CACHE_TTL {
                return c.value.clone();
            }
        }
    }

    let result = fetch_account_usage_uncached_in(dir);
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, Cache {
            at: Instant::now(),
            value: result.clone(),
        });
    }
    result
}

fn fetch_account_usage_uncached() -> Result<ClaudeAccountUsage, String> {
    fetch_account_usage_uncached_in(None)
}

fn fetch_account_usage_uncached_in(dir: Option<&Path>) -> Result<ClaudeAccountUsage, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| crate::i18n::tf("pill.quota.claude.httpClient", &[("e", &e)]))?;

    let store = cred_store_in(dir);
    let (mut token, plan) = load_access_token(&client, store.as_ref())?;

    match call_usage(&client, &token) {
        Ok(mut usage) => {
            usage.plan = plan.or(usage.plan);
            Ok(usage)
        }
        Err(UsageErr::Unauthorized) => {
            let store = store.ok_or_else(|| {
                crate::i18n::t("pill.quota.claude.noOauthOpen").to_string()
            })?;
            token = refresh_and_persist(&client, &store)?;
            let mut usage = call_usage(&client, &token).map_err(|e| e.to_string())?;
            usage.plan = plan.or(usage.plan);
            Ok(usage)
        }
        Err(UsageErr::Other(msg)) => Err(msg),
    }
}

enum UsageErr {
    Unauthorized,
    Other(String),
}

impl std::fmt::Display for UsageErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsageErr::Unauthorized => {
                write!(f, "{}", crate::i18n::t("pill.quota.claude.sessionExpired"))
            }
            UsageErr::Other(m) => write!(f, "{m}"),
        }
    }
}

fn call_usage(
    client: &reqwest::blocking::Client,
    token: &str,
) -> Result<ClaudeAccountUsage, UsageErr> {
    let resp = client
        .get(USAGE_URL)
        .header(reqwest::header::USER_AGENT, user_agent())
        .header("x-app", "cli")
        .header("anthropic-version", ANTHROPIC_VERSION)
        .header("anthropic-beta", OAUTH_BETA)
        .header("anthropic-dangerous-direct-browser-access", "true")
        .bearer_auth(token)
        .send()
        .map_err(|e| UsageErr::Other(crate::i18n::tf("pill.quota.claude.queryFailed", &[("e", &e)])))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(UsageErr::Unauthorized);
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(UsageErr::Other(
            crate::i18n::t("pill.quota.claude.rateLimited").to_string(),
        ));
    }
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        let hint = body.chars().take(160).collect::<String>();
        let detail = if hint.is_empty() {
            String::new()
        } else {
            format!(": {hint}")
        };
        return Err(UsageErr::Other(crate::i18n::tf(
            "pill.quota.claude.apiStatus",
            &[("status", &status), ("detail", &detail)],
        )));
    }

    let body = resp
        .text()
        .map_err(|e| UsageErr::Other(crate::i18n::tf("pill.quota.claude.unreadable", &[("e", &e)])))?;
    parse_usage_body(&body).map_err(UsageErr::Other)
}

#[derive(Debug, Deserialize)]
struct ApiWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiExtra {
    is_enabled: Option<bool>,
    monthly_limit: Option<f64>,
    used_credits: Option<f64>,
    utilization: Option<f64>,
    currency: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiUsage {
    five_hour: Option<ApiWindow>,
    seven_day: Option<ApiWindow>,
    seven_day_opus: Option<ApiWindow>,
    seven_day_sonnet: Option<ApiWindow>,
    extra_usage: Option<ApiExtra>,
    /// Los topes en su forma nueva: `session`, `weekly_all`, `weekly_scoped`…
    limits: Option<Value>,
    /// Todo lo que la API mande y acá no tenga campo. De aquí salen las
    /// semanales de los modelos nuevos.
    #[serde(flatten)]
    rest: std::collections::BTreeMap<String, serde_json::Value>,
}

fn parse_usage_body(body: &str) -> Result<ClaudeAccountUsage, String> {
    let raw: ApiUsage =
        serde_json::from_str(body).map_err(|e| crate::i18n::tf("pill.quota.claude.badJson", &[("e", &e)]))?;
    let map_win = |w: Option<ApiWindow>| -> Option<UsageWindow> {
        let w = w?;
        // Sin `utilization` no hay ventana que mostrar: pintar 0 % sería
        // inventar un dato donde la API no dijo nada.
        let utilization = w.utilization?;
        Some(UsageWindow {
            utilization: utilization.clamp(0.0, 100.0),
            resets_at: w.resets_at.filter(|s| !s.is_empty()),
        })
    };
    let extra = raw.extra_usage.map(|e| ExtraUsage {
        is_enabled: e.is_enabled.unwrap_or(false),
        monthly_limit: e.monthly_limit,
        used_credits: e.used_credits,
        utilization: e.utilization,
        currency: e.currency,
    });

    // `BTreeMap` ordena por clave, así que el orden es estable entre consultas:
    // las filas no bailan de sitio entre un hover y el siguiente.
    let models = raw
        .rest
        .into_iter()
        .filter_map(|(key, value)| {
            let model = key.strip_prefix("seven_day_")?;
            if model.is_empty() {
                return None;
            }
            let win: ApiWindow = serde_json::from_value(value).ok()?;
            Some(ModelWindow {
                model: model.to_string(),
                window: map_win(Some(win))?,
            })
        })
        .collect::<Vec<_>>();
    let mut models = models;
    // La API nueva manda los topes por modelo en `limits` (`weekly_scoped`
    // con `scope.model.display_name`, así llega Fable) y deja los
    // `seven_day_<modelo>` en null. Se suman los que no vinieron por clave.
    for (model, window) in scoped_limits(raw.limits.as_ref()) {
        let taken = |m: &str| m.eq_ignore_ascii_case(&model);
        let fixed = (taken("opus") && raw.seven_day_opus.is_some()) || (taken("sonnet") && raw.seven_day_sonnet.is_some());
        if !fixed && !models.iter().any(|m| taken(&m.model)) {
            models.push(ModelWindow { model, window });
        }
    }

    let usage = ClaudeAccountUsage {
        five_hour: map_win(raw.five_hour),
        seven_day: map_win(raw.seven_day),
        seven_day_opus: map_win(raw.seven_day_opus),
        seven_day_sonnet: map_win(raw.seven_day_sonnet),
        seven_day_models: models,
        extra_usage: extra,
        plan: None,
        fetched_at: chrono::Utc::now().timestamp_millis(),
    };

    if usage.five_hour.is_none()
        && usage.seven_day.is_none()
        && usage.seven_day_opus.is_none()
        && usage.seven_day_sonnet.is_none()
        && usage.seven_day_models.is_empty()
        && usage.extra_usage.is_none()
    {
        return Err(
            crate::i18n::t("pill.quota.claude.noQuotas").to_string(),
        );
    }
    Ok(usage)
}

/// Los semanales de un modelo dentro de `limits`: `kind = weekly_scoped` y
/// el nombre en `scope.model.display_name` (o `scope.model.id`). Los de
/// sesión y semana general ya llegan por `five_hour` y `seven_day`.
fn scoped_limits(limits: Option<&Value>) -> Vec<(String, UsageWindow)> {
    let Some(list) = limits.and_then(Value::as_array) else { return Vec::new() };
    list.iter()
        .filter(|l| l.get("kind").and_then(Value::as_str) == Some("weekly_scoped"))
        .filter_map(|l| {
            let model = l.pointer("/scope/model")?;
            let name = ["display_name", "id"]
                .iter()
                .find_map(|k| model.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))?;
            let percent = l.get("percent").and_then(Value::as_f64)?;
            let resets_at = l.get("resets_at").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            Some((name.to_string(), UsageWindow { utilization: percent.clamp(0.0, 100.0), resets_at }))
        })
        .collect()
}

pub(crate) fn credentials_path() -> Option<PathBuf> {
    Some(config_dir()?.join(".credentials.json"))
}

/// El `.credentials.json` de una carpeta de cuenta (fase A). Ver `fetch_account_usage_in`.
pub fn credentials_path_in(dir: &Path) -> PathBuf {
    dir.join(".credentials.json")
}

/// ¿La carpeta trae sesión? Solo archivo: el llavero no se adivina (ver fase A).
pub fn detected_in(dir: &Path) -> bool {
    cred_store_in(Some(dir)).is_some()
}

/// Dónde está el OAuth de Claude en esta máquina.
enum ClaudeStore {
    File(PathBuf),
    Keychain { service: String, account: String },
}

impl ClaudeStore {
    fn read(&self) -> Result<String, String> {
        match self {
            Self::File(path) => fs::read_to_string(path)
                .map_err(|e| crate::i18n::tf("pill.quota.claude.credsRead", &[("e", &e)])),
            Self::Keychain { service, account } => super::os_keychain::generic_password(service, account)
            .ok_or_else(|| crate::i18n::t("pill.quota.claude.noKeychainCreds").to_string()),
        }
    }

    fn write_json(&self, root: &Value) -> Result<(), String> {
        match self {
            Self::File(path) => atomic_write_json(path, root),
            Self::Keychain { service, account } => {
                let body = serde_json::to_string(root)
                    .map_err(|e| crate::i18n::tf("pill.quota.claude.credsSerialize", &[("e", &e)]))?;
                super::os_keychain::set_generic_password(service, account, &body)
            }
        }
    }

    fn mtime(&self) -> Option<SystemTime> {
        match self {
            Self::File(path) => fs::metadata(path).and_then(|m| m.modified()).ok(),
            Self::Keychain { .. } => None,
        }
    }
}

/// ¿Hay sesión OAuth de Claude? Archivo (Windows) o llavero (macOS).
pub fn detected() -> bool {
    if std::env::var("CLAUDE_CODE_OAUTH_TOKEN").is_ok_and(|v| !v.trim().is_empty()) {
        return true;
    }
    cred_store().is_some()
}

fn cred_store() -> Option<ClaudeStore> {
    cred_store_in(None)
}

/// El store de una carpeta de cuenta: solo su archivo (ver `fetch_account_usage_in`).
fn cred_store_in(dir: Option<&Path>) -> Option<ClaudeStore> {
    // La carpeta de siempre es la cuenta principal: su sesión puede estar en el llavero.
    let home = crate::paths::home();
    let dir = dir.filter(|d| !crate::code::accounts::is_default_dir(crate::code::accounts::AccountProvider::Claude, d, home.as_deref()));
    if let Some(dir) = dir {
        let path = credentials_path_in(dir);
        if path.is_file() {
            return Some(ClaudeStore::File(path));
        }
        // En macOS la cuenta con carpeta propia guarda la sesión en su propia entrada del llavero.
        let service = super::os_keychain::claude_keychain_service_for(dir)?;
        let account = super::os_keychain::claude_keychain_account()?;
        return super::os_keychain::generic_password(&service, &account).map(|_| ClaudeStore::Keychain { service, account });
    }
    if let Some(path) = credentials_path() {
        if path.is_file() {
            return Some(ClaudeStore::File(path));
        }
    }
    let account = super::os_keychain::claude_keychain_account()?;
    super::os_keychain::generic_password(super::os_keychain::CLAUDE_KEYCHAIN_SERVICE, &account)
        .map(|_| ClaudeStore::Keychain { service: super::os_keychain::CLAUDE_KEYCHAIN_SERVICE.to_string(), account })
}

fn load_access_token(
    client: &reqwest::blocking::Client,
    store: Option<&ClaudeStore>,
) -> Result<(String, Option<String>), String> {
    if let Ok(env_token) = std::env::var("CLAUDE_CODE_OAUTH_TOKEN") {
        let t = env_token.trim().to_string();
        if !t.is_empty() {
            return Ok((t, None));
        }
    }

    let store = store.ok_or_else(|| {
        crate::i18n::t("pill.quota.claude.noOauthTerminal").to_string()
    })?;
    let text = store.read()?;
    let root: Value = serde_json::from_str(&text)
        .map_err(|_| crate::i18n::t("pill.quota.claude.credsUnreadable").to_string())?;
    let oauth = root.get("claudeAiOauth").ok_or_else(|| {
        crate::i18n::t("pill.quota.claude.apiKeyMode").to_string()
    })?;

    let tier_field = |key: &str| -> Option<String> {
        oauth.get(key).and_then(|v| {
            v.as_str().map(str::to_string).or_else(|| {
                v.as_array()
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        })
    };
    // Preferimos el tier fino (`rateLimitTier` / plural); si no, `subscriptionType`.
    let plan = tier_field(concat!("rateLimit", "Tier"))
        .or_else(|| tier_field(concat!("rateLimit", "Tiers")))
        .or_else(|| {
            oauth
                .get("subscriptionType")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .map(|s| prettify_plan(&s));

    let access = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.noAccessToken").to_string())?
        .to_string();

    let expires_at = oauth.get("expiresAt").and_then(as_epoch_ms);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let expiring = expires_at
        .map(|e| e <= now_ms + EXPIRY_SKEW_MS)
        .unwrap_or(false);

    if expiring {
        match refresh_and_persist(client, store) {
            Ok(t) => return Ok((t, plan)),
            Err(e) => {
                // Si el refresh falla pero el token aún no venció del todo, seguir.
                if expires_at.map(|e| e > now_ms).unwrap_or(false) {
                    tracing::warn!("claude usage: refresh falló, se reusa el token: {e}");
                } else {
                    return Err(e);
                }
            }
        }
    }

    Ok((access, plan))
}

fn as_epoch_ms(v: &Value) -> Option<i64> {
    let n = v.as_i64().or_else(|| v.as_u64().map(|u| u as i64))?;
    // ≥ 1e11 → ms; si no, segundos.
    Some(if n >= 100_000_000_000 { n } else { n * 1000 })
}

fn prettify_plan(raw: &str) -> String {
    raw.trim_start_matches("default_")
        .trim_start_matches("claude_")
        .replace('_', " ")
}

fn refresh_and_persist(
    client: &reqwest::blocking::Client,
    store: &ClaudeStore,
) -> Result<String, String> {
    let text = store.read()?;
    let mut root: Value = serde_json::from_str(&text)
        .map_err(|_| crate::i18n::t("pill.quota.claude.refreshUnreadable").to_string())?;
    let oauth = root
        .get("claudeAiOauth")
        .cloned()
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.refreshNoOauth").to_string())?;
    let refresh = oauth
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.noRefreshToken").to_string())?
        .to_string();

    let scopes: Vec<String> = oauth
        .get("scopes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut body = json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh,
        "client_id": CLIENT_ID,
    });
    if !scopes.is_empty() {
        body["scope"] = json!(scopes.join(" "));
    }

    let mtime_before = store.mtime();

    let mut last_err = String::from(crate::i18n::t("pill.quota.claude.refreshFailed"));
    let mut parsed: Option<Value> = None;
    for (i, url) in [TOKEN_URL_PRIMARY, TOKEN_URL_LEGACY].iter().enumerate() {
        let resp = client
            .post(*url)
            .header(reqwest::header::USER_AGENT, user_agent())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .map_err(|e| crate::i18n::tf("pill.quota.claude.refreshOauth", &[("e", &e)]))?;
        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if status.is_success() {
            parsed = Some(
                serde_json::from_str(&text)
                    .map_err(|e| crate::i18n::tf("pill.quota.claude.refreshInvalid", &[("e", &e)]))?,
            );
            break;
        }
        let moved = status.as_u16() == 404 || status.as_u16() == 405;
        last_err = crate::i18n::tf("pill.quota.claude.refreshStatus", &[("status", &status)]);
        if moved && i + 1 < 2 {
            continue;
        }
        if status.as_u16() == 400 || status.as_u16() == 401 {
            return Err(crate::i18n::t("pill.quota.claude.sessionEnded").to_string());
        }
        return Err(last_err);
    }

    let resp = parsed.ok_or(last_err)?;
    let access = resp
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.refreshNoToken").to_string())?
        .to_string();
    let expires_in = resp
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(28_800);
    let expires_ms = chrono::Utc::now().timestamp_millis() + expires_in * 1000;

    // Si Claude Code rotó el archivo mientras pedíamos refresh, no pisar.
    let mtime_after = store.mtime();
    if mtime_changed(mtime_before, mtime_after) {
        // Releer y usar el access token nuevo si ya está.
        if let Ok((t, _)) = load_access_token_no_refresh(store) {
            return Ok(t);
        }
        return Err(crate::i18n::t("pill.quota.claude.credsChanged").to_string());
    }

    let oauth_obj = root
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.noOauthObject").to_string())?;
    oauth_obj.insert("accessToken".into(), json!(access));
    oauth_obj.insert("expiresAt".into(), json!(expires_ms));
    if let Some(r) = resp.get("refresh_token").and_then(Value::as_str) {
        if !r.is_empty() {
            oauth_obj.insert("refreshToken".into(), json!(r));
        }
    }
    if let Some(sc) = resp.get("scope").and_then(Value::as_str) {
        let list: Vec<&str> = sc.split_whitespace().collect();
        if !list.is_empty() {
            oauth_obj.insert("scopes".into(), json!(list));
        }
    }

    store.write_json(&root)?;
    Ok(access)
}

fn load_access_token_no_refresh(store: &ClaudeStore) -> Result<(String, Option<String>), String> {
    let text = store.read()?;
    let root: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let oauth = root.get("claudeAiOauth").ok_or(crate::i18n::t("pill.quota.claude.noOauth"))?;
    let access = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(crate::i18n::t("pill.quota.claude.noToken"))?
        .to_string();
    Ok((access, None))
}

fn mtime_changed(before: Option<SystemTime>, after: Option<SystemTime>) -> bool {
    match (before, after) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

fn atomic_write_json(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| crate::i18n::t("pill.quota.claude.noCredsDir").to_string())?;
    let tmp = parent.join(format!(".credentials.{}.tmp", std::process::id()));
    let body =
        serde_json::to_string_pretty(value).map_err(|e| crate::i18n::tf("pill.quota.claude.credsSerialize", &[("e", &e)]))?;
    fs::write(&tmp, body.as_bytes()).map_err(|e| crate::i18n::tf("pill.quota.claude.credsTemp", &[("e", &e)]))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        crate::i18n::tf("pill.quota.claude.credsUpdate", &[("e", &e)])
    })?;
    Ok(())
}

fn user_agent() -> String {
    static UA: OnceLock<String> = OnceLock::new();
    UA.get_or_init(|| {
        let ver = detect_claude_version().unwrap_or_else(|| FALLBACK_CLI_VERSION.to_string());
        format!("claude-cli/{ver} (external, cli)")
    })
    .clone()
}

fn detect_claude_version() -> Option<String> {
    let (prog, prefix) = super::exe::launcher("claude")?;
    let mut cmd = std::process::Command::new(prog);
    for a in prefix {
        cmd.arg(a);
    }
    let out = cmd.arg("-v").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // "2.1.223 (Claude Code)" → "2.1.223"
    text.split_whitespace()
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La API suma una ventana por modelo nuevo. Aparecen sin tocar nada.
    #[test]
    fn recoge_las_semanales_de_modelos_nuevos() {
        let body = r#"{
            "five_hour": { "utilization": 56.0 },
            "seven_day": { "utilization": 62.0 },
            "seven_day_fable": { "utilization": 50.0, "resets_at": "2026-09-02T07:00:00Z" }
        }"#;
        let u = parse_usage_body(body).unwrap();
        assert_eq!(u.seven_day_models.len(), 1);
        assert_eq!(u.seven_day_models[0].model, "fable");
        assert_eq!(u.seven_day_models[0].window.utilization, 50.0);
        // Las que tienen campo propio no se cuentan dos veces.
        assert!(u.seven_day_models.iter().all(|m| m.model != "opus"));
    }

    /// La forma nueva: Fable llega solo en `limits`, con su nombre en el scope.
    #[test]
    fn recoge_los_semanales_por_modelo_de_limits() {
        let body = r#"{
            "five_hour": { "utilization": 15.0 },
            "seven_day": { "utilization": 44.0 },
            "seven_day_opus": null,
            "seven_day_omelette": null,
            "limits": [
                { "kind": "session", "percent": 15, "scope": null },
                { "kind": "weekly_all", "percent": 44, "scope": null },
                { "kind": "weekly_scoped", "percent": 3, "resets_at": "2026-11-03T00:00:00+00:00",
                  "scope": { "model": { "id": null, "display_name": "Fable" }, "surface": null } }
            ]
        }"#;
        let u = parse_usage_body(body).unwrap();
        assert_eq!(u.seven_day_models.len(), 1);
        assert_eq!(u.seven_day_models[0].model, "Fable");
        assert_eq!(u.seven_day_models[0].window.utilization, 3.0);
        assert_eq!(u.seven_day_models[0].window.resets_at.as_deref(), Some("2026-11-03T00:00:00+00:00"));
        // Si también viene por clave, no se cuenta dos veces.
        let both = body.replace(r#""seven_day_opus": null"#, r#""seven_day_fable": { "utilization": 3.0 }"#);
        assert_eq!(parse_usage_body(&both).unwrap().seven_day_models.len(), 1);
    }

    /// Un `seven_day_*` que no sea una ventana no puede romper el resto.
    #[test]
    fn ignora_lo_que_no_sea_una_ventana() {
        let body = r#"{
            "five_hour": { "utilization": 10.0 },
            "seven_day_algo": "texto",
            "seven_day_": { "utilization": 1.0 }
        }"#;
        let u = parse_usage_body(body).unwrap();
        assert!(u.seven_day_models.is_empty());
        assert_eq!(u.five_hour.as_ref().unwrap().utilization, 10.0);
    }

    /// Una ventana sin `utilization` no es un 0 %: es que la API no dijo nada
    /// y no se muestra. Solo `seven_day` trae dato en este cuerpo.
    #[test]
    fn ventana_sin_utilization_no_inventa_cero() {
        let body = r#"{
            "five_hour": {},
            "seven_day": { "utilization": 40.0, "resets_at": "2026-08-10T12:00:00Z" }
        }"#;
        let u = parse_usage_body(body).unwrap();
        assert!(u.five_hour.is_none(), "sin utilization no hay ventana");
        assert_eq!(u.seven_day.as_ref().unwrap().utilization, 40.0);
    }

    /// Si ninguna ventana trae `utilization`, no hay cupo que mostrar (y no
    /// una fila de ceros inventados).
    #[test]
    fn sin_utilization_en_ninguna_ventana_es_error() {
        let body = r#"{
            "five_hour": {},
            "seven_day": {},
            "seven_day_opus": null
        }"#;
        assert!(parse_usage_body(body).is_err());
    }

    #[test]
    fn parse_usage_typical() {
        let body = r#"{
            "five_hour": { "utilization": 12.5, "resets_at": "2026-08-06T22:00:00Z" },
            "seven_day": { "utilization": 40.0, "resets_at": "2026-08-10T12:00:00Z" },
            "seven_day_opus": null,
            "seven_day_sonnet": { "utilization": 5.0, "resets_at": "2026-08-10T12:00:00Z" },
            "extra_usage": { "is_enabled": false }
        }"#;
        let u = parse_usage_body(body).unwrap();
        assert_eq!(u.five_hour.as_ref().unwrap().utilization, 12.5);
        assert!(u.seven_day_opus.is_none());
        assert!(!u.extra_usage.unwrap().is_enabled);
    }

    #[test]
    fn epoch_ms_detection() {
        assert_eq!(
            as_epoch_ms(&json!(1_759_700_000_000_i64)),
            Some(1_759_700_000_000)
        );
        assert_eq!(
            as_epoch_ms(&json!(1_759_700_000_i64)),
            Some(1_759_700_000_000)
        );
    }

    #[test]
    fn prettify() {
        assert_eq!(prettify_plan("default_claude_max_20x"), "max 20x");
        assert_eq!(prettify_plan("pro"), "pro");
    }
}
