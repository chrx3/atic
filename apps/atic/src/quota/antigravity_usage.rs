//! Uso / cupos de la cuenta Antigravity (CLI `agy`).
//!
//! La fuente real es `POST daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary`:
//! devuelve `groups[].buckets[]` con `bucketId` (p. ej. `gemini-weekly`,
//! `3p-weekly`, `3p-5h`), `window` (`weekly` o `5h`), `remainingFraction`
//! (1 = intacto), `resetTime` y `disabled`. El porcentaje que pinta la pill
//! es USADO = (1 − remainingFraction) × 100.
//!
//! `POST cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels` (por
//! modelo, `quotaInfo { remainingFraction, resetTime }`) solo queda como
//! respaldo: en ese host la nube puede devolver RELLENO (100 % para todo con
//! reinicio a 7 días exactos) mientras la summary dice otra cosa. Lo que venga
//! de ahí se marca `approximate` y la tarjeta lo avisa, sin etiqueta de ventana.
//!
//! # De dónde sale el token
//!
//! `agy` guarda su OAuth en el keyring nativo; en Windows es el Credential
//! Manager, entrada genérica `gemini:antigravity`, con un JSON
//! `{ token: { access_token, refresh_token, expiry }, auth_method }` (a veces
//! con BOM). En macOS es el llavero `gemini` / `antigravity`, a menudo
//! envuelto en `go-keyring-base64:`. Si el access token venció, se refresca
//! con Google OAuth y se escribe de vuelta: si no, el hover solo vería Agy
//! cuando el CLI acaba de correr.
//!
//! # Ventanas
//!
//! Cada bucket de la summary ya es una ventana de su grupo (los nombres
//! oficiales salen del `displayName`: «Gemini Models», «Claude and GPT
//! models»). Acá se reducen a `gemini` y `claude+GPT`; la ventana viaja tal
//! cual (`5h`, `weekly` o vacía) y `quota.rs` la mapea a `kind`/minutos.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

const MODELS_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels";
/// La summary con ventanas reales. En `cloudcode-pa` la nube devuelve relleno
/// (todo al 100 % con reinicio a 7 días exactos); en `daily` sale lo real.
const SUMMARY_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Client id público del CLI Gemini / Antigravity. El `id_token` trae el mismo.
const FALLBACK_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
/// UA con la forma del cliente oficial (`antigravity/<ver> <so>/<arch>`).
const USER_AGENT: &str = "antigravity/1.1.23 windows/amd64";
/// Con este UA la summary trae los dos grupos (Gemini y Claude+GPT); con el
/// de arriba omite el grupo Gemini. Confirmado el 30-nov-2026.
const SUMMARY_USER_AGENT: &str = "antigravity/cli/1.5.8";
/// Entrada del Credential Manager donde `agy` guarda su OAuth.
#[cfg(windows)]
const CRED_TARGET: &str = "gemini:antigravity";
/// Skew antes de considerar el access token vencido.
const EXPIRY_SKEW_MS: i64 = 60_000;

/// Una ventana de un grupo de modelos, cruda.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupWindow {
    /// `gemini` o `claude+GPT` (así, listo para que la vista lo capitalice).
    pub group: String,
    /// Ventana real del bucket (`5h`, `weekly`): vacía si la fuente no la trae.
    pub window: String,
    /// Porcentaje ya consumido, 0..=100.
    pub used_percent: f64,
    /// RFC3339 UTC del reinicio, si la API lo manda.
    pub resets_at: Option<String>,
}

/// Snapshot de cupos de la cuenta, listo para `quota.rs`.
#[derive(Debug, Clone, Serialize)]
pub struct AntigravityAccountUsage {
    pub windows: Vec<GroupWindow>,
    /// `true` si viene del respaldo (`fetchAvailableModels`): sin ventana
    /// real y con posible relleno. La tarjeta lo avisa.
    pub approximate: bool,
    /// Epoch ms en que se obtuvo este snapshot.
    pub fetched_at: i64,
}

