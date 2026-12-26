// Copiado de `apps/desktop/src-tauri/src/agents/quota.rs` (Atic): el uso de
// cada agente. Sin cambios de lógica; las rutas entre módulos, ajustadas.
//! Los cupos de todos los agentes, en una sola forma.
//!
//! # Por qué unificar
//!
//! Cada proveedor cuenta distinto: Claude manda porcentajes con fecha RFC3339,
//! Codex manda porcentajes con segundos Unix, OpenCode manda porcentajes con
//! otra fecha RFC3339, y Cursor manda `autoPercentUsed` / `apiPercentUsed`
//! (los mismos % que su dashboard). La pill no puede aprenderse cuatro formatos
//! para dibujar cuatro barras: pinta [`AgentQuota`] y nada más.
//!
//! Esa traducción vive acá y no en la vista porque es donde se puede probar.
//! «¿Un `resets_at` en segundos se convirtió bien a milisegundos?» se contesta
//! con un test; mirando la pill, no.
//!
//! # Qué NO hace
//!
//! No inventa cupos. Cursor llega con `windows` (Auto / API) cuando el
//! dashboard las publica, y con `spend` solo si hay on-demand de verdad.
//! Sumar el valor de lista de los eventos y pintarlo como barra sería mentir.
//!
//! # Frescura
//!
//! `fetched_at` es de cada agente, no del conjunto: Codex se lee del disco y
//! puede ser de hace horas, mientras los otros tres se acaban de consultar. Un
//! solo sello para los cuatro escondería justo eso.


pub mod antigravity_usage;
pub mod claude_usage;
pub mod codex_usage;
pub mod cursor_usage;
/// Encontrar los CLIs: el mismo código que Atic (`atic_agents::exe`).
pub use atic_agents::exe;
pub mod grok_usage;
pub mod opencode_usage;
pub mod os_keychain;

/// Lo que los lectores de Atic toman de otros módulos suyos (`skills`,
/// `watch_codex`, `watch_opencode`), con el mismo código.
pub mod skills {
    use std::path::PathBuf;

    /// Dónde guarda Claude Code su configuración (`CLAUDE_CONFIG_DIR` gana).
    pub(crate) fn config_dir() -> Option<PathBuf> {
        if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
            let dir = dir.trim();
            if !dir.is_empty() {
                return Some(PathBuf::from(dir));
            }
        }
        let home = crate::paths::home().map(|h| h.to_string_lossy().into_owned()).ok_or(std::env::VarError::NotPresent).or_else(|_| std::env::var("HOME")).ok()?;
        Some(PathBuf::from(home).join(".claude"))
    }
}

pub mod watch_codex {
    use std::path::PathBuf;

    pub fn sessions_root() -> Option<PathBuf> {
        crate::paths::home().map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| PathBuf::from(h).join(".codex").join("sessions"))
    }
}

pub mod watch_opencode {
    use std::path::PathBuf;

    pub fn db_path() -> Option<PathBuf> {
        crate::paths::home().map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| PathBuf::from(h).join(".local").join("share").join("opencode").join("opencode.db"))
    }
}

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Cuánto vale un snapshot antes de volver a salir a la red.
///
/// La pill lo pide en cada apertura del hover, que con el mouse yendo y
/// viniendo son varias por minuto. Los cupos se mueven por turno de agente,
/// no por segundo, así que un minuto de caché no envejece nada visible y
/// evita golpear cuatro APIs por cada paso del puntero.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Una ventana de cupo ya normalizada.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Identificador crudo de la ventana (`5h`, `weekly`, `primary`, …).
    /// Se traduce en la vista, que es donde vive el idioma.
    pub kind: String,
    /// Largo de la ventana en minutos, si el proveedor lo dice.
    pub minutes: Option<u64>,
    /// Porcentaje ya consumido, 0..=100.
    pub used_percent: f64,
    /// Epoch ms del reinicio. Normalizado: cada proveedor lo manda distinto.
    pub resets_at: Option<i64>,
}

