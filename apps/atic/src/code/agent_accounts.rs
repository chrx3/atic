//! Cuentas por proveedor en Ajustes → Agentes (fase B1): filas, menú y diálogos.
//!
//! Lo puro (últimas versiones, cuotas, validación del nombre) vive acá con
//! tests. El estado nuevo de `CodeView` está en `mod.rs` y el dibujo en
//! `agents_tab.rs`: este módulo trae los métodos que cargan las filas y los
//! que ejecutan el menú y el diálogo (agregar, predeterminada, salir, quitar,
//! usar la de agy).

use std::time::Duration;

use gpui::{AppContext, Context, Entity, SharedString};

use super::accounts::{self, AccountProvider, AgentAccount};
use super::CodeView;
use crate::i18n::{t as tr, tf};
use crate::quota::{QuotaOverview, QuotaWindow};

/// Los CLI con varias cuentas (el resto muestra «Una cuenta por ahora»).
pub fn is_multi_account(cli: &str) -> bool {
    matches!(cli, "claude" | "codex" | "agy")
}

/// El proveedor multicuenta de un CLI (`None` si lleva una sola cuenta).
pub fn provider_of(cli: &str) -> Option<AccountProvider> {
    match cli {
        "claude" | "codex" | "agy" => AccountProvider::parse(cli),
        _ => None,
    }
}

/// El paquete de npm del que sale la última versión (`None` si su CLI no deja
/// preguntarla: la fila muestra solo la instalada, sin «→»).
pub fn latest_npm_package(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" => Some("@anthropic-ai/claude-code"),
        "codex" => Some("@openai/codex"),
        _ => None,
    }
}

/// La versión que imprime `npm view <paquete> version` (una línea; si hay
/// ruido entremedio, la primera que parece versión).
pub fn parse_npm_version(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_start_matches('v'))
        .find(|version| version.chars().any(|c| c.is_ascii_digit()) && version.contains('.'))
        .map(str::to_string)
}

/// ¿`latest` es más nueva que `current`? Compara por partes numéricas
/// (`2.1.299` < `2.1.300`); sin números, basta con que sean distintas.
pub fn is_newer(current: &str, latest: &str) -> bool {
    fn parts(version: &str) -> Vec<u64> {
        version
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect()
    }
    let (current, latest) = (parts(current), parts(latest));
    if current.is_empty() || latest.is_empty() {
        // Sin números no se puede afirmar que haya algo más nuevo.
        return false;
    }
    for (old, new) in current.iter().zip(latest.iter()) {
        if old != new {
            return new > old;
        }
    }
    latest.len() > current.len()
}

/// Un grupo de «Compartir con la cuenta principal» del diálogo de agregar.
pub struct ShareGroup {
    pub id: &'static str,
    pub label_key: &'static str,
    /// Entradas de `SHARED_CLAUDE` / `SHARED_CODEX` que enlaza `prepare_dir`.
    /// Vacío es «Servidores MCP»: no va por `prepare_dir` (ver
    /// `share_user_mcp`): los MCP de usuario viven en `~/.claude.json`.
    pub entries: &'static [&'static str],
}

/// Las casillas del diálogo por proveedor (agy no comparte nada: su diálogo
/// solo pide el nombre).
pub fn share_groups(provider: AccountProvider) -> &'static [ShareGroup] {
    match provider {
        AccountProvider::Claude => &[
            ShareGroup { id: "settings", label_key: "pill.code.agentAccounts.shareSettings", entries: &["settings.json"] },
            ShareGroup { id: "claudemd", label_key: "pill.code.agentAccounts.shareClaudeMd", entries: &["CLAUDE.md"] },
            ShareGroup { id: "skills", label_key: "pill.code.agentAccounts.shareSkills", entries: &["skills", "agents", "plugins"] },
            ShareGroup { id: "mcp", label_key: "pill.code.agentAccounts.shareMcp", entries: &[] },
        ],
        AccountProvider::Codex => &[
            ShareGroup { id: "config", label_key: "pill.code.agentAccounts.shareConfig", entries: &["config.toml"] },
            ShareGroup { id: "agentsmd", label_key: "pill.code.agentAccounts.shareAgentsMd", entries: &["AGENTS.md"] },
            ShareGroup { id: "prompts", label_key: "pill.code.agentAccounts.sharePrompts", entries: &["prompts"] },
        ],
        AccountProvider::Agy => &[],
    }
}

