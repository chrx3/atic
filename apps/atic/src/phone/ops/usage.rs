//! La cuota y el uso de los agentes (`usage.*`).
//! Contrato: `docs/CONTRATO_AGENTES_CELULAR.md`.
//!
//! Solo lo que el PC ya sabe: lo que la pill o Atic Code consultaron la última vez
//! (`quota::saved_overview`, que comparten los dos procesos) y lo que Codex deja en sus
//! archivos de sesión. Pedirlo no sale a la red ni gasta cuota.

use serde_json::{json, Value};

use super::{Needs, OpError, OpResult, OpSpec};
use crate::quota::{self, AgentQuota};

/// Lo que atiende este módulo. Una operación entra aquí recién cuando funciona: con estar
/// en la lista ya se anuncia al celular.
pub const OPS: &[OpSpec] = &[("usage.get", Needs::Nothing)];

pub async fn run(_device: &str, op: &str, _input: Value) -> OpResult {
    if op != "usage.get" {
        return Err(OpError::bad_request());
    }
    tokio::task::spawn_blocking(|| report(&freshest(known()), chrono::Utc::now().timestamp_millis(), &account_names()))
        .await
        .map_err(|_| OpError::failed(crate::i18n::t("pill.phone.op.usage.failed")))
}

fn known() -> Vec<AgentQuota> {
    let saved = quota::saved_overview().map(|o| o.agents).unwrap_or_default();
    // Lo que este proceso tenga en memoria, por si no se alcanzó a guardar.
    let memory = quota::cached_overview().map(|o| o.agents).unwrap_or_default();
    saved.into_iter().chain(memory).chain(quota::codex_from_disk()).collect()
}

/// De cada agente y cuenta, el dato más nuevo que traiga algo.
fn freshest(rows: Vec<AgentQuota>) -> Vec<AgentQuota> {
    let mut out: Vec<AgentQuota> = Vec::new();
    for row in rows.into_iter().filter(|r| !r.windows.is_empty() || r.plan.is_some()) {
        let score = |r: &AgentQuota| (!r.windows.is_empty(), r.fetched_at);
        match out.iter_mut().find(|o| o.agent == row.agent && o.account == row.account) {
            Some(known) if score(&row) > score(known) => *known = row,
            Some(_) => {}
            None => out.push(row),
        }
    }
    out.sort_by(|a, b| (order(&a.agent), &a.account).cmp(&(order(&b.agent), &b.account)));
    out
}

/// El orden de la pill, con su nombre.
const PROVIDERS: [(&str, &str); 6] =
    [("claude", "Claude"), ("codex", "Codex"), ("opencode", "OpenCode"), ("cursor-agent", "Cursor"), ("agy", "Antigravity"), ("grok", "Grok")];

fn order(agent: &str) -> usize {
    PROVIDERS.iter().position(|(id, _)| *id == agent).unwrap_or(PROVIDERS.len())
}

/// (agente, id de cuenta) → el nombre que le puso la persona.
fn account_names() -> Vec<(String, String, String)> {
    let configs = crate::code::config::Configs::load();
    configs.accounts.iter().map(|a| (a.provider.id().to_string(), a.id.clone(), a.name.clone())).collect()
}

fn report(rows: &[AgentQuota], now_ms: i64, names: &[(String, String, String)]) -> Value {
    let providers: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut name = PROVIDERS.iter().find(|(id, _)| *id == row.agent).map_or(row.agent.as_str(), |(_, name)| name).to_string();
            let mut id = row.agent.clone();
            if let Some(account) = &row.account {
                let label = names.iter().find(|(agent, key, _)| *agent == row.agent && key == account).map_or(account, |(_, _, label)| label);
                name = format!("{name} · {label}");
                id = format!("{id}:{account}");
            }
            // Una ventana que ya se renovó dejó de valer: su porcentaje era de la anterior.
            let windows: Vec<Value> = row
                .windows
                .iter()
                .filter(|w| w.resets_at.is_none_or(|at| at > now_ms))
                .map(|w| {
                    let mut window = json!({ "id": w.kind, "label": crate::usage::window_label(&w.kind, w.minutes), "usedPercent": w.used_percent });
                    if let Some(at) = w.resets_at {
                        window["resetsAtMs"] = json!(at);
                    }
                    window
                })
                .collect();
            let mut provider = json!({ "id": id, "name": name, "windows": windows });
            if let Some(plan) = &row.plan {
                provider["plan"] = json!(plan);
            }
            if let Some(at) = row.fetched_at {
                provider["updatedMs"] = json!(at);
            }
            provider
        })
        .collect();
    json!({ "providers": providers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::QuotaWindow;

    fn row(agent: &str, account: Option<&str>, at: i64, used: &[(&str, f64, Option<i64>)]) -> AgentQuota {
        AgentQuota {
            agent: agent.into(),
            account: account.map(str::to_string),
            plan: None,
            windows: used.iter().map(|(kind, percent, resets)| QuotaWindow { kind: kind.to_string(), minutes: None, used_percent: *percent, resets_at: *resets }).collect(),
            spend: None,
            fetched_at: Some(at),
            error: None,
        }
    }

    #[test]
    fn de_cada_cuenta_va_lo_mas_nuevo_y_en_el_orden_de_la_pill() {
        let rows = vec![
            row("codex", None, 5, &[("primary", 1.0, None)]),
            row("claude", None, 10, &[("5h", 10.0, None)]),
            row("claude", None, 20, &[("5h", 30.0, None)]),
            // Más nueva pero vacía (falló): no tapa las barras.
            row("claude", None, 30, &[]),
            row("claude", Some("pega"), 1, &[("5h", 80.0, None)]),
        ];
        let out = freshest(rows);
        let seen: Vec<(&str, Option<&str>, f64)> = out.iter().map(|r| (r.agent.as_str(), r.account.as_deref(), r.windows[0].used_percent)).collect();
        assert_eq!(seen, [("claude", None, 30.0), ("claude", Some("pega"), 80.0), ("codex", None, 1.0)]);
    }

    #[test]
    fn lo_que_ve_el_celular_sigue_el_contrato_y_bota_lo_vencido() {
        let mut claude = row("claude", Some("pega"), 7, &[("5h", 40.0, Some(2_000)), ("7d", 90.0, Some(500))]);
        claude.plan = Some("max".into());
        let out = report(&[claude], 1_000, &[("claude".into(), "pega".into(), "La pega".into())]);
        let provider = &out["providers"][0];
        assert_eq!(provider["id"], "claude:pega");
        assert_eq!(provider["name"], "Claude · La pega");
        assert_eq!(provider["plan"], "max");
        assert_eq!(provider["updatedMs"], 7);
        let windows = provider["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!((windows[0]["id"].as_str(), windows[0]["usedPercent"].as_f64(), windows[0]["resetsAtMs"].as_i64()), (Some("5h"), Some(40.0), Some(2_000)));
        assert!(!windows[0]["label"].as_str().unwrap().is_empty());
        assert_eq!(report(&[], 1_000, &[]), json!({ "providers": [] }));
    }
}