/// Consumo on-demand, sin techo conocido. Hoy solo Cursor, y solo si cobra extra.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSpend {
    pub cents: f64,
    /// Epoch ms en que se reinicia la cuenta del período.
    pub period_end: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuota {
    /// Mismo id que usa el catálogo de agentes (`claude`, `codex`,
    /// `opencode`, `agy`, `grok`, `cursor-agent`).
    pub agent: String,
    /// La cuenta (`None` es la de siempre). Una fila por cuenta (fase A).
    #[serde(default)]
    pub account: Option<String>,
    pub plan: Option<String>,
    /// Vacío = este proveedor no publica cupo (o Cursor cayó al fallback).
    pub windows: Vec<QuotaWindow>,
    /// Presente solo cuando no hay cupo que mostrar.
    pub spend: Option<QuotaSpend>,
    /// Epoch ms del dato. Puede ser viejo: Codex se lee del disco.
    pub fetched_at: Option<i64>,
    /// Por qué esta fila no trae datos. Se muestra en la fila, no oculta.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaOverview {
    pub agents: Vec<AgentQuota>,
    pub fetched_at: i64,
}

struct Cache {
    at: Instant,
    stamp: u64,
    value: QuotaOverview,
}

static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<Cache>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Snapshot de los cupos de los agentes detectados en esta máquina.
///
/// `force` salta la caché: es para el botón de refrescar, no para el poll.
/// Lo último que se consultó, aunque esté vencido: para dibujar algo al tiro mientras se
/// vuelve a preguntar.
pub fn cached_overview() -> Option<QuotaOverview> {
    cache().lock().ok().and_then(|guard| guard.as_ref().map(|hit| hit.value.clone()))
}

pub fn fetch_overview(force: bool) -> QuotaOverview {
    let stamp = sources_stamp();
    if !force {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.as_ref() {
            if hit.at.elapsed() < CACHE_TTL && hit.stamp == stamp {
                return hit.value.clone();
            }
        }
    }

    let value = collect();
    keep_on_disk(&value.agents, true);
    if let Ok(mut guard) = cache().lock() {
        *guard = Some(Cache {
            at: Instant::now(),
            stamp,
            value: value.clone(),
        });
    }
    value
}

/// La cuota de una sola cuenta de un agente, sin consultar a los demás (`None`: no hay sesión o
/// ese agente no la publica). Bloquea: nunca en el hilo de la interfaz.
pub fn fetch_one(agent: &str, account: &str) -> Option<AgentQuota> {
    let found = fetch_one_row(agent, account);
    if let Some(row) = &found {
        keep_on_disk(std::slice::from_ref(row), false);
    }
    found
}

fn fetch_one_row(agent: &str, account: &str) -> Option<AgentQuota> {
    use crate::code::accounts::{installed_account_dirs, AccountProvider};
    let dir_of = |provider| installed_account_dirs(provider).into_iter().find(|(id, _)| id == account).map(|(_, dir)| dir);
    match agent {
        "claude" if account.is_empty() => claude_usage::detected().then(claude_quota),
        "claude" => dir_of(AccountProvider::Claude).map(|dir| claude_quota_in(account.to_string(), dir)),
        "codex" if account.is_empty() => codex_usage::detected().then(codex_quota),
        "codex" => dir_of(AccountProvider::Codex).map(|dir| codex_quota_in(account.to_string(), dir)),
        "agy" if account.is_empty() => antigravity_usage::detected().then(|| antigravity_quota_for_account(None)),
        "agy" => antigravity_usage::detected_for(account).then(|| antigravity_quota_for(account.to_string())),
        "opencode" => opencode_usage::detected().then(opencode_quota),
        "cursor-agent" => cursor_usage::detected().then(cursor_quota),
        "grok" => grok_usage::detected().then(grok_quota),
        _ => None,
    }
}

/// Donde queda lo último consultado. La pill y Atic Code son procesos distintos en macOS: lo
/// que midió uno lo lee el otro de aquí (`usage.get` del celular). Solo porcentajes, plan y
/// horas: ni credenciales ni los motivos de error.
const SAVED_FILE: &str = "quota-overview.json";

/// Lo guardado por cualquiera de los procesos. No sale a la red.
pub fn saved_overview() -> Option<QuotaOverview> {
    read_saved(&crate::paths::file(SAVED_FILE)?)
}

fn read_saved(path: &std::path::Path) -> Option<QuotaOverview> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn keep_on_disk(rows: &[AgentQuota], complete: bool) {
    if let Some(path) = crate::paths::file(SAVED_FILE) {
        keep_in(&path, rows, complete);
    }
}