/// El id de carpeta para un nombre (`"Mi cuenta"` → `"mi-cuenta"`), único
/// entre los que ya hay (`"cuenta"`, `"cuenta-2"…`). Puro, con tests.
pub fn unique_id(name: &str, taken: &[String]) -> String {
    let base = accounts::slug(name);
    if !taken.iter().any(|id| id == &base) {
        return base;
    }
    for n in 2..100 {
        let id = format!("{base}-{n}");
        if !taken.iter().any(|other| other == &id) {
            return id;
        }
    }
    format!("{base}-{}", taken.len() + 1)
}

/// En qué unidad se cuenta lo que falta para que se renueve una cuota.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResetUnit {
    Min,
    Hour,
    Day,
}

/// Cuánto falta para el reinicio (`None` si ya pasó o no se sabe). Puro.
pub fn reset_parts(resets_at_ms: i64, now_ms: i64) -> Option<(u64, ResetUnit)> {
    let left = resets_at_ms.checked_sub(now_ms)?;
    if left <= 0 {
        return None;
    }
    let mins = ((left + 59_999) / 60_000).max(1) as u64;
    if mins >= 24 * 60 {
        Some((mins / (24 * 60), ResetUnit::Day))
    } else if mins >= 60 {
        Some((mins / 60, ResetUnit::Hour))
    } else {
        Some((mins, ResetUnit::Min))
    }
}

/// Lo que la fila muestra de la cuota: el texto («Sesión de 5 h · 42 %»),
/// si va caliente (≥80 %, naranjo) y en cuánto vuelve.
#[derive(Clone, Debug)]
pub struct QuotaView {
    pub used: f64,
    pub hot: bool,
    pub text: SharedString,
}

/// Arma lo visible de una cuota con las ventanas ya normalizadas. La de la
/// sesión corta manda (`5h` o 300 min); sin ella, la primera. Puro salvo el
/// idioma.
pub fn quota_view(windows: &[QuotaWindow]) -> Option<QuotaView> {
    let window = windows
        .iter()
        .find(|w| w.kind.contains("5h") || w.kind.contains("5-h") || w.minutes == Some(300))
        .or_else(|| windows.first())?;
    let used = window.used_percent.clamp(0., 100.);
    let kind = if window.kind.contains("5h") || window.kind.contains("5-h") || window.minutes == Some(300) {
        tr("pill.code.agentAccounts.session5h").to_string()
    } else {
        window.kind.clone()
    };
    let text: SharedString = tf("pill.code.agentAccounts.sessionUsage", &[("kind", &kind), ("used", &format!("{used:.0}"))]).into();
    Some(QuotaView { used, hot: used >= 80., text })
}

/// El texto de «vuelve en …» para la fila (`None` si no se sabe cuándo).
pub fn resets_text(resets_at_ms: Option<i64>, now_ms: i64) -> Option<String> {
    let (count, unit) = reset_parts(resets_at_ms?, now_ms)?;
    let when = match unit {
        ResetUnit::Min => format!("{count} min"),
        ResetUnit::Hour => format!("{count} h"),
        ResetUnit::Day => format!("{count} d"),
    };
    Some(tf("pill.code.agentAccounts.backIn", &[("when", &when)]))
}

/// Lo que se sabe de una cuenta para su fila (caché en `CodeView`).
#[derive(Clone, Debug)]
pub(super) struct AccountInfo {
    pub signed_in: bool,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub quota: Option<QuotaView>,
    pub resets: Option<String>,
}