static LAST_GOOD: OnceLock<Mutex<std::collections::HashMap<String, AntigravityAccountUsage>>> = OnceLock::new();

fn last_good_slot() -> &'static Mutex<std::collections::HashMap<String, AntigravityAccountUsage>> {
    LAST_GOOD.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn last_good_key(account: Option<&str>) -> String {
    account.filter(|s| !s.is_empty() && *s != "default").unwrap_or("active").to_string()
}

fn remember(account: Option<&str>, value: &AntigravityAccountUsage) {
    if let Ok(mut guard) = last_good_slot().lock() {
        guard.insert(last_good_key(account), value.clone());
    }
}

/// Último snapshot bueno. Si la API falla, la pill sigue pintando estas barras.
pub fn last_good() -> Option<AntigravityAccountUsage> {
    last_good_for(None)
}

/// Lo mismo para una cuenta guardada (`None` es la activa).
pub fn last_good_for(account: Option<&str>) -> Option<AntigravityAccountUsage> {
    last_good_slot().lock().ok()?.get(&last_good_key(account)).cloned()
}

/// ¿Hay sesión de `agy` en esta máquina? (credencial en el keyring)
pub fn detected() -> bool {
    read_credential_blob().is_some()
}

/// ¿La cuenta guardada `id` tiene sesión? (fase A).
pub fn detected_for(id: &str) -> bool {
    read_credential_blob_for(Some(id)).is_some()
}

/// Consulta el cupo por grupo de modelos y ventana (semanal y de 5 h).
pub fn fetch_account_usage() -> Result<AntigravityAccountUsage, String> {
    fetch_account_usage_for(None)
}

/// Lo mismo para una cuenta guardada (`None` es la activa). Las guardadas no
/// refrescan ni escriben el llavero: si su token venció, toca activarla (fase B).
pub fn fetch_account_usage_for(account: Option<&str>) -> Result<AntigravityAccountUsage, String> {
    let result = fetch_account_usage_uncached_for(account);
    if let Ok(ref value) = result {
        remember(account, value);
    }
    result
}

fn fetch_account_usage_uncached() -> Result<AntigravityAccountUsage, String> {
    fetch_account_usage_uncached_for(None)
}

fn fetch_account_usage_uncached_for(account: Option<&str>) -> Result<AntigravityAccountUsage, String> {
    let raw = read_credential_raw_for(account)
        .ok_or_else(|| crate::i18n::t("pill.quota.agy.noSession").to_string())?;
    if account.is_some_and(|s| !s.is_empty() && s != "default") {
        return fetch_readonly(&raw);
    }
    let blob = decode_keyring_blob(&raw)
        .ok_or_else(|| crate::i18n::t("pill.quota.agy.credUnreadable").to_string())?;
    let mut root = parse_credential_json(&blob)?;

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.httpClient", &[("e", &e)]))?;

    let mut token = match live_access_token(&root) {
        Ok(token) => token,
        Err(_) => refresh_google_token(&client, &mut root, &raw)?,
    };

    let mut summary = call_summary(&client, &token);
    if let Err(err) = &summary {
        if err.contains("401") || err.contains("403") {
            token = refresh_google_token(&client, &mut root, &raw)?;
            summary = call_summary(&client, &token);
        }
    }
    match summary {
        Ok(usage) => Ok(usage),
        // Respaldo sin ventana real: la tarjeta lo avisa («datos aproximados»).
        Err(_) => call_models(&client, &token),
    }
}

/// Cupo de un blob guardado sin tocar el llavero (cuenta inactiva). Si el token
/// venció, se devuelve el motivo: activarla lo renueva (fase B).
fn fetch_readonly(raw: &str) -> Result<AntigravityAccountUsage, String> {
    let blob = decode_keyring_blob(raw).ok_or_else(|| crate::i18n::t("pill.quota.agy.credUnreadable").to_string())?;
    let root = parse_credential_json(&blob)?;
    let token = live_access_token(&root)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.httpClient", &[("e", &e)]))?;
    match call_summary(&client, &token) {
        Ok(usage) => Ok(usage),
        Err(_) => call_models(&client, &token),
    }
}