/// Anota `rows` sobre lo guardado. `complete`: son todos los agentes con sesión, así que los
/// que no vienen se olvidan. Una consulta que falló no borra las barras que ya había.
fn keep_in(path: &std::path::Path, rows: &[AgentQuota], complete: bool) {
    let before = read_saved(path).map(|saved| saved.agents).unwrap_or_default();
    let same = |a: &AgentQuota, b: &AgentQuota| a.agent == b.agent && a.account == b.account;
    let mut agents: Vec<AgentQuota> = if complete {
        Vec::new()
    } else {
        before.iter().filter(|old| !rows.iter().any(|new| same(old, new))).cloned().collect()
    };
    for row in rows {
        let empty = row.windows.is_empty() && row.spend.is_none();
        match before.iter().find(|old| empty && row.error.is_some() && same(old, row)) {
            Some(old) => agents.push(old.clone()),
            None => agents.push(AgentQuota { error: None, ..row.clone() }),
        }
    }
    let saved = QuotaOverview { agents, fetched_at: Utc::now().timestamp_millis() };
    let written = serde_json::to_string(&saved).map_err(|e| e.to_string()).and_then(|text| atic_core::write_atomic_str(path, &text).map_err(|e| e.to_string()));
    if let Err(error) = written {
        tracing::debug!(%error, "no se pudo guardar lo de la cuota");
    }
}

/// Los cupos de Codex que ya están en sus archivos de sesión: ni red ni app-server.
pub fn codex_from_disk() -> Vec<AgentQuota> {
    use crate::code::accounts::{installed_account_dirs, AccountProvider};
    let mut homes: Vec<(Option<String>, Option<std::path::PathBuf>)> = Vec::new();
    if codex_usage::detected() {
        homes.push((None, watch_codex::sessions_root()));
    }
    for (id, dir) in installed_account_dirs(AccountProvider::Codex) {
        if codex_usage::detected_in(&dir) {
            homes.push((Some(id), Some(dir.join("sessions"))));
        }
    }
    homes
        .into_iter()
        .filter_map(|(account, sessions)| {
            let usage = codex_usage::fetch_from_rollout_in(sessions.as_deref()).ok()?;
            Some(codex_row(account.as_deref(), Ok(usage)))
        })
        .collect()
}

/// Los agentes con sesión, en paralelo.
///
/// En serie el peor caso es la suma de los timeouts, y un proveedor caído
/// dejaría al hover esperando por los otros que ya estaban listos.
fn collect() -> QuotaOverview {
    // Una fila por cuenta (fase A): la de siempre más cada cuenta extra en disco
    // (Claude/Codex) o guardada (agy). Cada una va en su hilo.
    let mut handles = Vec::new();
    if claude_usage::detected() {
        handles.push(std::thread::spawn(claude_quota));
    }
    for (id, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Claude) {
        if claude_usage::detected_in(&dir) {
            handles.push(std::thread::spawn(move || claude_quota_in(id, dir)));
        }
    }
    if codex_usage::detected() {
        handles.push(std::thread::spawn(codex_quota));
    }
    for (id, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Codex) {
        if codex_usage::detected_in(&dir) {
            handles.push(std::thread::spawn(move || codex_quota_in(id, dir)));
        }
    }
    if opencode_usage::detected() {
        handles.push(std::thread::spawn(opencode_quota));
    }
    if cursor_usage::detected() {
        handles.push(std::thread::spawn(cursor_quota));
    }
    if antigravity_usage::detected() {
        handles.push(std::thread::spawn(antigravity_quota));
    }
    for id in agy_saved_ids() {
        if antigravity_usage::detected_for(&id) {
            handles.push(std::thread::spawn(move || antigravity_quota_for(id)));
        }
    }
    if grok_usage::detected() {
        handles.push(std::thread::spawn(grok_quota));
    }

    let agents = handles
        .into_iter()
        .filter_map(|h| h.join().ok())
        .collect::<Vec<_>>();

    QuotaOverview {
        agents,
        fetched_at: Utc::now().timestamp_millis(),
    }
}

/// Los ids de cuentas de agy guardadas (de `Configs::accounts`, fase A).
fn agy_saved_ids() -> Vec<String> {
    crate::code::config::Configs::load()
        .accounts_for(crate::code::accounts::AccountProvider::Agy)
        .into_iter()
        .map(|a| a.id)
        .filter(|id| !id.is_empty() && id != "default")
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect()
}

