// Copiado de `src-tauri/src/agents/grok_usage.rs` (Atic) sin cambios de
// lógica: solo las rutas entre módulos. Si Atic lo cambia, copiar de nuevo.

//! Cupos de la cuenta Grok (CLI `grok login`).
//!
//! El TUI los muestra con `/usage`. Atic lee el mismo endpoint que usa ese
//! comando: `GET https://cli-chat-proxy.grok.com/v1/billing?format=credits`,
//! autenticado con el bearer de `~/.grok/auth.json`. Solo se lee: si el
//! token venció, la tarjeta lo dice y lo renueva el CLI al usarse. Renovarlo
//! acá rotaba el `refresh_token` y podía dejar al CLI con uno inválido.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

const BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const EXPIRY_SKEW_SECS: i64 = 60;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GrokUsageWindow {
    pub kind: String,
    pub percent: f64,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GrokAccountUsage {
    pub windows: Vec<GrokUsageWindow>,
    pub plan: Option<String>,
    pub fetched_at: i64,
}

pub fn auth_path() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("GROK_HOME") {
        let home = home.trim();
        if !home.is_empty() {
            return Some(PathBuf::from(home).join("auth.json"));
        }
    }
    let home = crate::paths::home().map(std::ffi::OsString::from).or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".grok").join("auth.json"))
}

pub fn detected() -> bool {
    let Some(path) = auth_path() else {
        return false;
    };
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    session_from_auth(&root).is_some()
}

#[derive(Debug, Clone)]
struct GrokSession {
    key: String,
    expires_at: Option<DateTime<Utc>>,
}

pub fn fetch_account_usage() -> Result<GrokAccountUsage, String> {
    let path = auth_path().ok_or_else(|| crate::i18n::t("pill.quota.grok.noDir").to_string())?;
    let text =
        fs::read_to_string(&path).map_err(|e| crate::i18n::tf("pill.quota.grok.authRead", &[("e", &e)]))?;
    let root: Value =
        serde_json::from_str(&text).map_err(|_| crate::i18n::t("pill.quota.grok.authUnreadable").to_string())?;
    let session =
        session_from_auth(&root).ok_or_else(|| crate::i18n::t("pill.quota.grok.noSession").to_string())?;
    if session.expired() {
        return Err(crate::i18n::t("pill.quota.grok.sessionExpired").to_string());
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| crate::i18n::tf("pill.quota.grok.httpClient", &[("e", &e)]))?;

    call_billing(&client, &session.key)
}

impl GrokSession {
    fn expired(&self) -> bool {
        let Some(when) = self.expires_at else {
            return false;
        };
        when.timestamp() <= Utc::now().timestamp() + EXPIRY_SKEW_SECS
    }
}

/// Elige la entrada OIDC más nueva. Las claves son URLs `https://auth.x.ai::uuid`.
fn session_from_auth(root: &Value) -> Option<GrokSession> {
    let obj = root.as_object()?;
    let mut best: Option<(String, &Value, i64)> = None;
    for (slot, entry) in obj {
        if !entry.is_object() {
            continue;
        }
        let stamp = entry
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp())
            .or_else(|| {
                entry
                    .get("create_time")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.timestamp())
            })
            .unwrap_or(0);
        if best.as_ref().is_none_or(|(_, _, s)| stamp >= *s) {
            best = Some((slot.clone(), entry, stamp));
        }
    }
    let (_, entry, _) = best?;
    let key = entry
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some(GrokSession {
        key,
        expires_at: entry
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc)),
    })
}

fn call_billing(
    client: &reqwest::blocking::Client,
    token: &str,
) -> Result<GrokAccountUsage, String> {
    let resp = client
        .get(BILLING_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("x-xai-token-auth", "xai-grok-cli")
        .header("Accept", "application/json")
        .send()
        .map_err(|e| crate::i18n::tf("pill.quota.grok.queryFailed", &[("e", &e)]))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(crate::i18n::t("pill.quota.grok.sessionExpired").to_string());
    }
    if !status.is_success() {
        return Err(crate::i18n::tf("pill.quota.grok.apiStatus", &[("status", &status)]));
    }
    parse_billing_body(&text)
}

fn parse_billing_body(text: &str) -> Result<GrokAccountUsage, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|_| crate::i18n::t("pill.quota.grok.unreadable").to_string())?;
    let config = root.get("config").unwrap_or(&root);
    let percent = config
        .get("creditUsagePercent")
        .and_then(Value::as_f64)
        .ok_or_else(|| crate::i18n::t("pill.quota.grok.noWeekly").to_string())?;
    let resets = config
        .pointer("/currentPeriod/end")
        .or_else(|| config.get("billingPeriodEnd"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(GrokAccountUsage {
        windows: vec![GrokUsageWindow {
            kind: "weekly".into(),
            percent: percent.clamp(0.0, 100.0),
            resets_at: resets,
        }],
        plan: None,
        fetched_at: Utc::now().timestamp_millis(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsea_el_cupo_semanal() {
        let body = r#"{
            "config": {
                "currentPeriod": {
                    "type": "USAGE_PERIOD_TYPE_WEEKLY",
                    "end": "2026-09-27T10:46:52.856Z"
                },
                "creditUsagePercent": 46.0
            }
        }"#;
        let usage = parse_billing_body(body).unwrap();
        assert_eq!(usage.windows.len(), 1);
        assert_eq!(usage.windows[0].kind, "weekly");
        assert!((usage.windows[0].percent - 46.0).abs() < 1e-6);
        assert_eq!(
            usage.windows[0].resets_at.as_deref(),
            Some("2026-09-27T10:46:52.856Z")
        );
    }

    #[test]
    fn elige_la_entrada_oidc_mas_nueva() {
        let root = serde_json::json!({
            "https://auth.x.ai::old": {
                "key": "old-key",
                "expires_at": "2020-01-01T00:00:00Z"
            },
            "https://auth.x.ai::new": {
                "key": "new-key",
                "refresh_token": "rt",
                "expires_at": "2030-01-01T00:00:00Z",
                "oidc_issuer": "https://auth.x.ai"
            }
        });
        let session = session_from_auth(&root).unwrap();
        assert_eq!(session.key, "new-key");
        assert!(!session.expired());
    }

    #[test]
    fn la_sesion_vencida_no_se_renueva() {
        let root = serde_json::json!({
            "https://auth.x.ai::a": { "key": "k", "expires_at": "2020-01-01T00:00:00Z" }
        });
        assert!(session_from_auth(&root).unwrap().expired());
    }
}