/// La summary con las ventanas reales (`groups[].buckets[]`).
fn call_summary(
    client: &reqwest::blocking::Client,
    token: &str,
) -> Result<AntigravityAccountUsage, String> {
    let response = client
        .post(SUMMARY_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", SUMMARY_USER_AGENT)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.queryFailed", &[("e", &e)]))?;
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(crate::i18n::tf("pill.quota.agy.apiStatus", &[("status", &status)]));
    }
    if !status.is_success() {
        return Err(crate::i18n::tf("pill.quota.agy.apiStatus", &[("status", &status)]));
    }
    let body: Value = response
        .json()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.unreadable", &[("e", &e)]))?;

    let windows = summary_windows(&body);
    if windows.is_empty() {
        return Err(crate::i18n::t("pill.quota.agy.noModelQuotas").into());
    }
    Ok(AntigravityAccountUsage {
        windows,
        approximate: false,
        fetched_at: Utc::now().timestamp_millis(),
    })
}

fn call_models(
    client: &reqwest::blocking::Client,
    token: &str,
) -> Result<AntigravityAccountUsage, String> {
    let response = client
        .post(MODELS_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.queryFailed", &[("e", &e)]))?;
    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(crate::i18n::tf("pill.quota.agy.apiStatus", &[("status", &status)]));
    }
    if !status.is_success() {
        return Err(crate::i18n::tf("pill.quota.agy.apiStatus", &[("status", &status)]));
    }
    let body: Value = response
        .json()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.unreadable", &[("e", &e)]))?;

    let windows = group_windows(&body);
    if windows.is_empty() {
        return Err(crate::i18n::t("pill.quota.agy.noModelQuotas").into());
    }
    Ok(AntigravityAccountUsage {
        windows,
        // Del respaldo no hay ventana real (y puede ser relleno).
        approximate: true,
        fetched_at: Utc::now().timestamp_millis(),
    })
}