/// Quién está logueado y cuándo se tocó su credencial.
///
/// Si cambia (login, logout, rotar una key), la caché de un minuto no puede
/// seguir pintando el snapshot anterior.
fn sources_stamp() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    claude_usage::detected().hash(&mut h);
    codex_usage::detected().hash(&mut h);
    opencode_usage::detected().hash(&mut h);
    cursor_usage::detected().hash(&mut h);
    antigravity_usage::detected().hash(&mut h);
    grok_usage::detected().hash(&mut h);
    let mut paths: Vec<std::path::PathBuf> = [
        opencode_usage::auth_path(),
        grok_usage::auth_path(),
        cursor_usage::cli_config_path(),
        cursor_usage::state_db_path(),
        claude_usage::credentials_path(),
        crate::paths::home().map(std::ffi::OsString::from)
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| std::path::PathBuf::from(h).join(".codex").join("auth.json")),
    ]
    .into_iter()
    .flatten()
    .collect();
    // Cada cuenta extra aporta su credencial al sello: si entra o sale una
    // sesión, la caché del overview no sigue pintando lo viejo.
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Claude) {
        paths.push(crate::code::accounts::claude_credentials_path(&dir));
    }
    for (_, dir) in crate::code::accounts::installed_account_dirs(crate::code::accounts::AccountProvider::Codex) {
        paths.push(crate::code::accounts::codex_auth_path(&dir));
    }
    for path in paths
    {
        if let Ok(meta) = std::fs::metadata(&path) {
            if let Ok(mtime) = meta.modified() {
                mtime.hash(&mut h);
            }
            meta.len().hash(&mut h);
        }
    }
    h.finish()
}

/// Envuelve un resultado en la fila del agente, con el error visible.
///
/// Un proveedor que falla se muestra igual, con su motivo: esconder la fila
/// haría que «Claude no aparece» signifique a la vez «no está instalado» y
/// «la sesión venció», que son dos problemas con dos arreglos distintos.
fn row<T>(agent: &str, account: Option<&str>, result: Result<T, String>, map: impl FnOnce(T) -> AgentQuota) -> AgentQuota {
    match result {
        Ok(value) => {
            let mut quota = map(value);
            quota.account = account.map(str::to_string);
            quota
        }
        Err(error) => AgentQuota {
            agent: agent.to_string(),
            account: account.map(str::to_string),
            plan: None,
            windows: Vec::new(),
            spend: None,
            fetched_at: None,
            error: Some(error),
        },
    }
}

fn claude_quota() -> AgentQuota {
    claude_quota_for(None, None)
}

/// La fila de una cuenta de Claude con carpeta propia (ver `claude_usage::fetch_account_usage_in`).
fn claude_quota_in(id: String, dir: std::path::PathBuf) -> AgentQuota {
    claude_quota_for(Some(id), Some(dir))
}