/// El env que aísla una cuenta (`CLAUDE_CONFIG_DIR` / `CODEX_HOME`; agy y la
/// de siempre no aportan nada). Lee primero lo guardado y si no, la carpeta
/// en disco.
fn env_for_id(provider: AccountProvider, id: &str, all: &[AgentAccount]) -> Vec<(String, String)> {
    if id == "default" {
        return Vec::new();
    }
    if let Some(account) = all.iter().find(|a| a.provider == provider && a.id == id) {
        return accounts::env_for(provider, account);
    }
    match (provider.env_var(), accounts::account_dir(provider, id)) {
        (Some(var), Some(dir)) if dir.is_dir() => vec![(var.to_string(), dir.to_string_lossy().into_owned())],
        _ => Vec::new(),
    }
}

/// La carpeta de configuración de una cuenta de Codex (la suya o la de
/// siempre).
fn codex_home_for(id: &str, all: &[AgentAccount]) -> std::path::PathBuf {
    if id != "default" {
        if let Some(account) = all.iter().find(|a| a.provider == AccountProvider::Codex && a.id == id) {
            if let Some(dir) = account.dir.clone() {
                return dir;
            }
        }
        if let Some(dir) = accounts::account_dir(AccountProvider::Codex, id) {
            if dir.is_dir() {
                return dir;
            }
        }
    }
    crate::paths::home().map(std::path::PathBuf::from).map(|home| home.join(".codex")).unwrap_or_default()
}

/// Lee lo de una cuenta (correo, plan, cuota): corre en hilos, nunca en el de
/// la ventana. `overview` es el `fetch_overview` compartido del lote.
/// Quién es la cuenta: lo rápido. Codex sale de su `auth.json` (sin arrancar su CLI, que
/// tarda segundos); Claude sí necesita `claude auth status`.
pub(super) fn load_account_identity(cli: &str, id: &str, all: &[AgentAccount]) -> AccountInfo {
    let provider = provider_of(cli);
    let env = provider.map(|p| env_for_id(p, id, all)).unwrap_or_default();
    let (mut signed_in, mut email, mut plan) = (false, None, None);
    match cli {
        "claude" => {
            if let Some(account) = super::agent_details::run_cli_with_env("claude", &["auth", "status"], 15, &env)
                .as_deref()
                .and_then(super::agent_details::parse_claude_status)
            {
                signed_in = account.signed_in;
                email = account.email;
                plan = account.plan;
            }
        }
        "codex" => {
            let account = super::agent_details::codex_account_in(&codex_home_for(id, all), None);
            signed_in = account.signed_in;
            email = account.email;
            plan = account.plan;
        }
        "agy" => {
            email = super::agent_details::agy_email_for(if id == "default" { None } else { Some(id) });
        }
        _ => {}
    }
    if cli == "agy" {
        signed_in = email.is_some();
    }
    AccountInfo { signed_in, email, plan, quota: None, resets: None }
}

/// La cuota de la cuenta, de lo consultado (puede llegar después que la identidad).
pub(super) fn apply_quota(info: &mut AccountInfo, cli: &str, id: &str, overview: &QuotaOverview) {
    let row = overview.agents.iter().find(|q| q.agent == cli && q.account.as_deref() == if id == "default" { None } else { Some(id) });
    let now_ms = chrono::Utc::now().timestamp_millis();
    info.quota = row.and_then(|q| quota_view(&q.windows));
    info.resets = row.and_then(|q| q.windows.iter().filter_map(|w| w.resets_at).min()).and_then(|at| resets_text(Some(at), now_ms));
    if cli == "agy" {
        // Sin blob guardado pero con cuota que responde, la sesión está abierta.
        info.signed_in = info.email.is_some() || row.is_some_and(|q| q.error.is_none() && !q.windows.is_empty());
    }
}

/// El diálogo «Agregar cuenta»: a qué proveedor, su campo de nombre, qué
/// comparte y si queda como predeterminada.
pub(super) struct AccountDialog {
    pub provider: AccountProvider,
    pub cli: &'static str,
    pub name: Entity<gpui_m3::TextField>,
    pub share: Vec<bool>,
    pub use_default: bool,
}