/// Reduce `groups[].buckets[]` de la summary a una ventana por bucket.
///
/// Tolera `groups` a nivel raíz o bajo `response`, y buckets con `disabled`,
/// sin `window` (→ vacía) o sin `resetTime`. Sin `remainingFraction` no hay
/// porcentaje que pintar y el bucket se descarta; lo mismo si está
/// deshabilitado. El porcentaje es USADO = (1 − remainingFraction) × 100:
/// 1 es intacto (0 % usado) y 0 es agotado (100 % usado).
fn summary_windows(body: &Value) -> Vec<GroupWindow> {
    let groups = body
        .get("groups")
        .or_else(|| body.get("response").and_then(|r| r.get("groups")))
        .and_then(Value::as_array);
    let Some(groups) = groups else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    for group in groups {
        let display = group
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for bucket in buckets {
            if bucket
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let Some(remaining) = bucket.get("remainingFraction").and_then(Value::as_f64)
            else {
                continue;
            };
            let bucket_id = bucket
                .get("bucketId")
                .and_then(Value::as_str)
                .unwrap_or("");
            windows.push(GroupWindow {
                group: group_slug(display, bucket_id),
                window: bucket
                    .get("window")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                used_percent: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                resets_at: bucket
                    .get("resetTime")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }
    windows
}

/// El grupo corto de la vista, por el `displayName` oficial del grupo
/// («Gemini Models», «Claude and GPT models»); el `bucketId` (`gemini-*`,
/// `3p-*`) desempata si el nombre viene vacío o cambia.
fn group_slug(display_name: &str, bucket_id: &str) -> String {
    let hay = format!("{display_name} {bucket_id}").to_lowercase();
    if hay.contains("gemini") {
        "gemini".to_string()
    } else if hay.contains("claude") || hay.contains("gpt") || hay.contains("3p") {
        "claude+GPT".to_string()
    } else if !display_name.is_empty() {
        display_name.to_string()
    } else if !bucket_id.is_empty() {
        bucket_id.to_string()
    } else {
        "unknown".to_string()
    }
}

fn parse_credential_json(blob: &str) -> Result<Value, String> {
    serde_json::from_str(blob.trim_start_matches('\u{feff}'))
        .map_err(|_| crate::i18n::t("pill.quota.agy.credUnreadable").to_string())
}

/// El access token del blob del keyring, validando que no esté vencido.
#[cfg(test)] // solo lo ejercitan los tests; la app lee el token por otra vía
fn access_token_from_blob(blob: &str) -> Result<String, String> {
    live_access_token(&parse_credential_json(blob)?)
}

fn live_access_token(root: &Value) -> Result<String, String> {
    let token = root
        .pointer("/token/access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.agy.noAccessToken").to_string())?;
    if token_expired(root) {
        return Err(crate::i18n::t("pill.quota.agy.sessionExpired").to_string());
    }
    Ok(token.to_string())
}

fn token_expired(root: &Value) -> bool {
    let Some(expiry) = root.pointer("/token/expiry").and_then(Value::as_str) else {
        return false;
    };
    let Ok(when) = DateTime::parse_from_rfc3339(expiry) else {
        return false;
    };
    when.with_timezone(&Utc).timestamp_millis() - Utc::now().timestamp_millis() < EXPIRY_SKEW_MS
}

fn refresh_google_token(
    client: &reqwest::blocking::Client,
    root: &mut Value,
    original_raw: &str,
) -> Result<String, String> {
    let refresh = root
        .pointer("/token/refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.agy.sessionExpired").to_string())?
        .to_string();
    let client_id = google_client_id(root);
    let resp = client
        .post(GOOGLE_TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", client_id.as_str()),
        ])
        .send()
        .map_err(|e| crate::i18n::tf("pill.quota.agy.renewFailed", &[("e", &e)]))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        return Err(crate::i18n::t("pill.quota.agy.sessionExpired").into());
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|e| crate::i18n::tf("pill.quota.agy.refreshUnreadable", &[("e", &e)]))?;
    let access = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::i18n::t("pill.quota.agy.refreshNoToken").to_string())?
        .to_string();
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let expiry = (Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339();

    {
        let token_obj = root
            .pointer_mut("/token")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| crate::i18n::t("pill.quota.agy.noTokenObject").to_string())?;
        token_obj.insert("access_token".into(), Value::String(access.clone()));
        token_obj.insert("expiry".into(), Value::String(expiry));
        if let Some(r) = body.get("refresh_token").and_then(Value::as_str) {
            if !r.is_empty() {
                token_obj.insert("refresh_token".into(), Value::String(r.to_string()));
            }
        }
    }
    if let Some(id_token) = body.get("id_token").and_then(Value::as_str) {
        if !id_token.is_empty() {
            if let Some(obj) = root.as_object_mut() {
                obj.insert("id_token".into(), Value::String(id_token.to_string()));
            }
        }
    }
    let _ = persist_credential_blob(root, original_raw);
    Ok(access)
}

fn google_client_id(root: &Value) -> String {
    root.get("id_token")
        .and_then(Value::as_str)
        .and_then(azp_from_jwt)
        .unwrap_or_else(|| FALLBACK_CLIENT_ID.to_string())
}