fn claude_quota_for(account: Option<String>, dir: Option<std::path::PathBuf>) -> AgentQuota {
    row("claude", account.as_deref(), claude_usage::fetch_account_usage_in(dir.as_deref()), |u| {
        let mut windows = Vec::new();
        let mut push =
            |kind: &str, minutes: u64, win: &Option<claude_usage::UsageWindow>| {
                if let Some(win) = win {
                    windows.push(QuotaWindow {
                        kind: kind.to_string(),
                        minutes: Some(minutes),
                        used_percent: win.utilization,
                        resets_at: win.resets_at.as_deref().and_then(rfc3339_ms),
                    });
                }
            };
        push("5h", 300, &u.five_hour);
        push("7d", 10_080, &u.seven_day);
        push("7dOpus", 10_080, &u.seven_day_opus);
        push("7dSonnet", 10_080, &u.seven_day_sonnet);
        // Las semanales de los modelos que la API sumó después (Fable y las que
        // vengan): viajan con el nombre adentro del `kind` para que la vista no
        // necesite una etiqueta nueva por cada una.
        for extra in &u.seven_day_models {
            push(
                &format!("7d:{}", extra.model),
                10_080,
                &Some(extra.window.clone()),
            );
        }
        // El uso extra de pago, si está activo: lo gastado de su tope mensual.
        if let Some(extra) = u.extra_usage.as_ref().filter(|e| e.is_enabled) {
            let percent = extra.utilization.or_else(|| match (extra.used_credits, extra.monthly_limit) {
                (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
                _ => None,
            });
            if let Some(percent) = percent {
                windows.push(QuotaWindow {
                    kind: "extra".to_string(),
                    minutes: None,
                    used_percent: percent.clamp(0.0, 100.0),
                    resets_at: None,
                });
            }
        }

        AgentQuota {
            agent: "claude".to_string(),
            account: None,
            // `row` la fija con la cuenta que toca; acá es la de siempre.
            plan: u.plan,
            windows,
            spend: None,
            fetched_at: Some(u.fetched_at),
            error: None,
        }
    })
}

/// ¿El dato del rollout de Codex todavía sirve? Sirve si al menos una ventana
/// está vigente (su reinicio no pasó). Una ventana sin `resets_at` cuenta como
/// vigente: no se puede probar que venció. `now_secs` en segundos Unix, igual
/// que `resets_at` en el rollout.
fn codex_rollout_is_current(u: &codex_usage::CodexAccountUsage, now_secs: i64) -> bool {
    let current = |w: &Option<codex_usage::CodexUsageWindow>| {
        w.as_ref()
            .is_some_and(|w| w.resets_at.is_none_or(|s| s >= now_secs))
    };
    current(&u.primary) || current(&u.secondary)
}

/// Levanta `codex app-server` para pedir cupos frescos. Se paga solo cuando el
/// rollout no sirve; el TTL del overview (60 s) acota la frecuencia.
fn codex_fetch_fresh() -> Result<codex_usage::CodexAccountUsage, String> {
    codex_fetch_fresh_with(&[])
}

fn codex_fetch_fresh_with(env: &[(String, String)]) -> Result<codex_usage::CodexAccountUsage, String> {
    let started = Instant::now();
    let result = codex_usage::fetch_account_usage_with_env(env);
    tracing::debug!(
        elapsed_ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        "cupos de Codex vía app-server (fallback)"
    );
    result
}

fn codex_quota() -> AgentQuota {
    codex_quota_for(None, None)
}

/// La fila de una cuenta de Codex (`None` es la de siempre). Lee su `sessions`
/// y, si hace falta, su app-server con su `CODEX_HOME`.
fn codex_quota_in(id: String, home: std::path::PathBuf) -> AgentQuota {
    codex_quota_for(Some(id), Some(home))
}

fn codex_quota_for(account: Option<String>, home: Option<std::path::PathBuf>) -> AgentQuota {
    let env: Vec<(String, String)> = home
        .as_ref()
        .map(|h| vec![("CODEX_HOME".to_string(), h.to_string_lossy().into_owned())])
        .unwrap_or_default();
    let sessions = home.as_deref().map(|h| h.join("sessions"));
    let fallback = sessions.is_none().then(watch_codex::sessions_root).flatten();
    let usage = match codex_usage::fetch_from_rollout_in(sessions.as_deref().or(fallback.as_deref())) {
        // Vigente: el disco alcanza y no se paga el proceso.
        Ok(u) if codex_rollout_is_current(&u, Utc::now().timestamp()) => Ok(u),
        // Todo vencido: mejor preguntar de verdad; si no se puede, el dato
        // viejo se muestra igual (la vista ya lo marca de hace días).
        Ok(stale) => Ok(codex_fetch_fresh_with(&env).unwrap_or(stale)),
        // Sin rollout utilizable: el app-server es la única vía; si también
        // falla, se conserva el motivo original, que es más accionable.
        Err(err) => codex_fetch_fresh_with(&env).map_err(|_| err),
    };
    codex_row(account.as_deref(), usage)
}

fn codex_row(account: Option<&str>, usage: Result<codex_usage::CodexAccountUsage, String>) -> AgentQuota {
    row("codex", account, usage, |u| {
        let mut windows = Vec::new();
        let mut push = |kind: &str, win: Option<codex_usage::CodexUsageWindow>| {
            if let Some(win) = win {
                windows.push(QuotaWindow {
                    kind: kind.to_string(),
                    minutes: Some(win.window_duration_mins),
                    used_percent: win.used_percent,
                    // Codex cuenta en segundos Unix; el resto del snapshot en
                    // milisegundos. Se normaliza acá o la vista muestra 1970.
                    resets_at: win.resets_at.map(|s| s * 1000),
                });
            }
        };
        push("primary", u.primary);
        push("secondary", u.secondary);

        AgentQuota {
            agent: "codex".to_string(),
            account: None,
            plan: u.plan,
            windows,
            spend: None,
            fetched_at: Some(u.fetched_at as i64),
            error: None,
        }
    })
}

fn opencode_quota() -> AgentQuota {
    row(
        "opencode",
        None,
        opencode_usage::fetch_account_usage(),
        |u| AgentQuota {
            agent: "opencode".to_string(),
            account: None,
            plan: None,
            windows: u
                .windows
                .into_iter()
                .map(|w| QuotaWindow {
                    // El plan Go tiene tres topes: 5 horas (`rolling`), semana y mes.
                    minutes: opencode_minutes(&w.kind),
                    kind: w.kind,
                    used_percent: w.percent,
                    resets_at: w.resets_at.as_deref().and_then(rfc3339_ms),
                })
                .collect(),
            spend: None,
            fetched_at: Some(u.fetched_at),
            error: None,
        },
    )
}

fn opencode_minutes(kind: &str) -> Option<u64> {
    match kind {
        "rolling" => Some(300),
        "weekly" => Some(10_080),
        "monthly" => Some(43_200),
        _ => None,
    }
}

fn cursor_quota() -> AgentQuota {
    row(
        "cursor-agent",
        None,
        cursor_usage::fetch_account_usage(),
        cursor_from,
    )
}

fn cursor_from(u: cursor_usage::CursorAccountUsage) -> AgentQuota {
    let period_end = u.period_end.as_deref().and_then(rfc3339_ms);
    AgentQuota {
        agent: "cursor-agent".to_string(),
        account: None,
        plan: u.plan,
        windows: u
            .windows
            .into_iter()
            .map(|w| QuotaWindow {
                kind: w.kind,
                minutes: None,
                used_percent: w.used_percent,
                resets_at: period_end,
            })
            .collect(),
        spend: if u.spend_cents > 0.5 {
            Some(QuotaSpend {
                cents: u.spend_cents,
                period_end,
            })
        } else {
            None
        },
        fetched_at: Some(u.fetched_at),
        error: None,
    }
}

fn antigravity_quota() -> AgentQuota {
    antigravity_quota_for_account(None)
}

/// La fila de una cuenta de agy (`None` es la activa): su blob guardado, sin
/// tocar el llavero si está inactiva.
fn antigravity_quota_for(id: String) -> AgentQuota {
    antigravity_quota_for_account(Some(id))
}

fn antigravity_quota_for_account(account: Option<String>) -> AgentQuota {
    let result = antigravity_usage::fetch_account_usage_for(account.as_deref());
    let stale = antigravity_usage::last_good_for(account.as_deref());
    let mut quota = antigravity_row(result, stale);
    quota.account = account;
    quota
}

/// Si la consulta falla, se conservan las barras del último snapshot bueno y
/// el error se muestra igual: «no hay dato» y «sesión vencida» no son lo mismo.
fn antigravity_row(
    result: Result<antigravity_usage::AntigravityAccountUsage, String>,
    stale: Option<antigravity_usage::AntigravityAccountUsage>,
) -> AgentQuota {
    match result {
        Ok(usage) => antigravity_from(usage),
        Err(error) => match stale {
            Some(usage) => {
                let mut quota = antigravity_from(usage);
                quota.error = Some(error);
                quota
            }
            None => AgentQuota {
                agent: "agy".to_string(),
                account: None,
                plan: None,
                windows: Vec::new(),
                spend: None,
                fetched_at: None,
                error: Some(error),
            },
        },
    }
}

fn antigravity_from(u: antigravity_usage::AntigravityAccountUsage) -> AgentQuota {
    let approximate = u.approximate;
    AgentQuota {
        agent: "agy".to_string(),
        account: None,
        plan: None,
        windows: u
            .windows
            .into_iter()
            .map(|w| {
                let (kind, minutes) = if approximate {
                    // Respaldo (`fetchAvailableModels`): sin ventana real y
                    // con posible relleno. El grupo, sin período inventado;
                    // la tarjeta lo marca «datos aproximados».
                    (capitalize(&w.group), None)
                } else {
                    match w.window.as_str() {
                        "5h" => (format!("5h:{}", w.group), Some(300)),
                        "weekly" => (format!("7d:{}", w.group), Some(10_080)),
                        // Ventana que (todavía) no conocemos, o ausente: sin
                        // minutos y sin etiqueta de período.
                        _ => (format!("unknown:{}", w.group), None),
                    }
                };
                QuotaWindow {
                    kind,
                    minutes,
                    used_percent: w.used_percent,
                    resets_at: w.resets_at.as_deref().and_then(rfc3339_ms),
                }
            })
            .collect(),
        spend: None,
        fetched_at: Some(u.fetched_at),
        error: None,
    }
}

/// Mayúscula inicial para pintar un grupo sin ventana («gemini» → «Gemini»).
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn grok_quota() -> AgentQuota {
    row("grok", None, grok_usage::fetch_account_usage(), |u| {
        AgentQuota {
            agent: "grok".to_string(),
            account: None,
            plan: u.plan,
            windows: u
                .windows
                .into_iter()
                .map(|w| QuotaWindow {
                    kind: w.kind,
                    minutes: None,
                    used_percent: w.percent,
                    resets_at: w.resets_at.as_deref().and_then(rfc3339_ms),
                })
                .collect(),
            spend: None,
            fetched_at: Some(u.fetched_at),
            error: None,
        }
    })
}

fn rfc3339_ms(stamp: &str) -> Option<i64> {
    Some(
        DateTime::parse_from_rfc3339(stamp)
            .ok()?
            .with_timezone(&Utc)
            .timestamp_millis(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_guardado_en_disco_no_lo_borra_una_consulta_que_fallo() {
        let dir = std::env::temp_dir().join(format!("atic-cupos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quota-overview.json");
        let _ = std::fs::remove_file(&path);
        let with = |agent: &str, used: f64| AgentQuota {
            agent: agent.into(),
            account: None,
            plan: Some("max".into()),
            windows: vec![QuotaWindow { kind: "5h".into(), minutes: Some(300), used_percent: used, resets_at: None }],
            spend: None,
            fetched_at: Some(7),
            error: None,
        };
        keep_in(&path, &[with("claude", 10.0), with("codex", 20.0)], true);
        // Una sola cuenta que falla: no pisa sus barras ni toca las demás.
        let failed = AgentQuota { windows: Vec::new(), plan: None, error: Some("sin red".into()), ..with("claude", 0.0) };
        keep_in(&path, &[failed], false);
        let saved = read_saved(&path).unwrap();
        assert_eq!(saved.agents.len(), 2);
        assert!(saved.agents.iter().all(|a| !a.windows.is_empty() && a.error.is_none()));
        // La vuelta completa olvida al que ya no tiene sesión.
        keep_in(&path, &[with("claude", 30.0)], true);
        let saved = read_saved(&path).unwrap();
        assert_eq!(saved.agents.len(), 1);
        assert_eq!(saved.agents[0].windows[0].used_percent, 30.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn normaliza_fechas_rfc3339_a_milisegundos() {
        assert_eq!(rfc3339_ms("2026-08-29T07:24:09.086Z"), Some(1787988249086));
        // Con offset, no solo en Z: el proveedor elige el formato.
        assert_eq!(
            rfc3339_ms("2026-08-29T09:24:09.086+02:00"),
            Some(1787988249086)
        );
        assert_eq!(rfc3339_ms("mañana"), None);
    }

    #[test]
    fn el_rollout_de_codex_vencido_pide_fallback() {
        let win = |resets_at| {
            Some(super::codex_usage::CodexUsageWindow {
                used_percent: 10.0,
                window_duration_mins: 300,
                resets_at,
            })
        };
        let usage = |primary, secondary| super::codex_usage::CodexAccountUsage {
            primary,
            secondary,
            plan: None,
            limit_name: None,
            fetched_at: 0,
        };
        let now = 1_000_000;
        // Una ventana vigente alcanza para no pagar el proceso.
        assert!(codex_rollout_is_current(
            &usage(win(Some(now + 60)), win(Some(now - 60))),
            now
        ));
        // Todas vencidas: toca el app-server.
        assert!(!codex_rollout_is_current(
            &usage(win(Some(now - 60)), win(Some(now - 1))),
            now
        ));
        // Sin ventanas: ídem.
        assert!(!codex_rollout_is_current(&usage(None, None), now));
        // Sin `resets_at` no se puede probar que venció: cuenta como vigente.
        assert!(codex_rollout_is_current(&usage(win(None), None), now));
    }

    #[test]
    fn una_fila_con_error_conserva_el_motivo() {
        let quota = row::<()>("codex", None, Err("sin sesiones".into()), |_| unreachable!());
        assert_eq!(quota.agent, "codex");
        assert_eq!(quota.error.as_deref(), Some("sin sesiones"));
        assert!(quota.windows.is_empty());
        assert!(quota.spend.is_none());
        assert!(quota.fetched_at.is_none());
    }

    #[test]
    fn antigravity_conserva_barras_si_la_consulta_falla() {
        let stale = super::antigravity_usage::AntigravityAccountUsage {
            windows: vec![super::antigravity_usage::GroupWindow {
                group: "gemini".into(),
                window: "weekly".into(),
                used_percent: 12.0,
                resets_at: Some("2026-09-08T14:22:38Z".into()),
            }],
            approximate: false,
            fetched_at: 1_788_000_000_000,
        };
        let quota = antigravity_row(
            Err("la sesión de Antigravity venció; abre agy para renovarla".into()),
            Some(stale),
        );
        assert_eq!(quota.agent, "agy");
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, "7d:gemini");
        assert!(
            quota.error.as_deref().is_some_and(|e| e.contains("agy")),
            "{:?}",
            quota.error
        );
    }

    #[test]
    fn cursor_llega_con_ventanas_y_sin_on_demand() {
        let quota = cursor_row_de_prueba();
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[0].kind, "auto");
        assert!((quota.windows[0].used_percent - 80.5825).abs() < 1e-6);
        assert_eq!(quota.windows[1].kind, "api");
        assert!(
            quota.spend.is_none(),
            "on-demand cero no se pinta como gasto"
        );
        assert_eq!(quota.windows[0].resets_at, Some(1788288274000));
    }

    fn cursor_row_de_prueba() -> AgentQuota {
        row(
            "cursor-agent",
            None,
            Ok(super::cursor_usage::CursorAccountUsage {
                spend_cents: 0.0,
                plan: Some("pro_plus".into()),
                period_start: Some("2026-08-01T18:44:34.000Z".into()),
                period_end: Some("2026-09-01T18:44:34.000Z".into()),
                windows: vec![
                    super::cursor_usage::CursorUsageWindow {
                        kind: "auto".into(),
                        used_percent: 80.5825,
                    },
                    super::cursor_usage::CursorUsageWindow {
                        kind: "api".into(),
                        used_percent: 87.8,
                    },
                ],
                fetched_at: 1_787_000_000_000,
            }),
            cursor_from,
        )
    }

    /// La summary trae 5 h y semanal por grupo: cada bucket pinta su ventana
    /// real, con sus minutos; sin `window`, `unknown:` sin minutos.
    #[test]
    fn antigravity_mapea_cada_ventana_real() {
        let quota = antigravity_from(super::antigravity_usage::AntigravityAccountUsage {
            windows: vec![
                super::antigravity_usage::GroupWindow {
                    group: "gemini".into(),
                    window: "weekly".into(),
                    used_percent: 100.0,
                    resets_at: Some("2026-12-03T14:25:08Z".into()),
                },
                super::antigravity_usage::GroupWindow {
                    group: "gemini".into(),
                    window: "5h".into(),
                    used_percent: 0.0,
                    resets_at: None,
                },
                super::antigravity_usage::GroupWindow {
                    group: "claude+GPT".into(),
                    window: "weekly".into(),
                    used_percent: 17.75,
                    resets_at: Some("2026-12-03T15:00:00Z".into()),
                },
                super::antigravity_usage::GroupWindow {
                    group: "claude+GPT".into(),
                    window: String::new(),
                    used_percent: 3.0,
                    resets_at: None,
                },
            ],
            approximate: false,
            fetched_at: 1_788_000_000_000,
        });
        assert_eq!(quota.agent, "agy");
        assert_eq!(quota.windows.len(), 4);
        assert_eq!(quota.windows[0].kind, "7d:gemini");
        assert_eq!(quota.windows[0].minutes, Some(10_080));
        assert_eq!(quota.windows[1].kind, "5h:gemini");
        assert_eq!(quota.windows[1].minutes, Some(300));
        assert_eq!(quota.windows[2].kind, "7d:claude+GPT");
        assert_eq!(quota.windows[2].minutes, Some(10_080));
        assert_eq!(quota.windows[3].kind, "unknown:claude+GPT");
        assert_eq!(quota.windows[3].minutes, None);
        assert!(quota.error.is_none());
    }

    /// El respaldo (`fetchAvailableModels`) llega sin etiqueta de ventana:
    /// el grupo a secas, sin minutos ni período inventado.
    #[test]
    fn antigravity_aproximada_no_etiqueta_ventana() {
        let quota = antigravity_from(super::antigravity_usage::AntigravityAccountUsage {
            windows: vec![super::antigravity_usage::GroupWindow {
                group: "gemini".into(),
                window: String::new(),
                used_percent: 10.0,
                resets_at: Some("2026-09-08T14:22:38Z".into()),
            }],
            approximate: true,
            fetched_at: 1_788_000_000_000,
        });
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, "Gemini");
        assert!(!quota.windows[0].kind.contains(':'));
        assert_eq!(quota.windows[0].minutes, None);
    }
}