impl CodeView {
    /// Las cuentas con sesión que este Mac conoce, para las filas (la de
    /// siempre más las extras en disco o guardadas). En segundo plano: corre
    /// un CLI por cuenta.
    pub(super) fn load_account_rows(&mut self, cx: &mut Context<Self>) {
        if self.accounts_loading {
            // Llega un pedido con otra carga en curso: se repite al terminar esa.
            self.accounts_dirty = true;
            return;
        }
        self.accounts_dirty = false;
        let mut targets: Vec<(String, String)> = Vec::new();
        for cli in ["claude", "codex", "agy"] {
            if !self.agent_versions.get(cli).is_some_and(|v| v.is_some()) {
                continue;
            }
            let Some(provider) = provider_of(cli) else { continue };
            targets.push((cli.to_string(), "default".to_string()));
            for account in self.configs.accounts_for(provider) {
                if !targets.iter().any(|(c, id)| c == cli && id == &account.id) {
                    targets.push((cli.to_string(), account.id));
                }
            }
        }
        if targets.is_empty() {
            return;
        }
        self.accounts_loading = true;
        cx.notify();
        let snapshot = self.configs.accounts.clone();
        // Dos tiempos: primero quién es cada cuenta (y la última cuota conocida), que llega
        // en un momento; después la cuota fresca, que puede tardar varios segundos. Antes se
        // esperaba todo junto y las filas quedaban en «Revisando…».
        cx.spawn(async move |this, cx| {
            let quick_targets = targets.clone();
            let quick_snapshot = snapshot.clone();
            let quick = cx
                .background_spawn(async move {
                    let cached = crate::quota::cached_overview();
                    let handles: Vec<_> = quick_targets
                        .into_iter()
                        .map(|(cli, id)| {
                            let snapshot = quick_snapshot.clone();
                            let cached = cached.clone();
                            std::thread::spawn(move || {
                                let mut info = load_account_identity(&cli, &id, &snapshot);
                                if let Some(cached) = cached.as_ref() {
                                    apply_quota(&mut info, &cli, &id, cached);
                                }
                                ((cli, id), info)
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                for ((cli, id), info) in quick.iter().cloned() {
                    view.account_infos.insert((cli, id), info);
                }
                cx.notify();
            });
            let overview = cx.background_spawn(async move { crate::quota::fetch_overview(false) }).await;
            let _ = this.update(cx, |view, cx| {
                view.accounts_loading = false;
                for ((cli, id), mut info) in quick {
                    apply_quota(&mut info, &cli, &id, &overview);
                    view.account_infos.insert((cli, id), info);
                }
                if view.accounts_dirty {
                    view.load_account_rows(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// El env que aísla una cuenta para la terminal y los logouts.
    pub(super) fn account_env_for(&self, provider: AccountProvider, id: &str) -> Vec<(String, String)> {
        env_for_id(provider, id, &self.configs.accounts)
    }

    /// Abre el diálogo «Agregar cuenta de X» (el nombre parte vacío).
    pub(super) fn open_account_dialog(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        let Some(provider) = provider_of(cli) else { return };
        let name = cx.new(|cx| {
            gpui_m3::TextField::new(cx)
                .placeholder(tr("pill.code.agentAccounts.nameLabel"))
                .max_length(40)
        });
        let share = vec![true; share_groups(provider).len()];
        self.account_dialog = Some(AccountDialog { provider, cli, name, share, use_default: false });
        self.account_menu = None;
        cx.notify();
    }

    /// «Iniciar sesión» del diálogo: guarda la cuenta, prepara su carpeta,
    /// instala atic-mcp con su env (Claude) y abre la terminal con el login.
    /// agy guarda la sesión activa, la quita y al terminar guarda la nueva.
    pub(super) fn confirm_account_dialog(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.account_dialog.take() else { return };
        let name = dialog.name.read(cx).text().trim().to_string();
        if name.is_empty() {
            self.account_dialog = Some(dialog);
            self.show_toast(tr("pill.code.agentAccounts.nameEmpty"), cx);
            return;
        }
        let taken: Vec<String> = self.configs.accounts_for(dialog.provider).into_iter().map(|a| a.id).collect();
        let id = unique_id(&name, &taken);
        let groups = share_groups(dialog.provider);
        let share: Vec<String> = groups
            .iter()
            .zip(dialog.share.iter())
            .filter(|(_, on)| **on)
            .flat_map(|(group, _)| group.entries.iter().map(|s| s.to_string()))
            .collect();
        let use_default = dialog.use_default;
        let cli = dialog.cli;
        let dir = if dialog.provider == AccountProvider::Agy { None } else { accounts::account_dir(dialog.provider, &id) };
        let account = AgentAccount { provider: dialog.provider, id: id.clone(), name: name.clone(), dir: dir.clone(), default: use_default, share };

        if dialog.provider == AccountProvider::Agy {
            self.configs.add_account(account);
            // La sesión activa queda guardada como «la que había», se quita y
            // se entra de nuevo: al terminar se guarda con el nombre nuevo.
            if let Some(active) = accounts::agy_blob_for(None) {
                let _ = crate::quota::os_keychain::set_generic_password("atic-agy", "atic:agy:ultima-activa", &active);
                let _ = crate::quota::os_keychain::delete_generic_password(
                    crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE,
                    crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT,
                );
            }
            let title = tf("pill.code.agentDetails.loginTitle", &[("name", &name)]);
            self.run_in_terminal_with_env("agy".to_string(), &title, None, Vec::new(), window, cx);
            self.begin_login_watch("agy");
            self.watch_agy_login(id, cx);
            self.accounts_dirty = true;
            self.load_account_rows(cx);
            return;
        }

        if let Err(error) = accounts::prepare_dir(dialog.provider, &account) {
            self.show_toast(error, cx);
            return;
        }
        // «Servidores MCP»: los de usuario viven en `~/.claude.json` (ahí
        // escribe `claude mcp add -s user`); con la casilla, la cuenta nueva
        // enlaza el de la principal en vez de tener el suyo.
        if dialog.provider == AccountProvider::Claude
            && groups.iter().zip(dialog.share.iter()).any(|(group, on)| group.id == "mcp" && *on)
        {
            if let Some(dir) = dir.as_ref() {
                share_user_mcp(dir);
            }
        }
        self.configs.add_account(account);
        let env = self.account_env_for(dialog.provider, &id);
        if dialog.provider == AccountProvider::Claude {
            // atic-mcp en el `.claude.json` de la cuenta, sin frenar la terminal.
            match crate::agents_settings::mcp_binary() {
                Some(exe) => {
                    let env_mcp = env.clone();
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_spawn(async move { atic_agents::mcp_install::instalar_con_env("claude", &exe, &env_mcp) })
                            .await;
                        let _ = this.update(cx, |view, cx| {
                            if let Err(error) = result {
                                view.show_toast(tf("pill.code.agentAccounts.mcpFailed", &[("error", &error)]), cx);
                            }
                        });
                    })
                    .detach();
                }
                None => self.show_toast(tr("pill.code.agentDetails.noMcp"), cx),
            }
        }
        let login = super::agent_details::auth_commands(cli).map(|(login, _)| login).unwrap_or("claude");
        let title = tf("pill.code.agentDetails.loginTitle", &[("name", &name)]);
        self.run_in_terminal_with_env(super::agents_tab::with_resolved_cli(cli, login), &title, None, env, window, cx);
        self.begin_login_watch(cli);
        self.accounts_dirty = true;
        self.load_account_rows(cx);
    }

    /// Espera el login de agy recién abierto en la terminal: al haber sesión
    /// activa, la guarda con el nombre nuevo y refresca la fila.
    pub(super) fn watch_agy_login(&mut self, id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut signed_in = false;
            for _ in 0..36 {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                signed_in = cx.background_spawn(async { accounts::agy_blob_for(None).as_deref().and_then(accounts::parse_agy_email).is_some() }).await;
                if signed_in {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                if signed_in {
                    let _ = accounts::save_agy_account(&id);
                    view.show_toast(tr("pill.code.agentAccounts.agyReady"), cx);
                }
                view.accounts_dirty = true;
                view.load_account_rows(cx);
            });
        })
        .detach();
    }

    /// «Hacer predeterminada» del menú ⋮ (con `"default"`, rige la de siempre).
    pub(super) fn make_default_account(&mut self, cli: &str, id: &str, cx: &mut Context<Self>) {
        self.account_menu = None;
        if let Some(provider) = provider_of(cli) {
            self.configs.set_default_account(provider, id);
            self.accounts_dirty = true;
            self.load_account_rows(cx);
            cx.notify();
        }
    }

    /// «Cerrar sesión» del menú ⋮: el logout del CLI con el env de la cuenta
    /// (agy borra su item guardado; la de siempre, el activo).
    pub(super) fn logout_account(&mut self, cli: &'static str, id: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.account_menu = None;
        if cli == "agy" {
            let removed = if id == "default" {
                crate::quota::os_keychain::delete_generic_password(
                    crate::quota::os_keychain::AGY_KEYCHAIN_SERVICE,
                    crate::quota::os_keychain::AGY_KEYCHAIN_ACCOUNT,
                )
            } else {
                crate::quota::os_keychain::delete_generic_password("atic-agy", &accounts::agy_saved_item(id))
            };
            if let Err(error) = removed {
                self.show_toast(error, cx);
            }
            self.accounts_dirty = true;
            self.load_account_rows(cx);
            cx.notify();
            return;
        }
        let Some(provider) = provider_of(cli) else { return };
        let logout = super::agent_details::auth_commands(cli).map(|(_, logout)| logout).unwrap_or_default();
        if logout.is_empty() {
            return;
        }
        // Sin terminal: el logout es instantáneo y no pide nada. Al terminar se recarga la
        // fila (antes se recargaba antes de salir y seguía mostrando la sesión abierta).
        let env = self.account_env_for(provider, id);
        let args: Vec<String> = logout.split_whitespace().skip(1).map(str::to_string).collect();
        let _ = window;
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                super::agent_details::run_cli_with_env(cli, &args, 20, &env)
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                view.accounts_dirty = true;
                view.load_account_rows(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// «Usar esta cuenta» (agy): intercambia el item activo por el guardado.
    /// Con un agy vivo no se cambia: el error ya lo dice claro.
    pub(super) fn use_agy_account(&mut self, id: &str, cx: &mut Context<Self>) {
        self.account_menu = None;
        if let Err(error) = accounts::restore_agy_account(id) {
            self.show_toast(error, cx);
            return;
        }
        self.accounts_dirty = true;
        self.load_account_rows(cx);
        cx.notify();
    }

    /// «Quitar» confirmado: borra la carpeta y olvida la cuenta. La de siempre
    /// no se puede quitar (el menú no la ofrece).
    pub(super) fn remove_account_now(&mut self, cli: &str, id: &str, cx: &mut Context<Self>) {
        self.account_confirm = None;
        let Some(provider) = provider_of(cli) else { return };
        let dir = self
            .configs
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.id == id)
            .and_then(|a| a.dir.clone())
            .or_else(|| accounts::account_dir(provider, id));
        if self.configs.remove_account(provider, id) {
            if let Some(dir) = dir {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        self.accounts_dirty = true;
        self.load_account_rows(cx);
        cx.notify();
    }
}

/// «Servidores MCP» marcado: la cuenta nueva parte con los MCP de usuario de la principal
/// (`mcpServers` de `~/.claude.json`, donde escribe `claude mcp add -s user`). Se copia solo
/// esa clave: enlazar el archivo entero compartía también la sesión (`oauthAccount`) y el
/// login de la cuenta nueva pisaba los datos de la principal.
fn share_user_mcp(dir: &std::path::Path) {
    let Some(home) = crate::paths::home().map(std::path::PathBuf::from) else { return };
    let to = dir.join(".claude.json");
    if to.exists() || to.is_symlink() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(home.join(".claude.json")) else { return };
    if let Some(seed) = user_mcp_seed(&text) {
        let _ = std::fs::write(&to, seed);
    }
}

/// El `.claude.json` inicial de una cuenta: solo los `mcpServers` del de la principal.
fn user_mcp_seed(principal: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(principal).ok()?;
    let servers = value.get("mcpServers")?.as_object()?.clone();
    if servers.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": servers })).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_mcp_se_copian_sin_la_sesion_de_la_principal() {
        let principal = r#"{"oauthAccount":{"emailAddress":"x@y.z"},"mcpServers":{"atic":{"command":"atic-mcp"}},"projects":{}}"#;
        let seed = user_mcp_seed(principal).expect("trae MCP");
        assert!(seed.contains("atic-mcp"));
        assert!(!seed.contains("oauthAccount"));
        assert!(!seed.contains("projects"));
        assert_eq!(user_mcp_seed(r#"{"mcpServers":{}}"#), None);
        assert_eq!(user_mcp_seed("no es json"), None);
    }

    #[test]
    fn la_ultima_version_sale_de_npm_y_se_compara_por_partes() {
        assert_eq!(latest_npm_package("claude"), Some("@anthropic-ai/claude-code"));
        assert_eq!(latest_npm_package("codex"), Some("@openai/codex"));
        assert_eq!(latest_npm_package("opencode"), None);
        assert_eq!(latest_npm_package("agy"), None);
        assert_eq!(parse_npm_version("2.1.300\n"), Some("2.1.300".to_string()));
        assert_eq!(parse_npm_version("added 1 package\n3.2.1\n"), Some("3.2.1".to_string()));
        assert_eq!(parse_npm_version("sin nada"), None);
        assert!(is_newer("2.1.299", "2.1.300"));
        assert!(is_newer("1.19.5", "2.0.0"));
        assert!(!is_newer("2.1.300", "2.1.300"));
        assert!(!is_newer("2.1.300", "2.1.299"));
        assert!(!is_newer("2.1.300", "raro"));
    }

    #[test]
    fn el_nombre_da_un_id_unico_de_carpeta() {
        assert_eq!(unique_id("Mi Cuenta", &[]), "mi-cuenta");
        assert_eq!(unique_id("Trabajo", &["trabajo".to_string()]), "trabajo-2");
        assert_eq!(unique_id("Trabajo", &["trabajo".to_string(), "trabajo-2".to_string()]), "trabajo-3");
        assert_eq!(unique_id("", &[]), "cuenta");
    }

    #[test]
    fn el_reinicio_se_cuenta_en_min_horas_o_dias() {
        let now = 1_000_000_000_000;
        assert_eq!(reset_parts(now + 35 * 60_000, now), Some((35, ResetUnit::Min)));
        assert_eq!(reset_parts(now + 2 * 3_600_000, now), Some((2, ResetUnit::Hour)));
        assert_eq!(reset_parts(now + 3 * 86_400_000, now), Some((3, ResetUnit::Day)));
        assert_eq!(reset_parts(now - 1, now), None);
        assert_eq!(reset_parts(now, now), None);
    }

    #[test]
    fn la_cuota_muestra_la_ventana_corta_y_se_calienta_a_los_80() {
        let now = chrono::Utc::now().timestamp_millis();
        let windows = vec![
            QuotaWindow { kind: "weekly".into(), minutes: Some(10_080), used_percent: 10., resets_at: None },
            QuotaWindow { kind: "5h".into(), minutes: Some(300), used_percent: 82., resets_at: Some(now + 60 * 60_000) },
        ];
        let view = quota_view(&windows).unwrap();
        assert!(view.hot);
        assert!(view.text.contains("82"));
        assert!(resets_text(Some(now + 90 * 60_000), now).unwrap().contains('h'));
        assert!(quota_view(&[]).is_none());
    }

    #[test]
    fn solo_claude_codex_y_agy_llevan_cuentas() {
        assert!(is_multi_account("claude") && is_multi_account("codex") && is_multi_account("agy"));
        assert!(!is_multi_account("opencode"));
        assert_eq!(provider_of("claude"), Some(AccountProvider::Claude));
        assert_eq!(provider_of("raro"), None);
        assert_eq!(share_groups(AccountProvider::Claude).len(), 4);
        assert_eq!(share_groups(AccountProvider::Codex).len(), 3);
        assert!(share_groups(AccountProvider::Agy).is_empty());
    }
}