fn azp_from_jwt(jwt: &str) -> Option<String> {
    use base64::Engine;
    let payload = jwt.split('.').nth(1)?;
    let mut padded = payload.replace('-', "+").replace('_', "/");
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(padded)
        .ok()?;
    let body: Value = serde_json::from_slice(&bytes).ok()?;
    body.get("azp")
        .or_else(|| body.get("aud"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn persist_credential_blob(root: &Value, original_raw: &str) -> Result<(), String> {
    let json = serde_json::to_string(root).map_err(|e| crate::i18n::tf("pill.quota.agy.serialize", &[("e", &e)]))?;
    write_credential_raw(&encode_keyring_blob(&json, original_raw))
}

fn encode_keyring_blob(json: &str, original_raw: &str) -> String {
    let raw = original_raw.trim().trim_start_matches('\u{feff}');
    if raw.starts_with("go-keyring-base64:") {
        use base64::Engine;
        format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(json.as_bytes())
        )
    } else {
        json.to_string()
    }
}

/// Reduce `models` (mapa id → modelo) a las ventanas por grupo.
///
/// Solo el respaldo (`fetchAvailableModels`) la usa: los ids internos
/// (`tab_*`, `chat_*`, …) no entran, solo los que empiezan con el nombre de
/// un grupo conocido, que son los que el TUI también agrupa. Va sin ventana
/// (vacía): `quota.rs` la pinta sin período y la tarjeta la marca aproximada.
fn group_windows(body: &Value) -> Vec<GroupWindow> {
    let Some(models) = body.get("models").and_then(Value::as_object) else {
        return Vec::new();
    };
    // (grupo visible, peor uso, reset de ese peor)
    let mut buckets: Vec<(&'static str, f64, Option<String>)> = Vec::new();
    for (id, model) in models {
        let group = if id.starts_with("gemini") {
            "gemini"
        } else if id.starts_with("claude") || id.starts_with("gpt") {
            "claude+GPT"
        } else {
            continue;
        };
        let Some(quota) = model.get("quotaInfo") else {
            continue;
        };
        let Some(remaining) = quota.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        let used = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0);
        let resets = quota
            .get("resetTime")
            .and_then(Value::as_str)
            .map(str::to_string);
        match buckets.iter_mut().find(|(g, _, _)| *g == group) {
            Some(bucket) => {
                if used > bucket.1 {
                    bucket.1 = used;
                    bucket.2 = resets;
                }
            }
            None => buckets.push((group, used, resets)),
        }
    }
    buckets
        .into_iter()
        .map(|(group, used_percent, resets_at)| GroupWindow {
            group: group.to_string(),
            window: String::new(),
            used_percent,
            resets_at,
        })
        .collect()
}

/// El blob de la credencial, como JSON de `agy`.
///
/// En Windows es Credential Manager (`gemini:antigravity`). En macOS, el
/// llavero `gemini` / `antigravity`. Go a veces lo envuelve en
/// `go-keyring-base64:`.
fn read_credential_blob() -> Option<String> {
    read_credential_blob_for(None)
}

/// El blob de una cuenta (`None` es el item activo).
pub fn read_credential_blob_for(account: Option<&str>) -> Option<String> {
    let raw = read_credential_raw_for(account)?;
    decode_keyring_blob(&raw)
}

/// Quita el envoltorio de `github.com/zalando/go-keyring` si viene.
fn decode_keyring_blob(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_start_matches('\u{feff}');
    const PREFIX: &str = "go-keyring-base64:";
    if let Some(rest) = raw.strip_prefix(PREFIX) {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(rest.trim())
            .ok()?;
        String::from_utf8(bytes).ok()
    } else if raw.starts_with('{') {
        Some(raw.to_string())
    } else {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        text.trim().starts_with('{').then_some(text)
    }
}

/// El blob crudo de una cuenta (`None` es el item activo `gemini:antigravity`).
fn read_credential_raw_for(account: Option<&str>) -> Option<String> {
    match account.filter(|s| !s.is_empty() && *s != "default") {
        None => read_credential_raw(),
        Some(id) => read_saved_credential_raw(id),
    }
}

/// El blob guardado de una cuenta de agy (`atic:agy:<id>`). En Windows, TODO:
/// CredReadW del target guardado (ver `os_keychain::delete_generic_password`).
fn read_saved_credential_raw(id: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        super::os_keychain::generic_password("atic-agy", &crate::code::accounts::agy_saved_item(id))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        None
    }
}

/// El blob de la credencial `gemini:antigravity`, como texto crudo.
#[cfg(windows)]
fn read_credential_raw() -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target: Vec<u16> = OsStr::new(CRED_TARGET)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 || cred.is_null() {
            return None;
        }
        let blob = {
            let c = &*cred;
            if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                None
            } else {
                let bytes =
                    std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                String::from_utf8(bytes.to_vec()).ok()
            }
        };
        CredFree(cred as *mut _);
        blob
    }
}

#[cfg(target_os = "macos")]
fn read_credential_raw() -> Option<String> {
    super::os_keychain::generic_password(
        super::os_keychain::AGY_KEYCHAIN_SERVICE,
        super::os_keychain::AGY_KEYCHAIN_ACCOUNT,
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
fn read_credential_raw() -> Option<String> {
    None
}

fn write_credential_raw(secret: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        super::os_keychain::set_generic_password(
            super::os_keychain::AGY_KEYCHAIN_SERVICE,
            super::os_keychain::AGY_KEYCHAIN_ACCOUNT,
            secret,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = secret;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agrupa_modelos_en_gemini_y_claude_gpt() {
        let body = json!({
            "models": {
                "gemini-3.7-flash-tiered": {
                    "quotaInfo": { "remainingFraction": 0.9292, "resetTime": "2026-09-08T14:22:38Z" }
                },
                "gemini-3.1-pro-high": {
                    "quotaInfo": { "remainingFraction": 0.9292, "resetTime": "2026-09-08T14:22:38Z" }
                },
                "claude-opus-4-6-thinking": {
                    "quotaInfo": { "remainingFraction": 1.0, "resetTime": "2026-09-08T14:31:44Z" }
                },
                "gpt-oss-120b-medium": {
                    "quotaInfo": { "remainingFraction": 0.8, "resetTime": "2026-09-08T14:31:44Z" }
                },
                // Ids internos: no son un grupo del TUI y no entran.
                "tab_flash_lite_preview": {
                    "quotaInfo": { "remainingFraction": 0.1, "resetTime": "2026-09-08T14:00:00Z" }
                }
            }
        });
        let mut windows = group_windows(&body);
        windows.sort_by(|a, b| a.group.cmp(&b.group));
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].group, "claude+GPT");
        // Manda el peor del grupo: GPT-OSS al 20% le gana a Opus al 0%.
        assert!((windows[0].used_percent - 20.0).abs() < 1e-6);
        assert_eq!(windows[1].group, "gemini");
        assert!((windows[1].used_percent - 7.08).abs() < 1e-6);
        assert_eq!(
            windows[1].resets_at.as_deref(),
            Some("2026-09-08T14:22:38Z")
        );
    }

    #[test]
    fn sin_modelos_no_hay_ventanas() {
        assert!(group_windows(&json!({})).is_empty());
        assert!(group_windows(&json!({ "models": {} })).is_empty());
    }

    /// Un modelo sin `quotaInfo` no aporta barra: mostrar 0 % sería inventar
    /// un dato. Los ids internos tampoco entran, aunque traigan cuota.
    #[test]
    fn sin_quota_info_no_hay_barra() {
        let body = json!({
            "models": {
                "gemini-3.7-flash-tiered": {
                    "quotaInfo": { "remainingFraction": 0.9, "resetTime": "2026-09-08T14:22:38Z" }
                },
                "gemini-sin-cuota": {},
                "tab_flash_lite_preview": {
                    "quotaInfo": { "remainingFraction": 0.1, "resetTime": "2026-09-08T14:00:00Z" }
                }
            }
        });
        let windows = group_windows(&body);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].group, "gemini");
        assert!((windows[0].used_percent - 10.0).abs() < 1e-6);
    }

    /// Fixture con la forma real de `retrieveUserQuotaSummary` (cuenta Free,
    /// 30-nov-2026): misma estructura, valores de ejemplo. Ojo: el grupo
    /// Gemini de verdad solo trae el bucket semanal; acá se le suma uno de
    /// 5 h para fijar el mapeo por si aparece.
    fn summary_de_ejemplo() -> Value {
        json!({
            "description": "Within each group, models share a weekly limit and a 5-hour limit.",
            "groups": [
                {
                    "displayName": "Gemini Models",
                    "description": "Models within this group: Gemini 4 Hydrogen, Gemini 3.8 Flash",
                    "buckets": [
                        { "bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining",
                          "window": "weekly", "resetTime": "2026-12-03T14:25:08Z",
                          "remainingFraction": 0.0 },
                        { "bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining",
                          "window": "5h", "remainingFraction": 1.0 }
                    ]
                },
                {
                    "displayName": "Claude and GPT models",
                    "description": "Models within this group: Claude Sonnet 4.6, Claude Opus 4.6, GPT-OSS",
                    "buckets": [
                        { "bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining",
                          "window": "weekly", "resetTime": "2026-12-03T15:00:00Z",
                          "remainingFraction": 0.82249194 },
                        { "bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining",
                          "window": "5h", "remainingFraction": 1.0 }
                    ]
                }
            ]
        })
    }

    #[test]
    fn la_summary_trae_cada_bucket_con_su_ventana_real() {
        let windows = summary_windows(&summary_de_ejemplo());
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].group, "gemini");
        assert_eq!(windows[0].window, "weekly");
        assert!((windows[0].used_percent - 100.0).abs() < 1e-6);
        assert_eq!(
            windows[0].resets_at.as_deref(),
            Some("2026-12-03T14:25:08Z")
        );
        assert_eq!(windows[1].group, "gemini");
        assert_eq!(windows[1].window, "5h");
        assert!((windows[1].used_percent - 0.0).abs() < 1e-6);
        assert!(windows[1].resets_at.is_none());
        assert_eq!(windows[2].group, "claude+GPT");
        assert_eq!(windows[2].window, "weekly");
        assert!((windows[2].used_percent - 17.750806).abs() < 1e-4);
        assert_eq!(windows[3].group, "claude+GPT");
        assert_eq!(windows[3].window, "5h");
        assert!((windows[3].used_percent - 0.0).abs() < 1e-6);
    }

    /// El usado es (1 − remainingFraction) × 100: 1 es intacto, 0 es agotado.
    #[test]
    fn el_usado_sale_de_remaining_fraction() {
        let body = json!({
            "groups": [{
                "displayName": "Gemini Models",
                "buckets": [
                    { "bucketId": "gemini-weekly", "window": "weekly",
                      "remainingFraction": 0.0 },
                    { "bucketId": "gemini-5h", "window": "5h",
                      "remainingFraction": 1.0 }
                ]
            }]
        });
        let windows = summary_windows(&body);
        assert!((windows[0].used_percent - 100.0).abs() < 1e-6);
        assert!((windows[1].used_percent - 0.0).abs() < 1e-6);
    }

    #[test]
    fn los_buckets_deshabilitados_no_pintan() {
        let body = json!({
            "groups": [{
                "displayName": "Claude and GPT models",
                "buckets": [
                    { "bucketId": "3p-weekly", "window": "weekly",
                      "remainingFraction": 0.5 },
                    { "bucketId": "3p-5h", "window": "5h", "disabled": true,
                      "remainingFraction": 1.0 }
                ]
            }]
        });
        let windows = summary_windows(&body);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window, "weekly");
    }

    /// Sin `window` no se inventa período: viaja vacía y `quota.rs` la pinta
    /// como `unknown:<grupo>`, sin minutos.
    #[test]
    fn sin_window_viaja_vacia() {
        let body = json!({
            "groups": [{
                "displayName": "Gemini Models",
                "buckets": [{ "bucketId": "gemini-weekly", "remainingFraction": 0.25 }]
            }]
        });
        let windows = summary_windows(&body);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window, "");
        assert!((windows[0].used_percent - 75.0).abs() < 1e-6);
    }

    /// Sin `remainingFraction` no hay porcentaje que pintar: mejor descartar
    /// el bucket que mostrar un 0 % inventado.
    #[test]
    fn sin_remaining_fraction_no_hay_barra() {
        let body = json!({
            "groups": [{
                "displayName": "Gemini Models",
                "buckets": [
                    { "bucketId": "gemini-weekly", "window": "weekly",
                      "resetTime": "2026-12-03T14:25:08Z" },
                    { "bucketId": "gemini-5h", "window": "5h",
                      "remainingAmount": 100 }
                ]
            }]
        });
        assert!(summary_windows(&body).is_empty());
    }

    #[test]
    fn la_summary_vacia_no_da_ventanas() {
        assert!(summary_windows(&json!({})).is_empty());
        assert!(summary_windows(&json!({ "groups": [] })).is_empty());
        assert!(
            summary_windows(&json!({ "groups": [{ "displayName": "Gemini Models" }] }))
                .is_empty()
        );
    }

    #[test]
    fn tolera_grupos_bajo_response() {
        let body = json!({
            "response": { "groups": [{
                "displayName": "Claude and GPT models",
                "buckets": [{ "bucketId": "3p-5h", "window": "5h",
                              "remainingFraction": 0.4 }]
            }] }
        });
        let windows = summary_windows(&body);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].group, "claude+GPT");
        assert_eq!(windows[0].window, "5h");
        assert!((windows[0].used_percent - 60.0).abs() < 1e-6);
    }

    /// El respaldo (`fetchAvailableModels`) llega sin ventana: `quota.rs` lo
    /// pinta sin período y la tarjeta lo marca aproximado.
    #[test]
    fn el_respaldo_llega_sin_ventana() {
        let body = json!({
            "models": {
                "gemini-3-flash": {
                    "quotaInfo": { "remainingFraction": 0.9, "resetTime": "2026-12-03T14:25:08Z" }
                }
            }
        });
        let windows = group_windows(&body);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].group, "gemini");
        assert_eq!(windows[0].window, "");
    }

    #[test]
    fn el_blob_tolera_bom_y_valida_vencimiento() {
        let vivo = format!(
            "\u{feff}{}",
            json!({
                "token": {
                    "access_token": "tok",
                    "expiry": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
                },
                "auth_method": "consumer"
            })
        );
        assert_eq!(access_token_from_blob(&vivo).as_deref(), Ok("tok"));

        let vencido = json!({
            "token": { "access_token": "tok", "expiry": "2020-01-01T00:00:00Z" }
        })
        .to_string();
        let err = access_token_from_blob(&vencido).unwrap_err();
        assert!(err.contains("venció"), "{err}");

        assert!(access_token_from_blob("no-json").is_err());
    }

    #[test]
    fn go_keyring_base64_se_desenvuelve() {
        use base64::Engine;
        let json = r#"{"token":{"access_token":"tok"}}"#;
        let wrapped = format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(json.as_bytes())
        );
        assert_eq!(decode_keyring_blob(&wrapped).as_deref(), Some(json));
        assert_eq!(decode_keyring_blob(json).as_deref(), Some(json));
        assert_eq!(
            decode_keyring_blob(&base64::engine::general_purpose::STANDARD.encode(json.as_bytes()))
                .as_deref(),
            Some(json)
        );
        assert!(decode_keyring_blob("secreto-opaco").is_none());
        assert_eq!(encode_keyring_blob(json, &wrapped), wrapped);
    }

    #[test]
    fn el_client_id_sale_del_id_token() {
        use base64::Engine;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"azp":"abc.apps.googleusercontent.com","aud":"other"}"#);
        let jwt = format!("eyJhbGciOiJub25lIn0.{payload}.sig");
        assert_eq!(
            azp_from_jwt(&jwt).as_deref(),
            Some("abc.apps.googleusercontent.com")
        );
        let root = json!({ "id_token": jwt });
        assert_eq!(google_client_id(&root), "abc.apps.googleusercontent.com");
        assert_eq!(google_client_id(&json!({})), FALLBACK_CLIENT_ID);
    }
}
