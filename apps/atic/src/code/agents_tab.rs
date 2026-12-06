//! La pestaña «Agentes» de la configuración: los CLI de agentes que Atic Code sabe
//! usar, con su versión instalada y la última publicada, si se muestran en el
//! chat y la terminal, y botones para instalarlos o actualizarlos (corren en la
//! terminal integrada, a la vista).
//!
//! Claude, Codex y Antigravity llevan varias cuentas: la de siempre más las
//! extras, cada una con su fila (correo, plan y cuota), su menú ⋮ y el diálogo
//! para agregar (ver `agent_accounts.rs`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, FontWeight, SharedString};

use super::style::t;
use crate::i18n::{t as tr, tf};
use super::{acp, CodeView};
use super::accounts::AccountProvider;
use super::agent_accounts::{self, is_multi_account, provider_of};

/// Cada cuánto se vuelve a mirar mientras la pestaña Agentes está a la vista,
/// y al volver el foco a la ventana (ver el arranque en `settings_flat.rs` y en
/// el `observe_window_activation` de `mod.rs`).
const POLL_AGENTS: Duration = Duration::from_secs(5);

/// Un agente de la lista: su CLI, nombre, logo, cómo se instala y si va también en el
/// chat (ACP) o solo en la terminal.
#[derive(Clone, Copy)]
pub(super) struct AgentRow {
    pub cli: &'static str,
    pub name: &'static str,
    pub logo: &'static str,
    pub install: &'static str,
}

/// Todos los agentes: el catálogo de la pill. Gemini CLI ya no está: Google lo retiró y
/// su sucesor es Antigravity (`agy`).
pub(super) fn rows() -> Vec<AgentRow> {
    crate::agents::AGENTS.iter().map(|agent| AgentRow { cli: agent.cli, name: agent.name, logo: agent.logo, install: agent.install }).collect()
}

/// La versión de un CLI (`--version`, primera línea), o `None` si no está. Se corta a
/// los 10 s: algún CLI podría quedarse esperando.
pub(super) fn version_of(cli: &str) -> Option<String> {
    let (program, prefix) = atic_agents::exe::launcher(cli)?;
    let mut command = std::process::Command::new(program);
    atic_agents::exe::apply_fresh_path(&mut command);
    command.args(prefix).arg("--version").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                return Some(tr("pill.code.agentsTab.installed").into());
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let line = out.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(tr("pill.code.agentsTab.installed"));
    Some(short_version(line))
}

/// Lo que imprime `npm view <paquete> version`, o `None` si npm no responde.
/// Se corta a los 20 s.
fn npm_view_version(package: &str) -> Option<String> {
    let mut command = std::process::Command::new("npm");
    atic_agents::exe::apply_fresh_path(&mut command);
    command.args(["view", package, "version"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    agent_accounts::parse_npm_version(&out)
}

/// Lo legible de una línea de `--version` («grok 1.0.52 (0920c8) [stable]» → «1.0.52»).
fn short_version(line: &str) -> String {
    line.split_whitespace()
        .map(|word| word.trim_start_matches('v'))
        .find(|word| word.chars().next().is_some_and(|c| c.is_ascii_digit()) && word.contains('.'))
        .unwrap_or(line)
        .to_string()
}

/// Cómo se actualiza un CLI instalado. OpenCode 1 no pasa solo a la 2: `opencode upgrade`
/// se queda en la 1 y hay que pedirle `--major` (que además quita la 1).
fn update_command(cli: &str, version: Option<&str>) -> Option<&'static str> {
    if old_opencode(cli, version) {
        return Some("opencode upgrade --major");
    }
    acp::update_command(cli)
}

/// OpenCode 1 (o anterior): Atic Code usa el ACP de la 2.
fn old_opencode(cli: &str, version: Option<&str>) -> bool {
    cli == "opencode" && version.is_some_and(|v| v.starts_with("1.") || v.starts_with("0."))
}

/// El comando con la ruta del CLI que usa Atic en vez del nombre pelado: con dos instalados
/// (OpenCode 1 por npm o Homebrew y el 2 en `~/.opencode/bin`) la terminal podría encontrar
/// el otro, y la sesión o la actualización quedarían en uno que Atic no usa.
pub(crate) fn with_resolved_cli(cli: &str, line: &str) -> String {
    let Some(rest) = line.strip_prefix(cli).filter(|rest| rest.is_empty() || rest.starts_with(' ')) else {
        return line.to_string();
    };
    match atic_agents::exe::resolve(cli) {
        Some(path) if cfg!(windows) => format!("& \"{}\"{rest}", path.display()),
        Some(path) => format!("\"{}\"{rest}", path.display()),
        None => line.to_string(),
    }
}

impl CodeView {
    /// La pestaña Agentes a la vista: sus versiones se ponen al día solas.
    pub(super) fn agents_tab_visible(&self) -> bool {
        self.settings_open && self.settings_tab == super::settings_search::AGENTS_TAB
    }

    /// Tras revisar, si la pestaña sigue a la vista se programa otra vuelta: lo que se
    /// instale o inicie fuera (otra terminal) aparece sin «Revisar de nuevo» ni
    /// reabrir Atic. Al salir de la pestaña la cadena muere sola. Con un inicio de
    /// sesión en curso se revisa rápido (`setup.rs`) para detectarlo en el acto.
    pub(super) fn schedule_agents_poll(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let fast = self.login_watching();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(if fast { super::setup::LOGIN_POLL } else { POLL_AGENTS }).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if view.agents_tab_visible() && !view.versions_loading {
                    view.load_agent_versions(cx);
                    view.schedule_agents_poll(window, cx);
                }
            });
        })
        .detach();
    }

    /// Mira qué agentes hay y su versión, en segundo plano (al abrir la pestaña y con
    /// «Revisar de nuevo»).
    pub(super) fn load_agent_versions(&mut self, cx: &mut Context<Self>) {
        if self.versions_loading {
            return;
        }
        self.versions_loading = true;
        super::agent_details::forget();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (found, claude) = cx
                .background_spawn(async move {
                    // También lo que le falta a cada uno (Node, npm, la app de escritorio en vez
                    // del CLI), sin preguntar la sesión: eso lo ve su detalle. El PATH del
                    // registro se lee una vez para todos, no una por hilo.
                    atic_agents::exe::refresh_process_path();
                    let handles: Vec<_> = rows()
                        .into_iter()
                        .map(|row| {
                            std::thread::spawn(move || {
                                let version = version_of(row.cli);
                                // Solo Windows: el instalador de algunos agentes deja el .exe en una carpeta que
                                // no está en el PATH del usuario (la terminal no ve el comando).
                                let offer = (cfg!(windows) && version.is_some())
                                    .then(|| atic_agents::user_path::agent_exe_dir(row.cli))
                                    .flatten()
                                    .filter(|dir| !atic_agents::user_path::user_path_has(dir));
                                (row.cli, version, super::agent_setup::inspect_fresh(row.cli, false), offer)
                            })
                        })
                        .collect();
                    let found = handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>();
                    (found, super::sidecar::claude_path())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.versions_loading = false;
                let mut versions = HashMap::new();
                let mut offers = HashMap::new();
                for (cli, version, report, offer) in found {
                    versions.insert(cli, version);
                    view.store_setup_report(cli, report);
                    if let Some(dir) = offer {
                        offers.insert(cli, dir);
                    }
                }
                view.agent_versions = versions;
                view.agent_path_offers = offers;
                // Lo recién instalado aparece en el chat sin reabrir la ventana (con su
                // aviso si hay consolas abiertas).
                let installed = acp::AGENTS.iter().filter(|agent| view.agent_versions.get(agent.cli).is_some_and(Option::is_some)).map(|agent| agent.cli).collect();
                view.apply_installed(installed, claude, cx);
                // La última publicada se mira una vez (en «Revisar de nuevo» se
                // vacía y vuelve a pedirse); las filas se refrescan si algo
                // cambió o hay un login en curso.
                if view.agent_latest.is_empty() {
                    view.load_agent_latest(cx);
                }
                // También la primera vez: sin esto las filas se quedaban en «Revisando…»
                // hasta tocar algo de una cuenta.
                if view.login_watching() || view.accounts_dirty || view.account_infos.is_empty() {
                    view.load_account_rows(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// La última versión publicada de Claude y Codex (npm), en segundo plano.
    /// Los demás CLI no publican dónde preguntar: sin «→».
    pub(super) fn load_agent_latest(&mut self, cx: &mut Context<Self>) {
        if self.latest_loading {
            return;
        }
        self.latest_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let handles: Vec<_> = rows()
                        .into_iter()
                        .filter_map(|row| {
                            agent_accounts::latest_npm_package(row.cli).map(|package| {
                                std::thread::spawn(move || {
                                    let version = npm_view_version(package);
                                    (row.cli, version)
                                })
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.latest_loading = false;
                for (cli, version) in found {
                    view.agent_latest.insert(cli, version);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Los instalados con una versión más nueva publicada (para «Actualizar N»).
    fn outdated_clis(&self) -> Vec<&'static str> {
        rows()
            .into_iter()
            .filter(|row| {
                let current = self.agent_versions.get(row.cli).and_then(|v| v.as_ref());
                let latest = self.agent_latest.get(row.cli).and_then(|v| v.as_ref());
                matches!((current, latest), (Some(current), Some(latest)) if agent_accounts::is_newer(current, latest))
            })
            .map(|row| row.cli)
            .collect()
    }

    /// Actualiza cada agente desactualizado en su propia pestaña de terminal.
    fn update_all_agents(&mut self, outdated: &[&'static str], window: &mut gpui::Window, cx: &mut Context<Self>) {
        for cli in outdated {
            let current = self.agent_versions.get(cli).and_then(|v| v.as_deref());
            let Some(command) = update_command(cli, current) else { continue };
            let name = rows().into_iter().find(|row| row.cli == *cli).map(|row| row.name).unwrap_or(*cli);
            let command = with_resolved_cli(cli, command);
            self.run_agent_command(&command, &tf("pill.code.agentsTab.updateTitle", &[("name", &name)]), window, cx);
        }
    }

    /// La confirmación de «Agregar al PATH»: muestra la carpeta exacta y dónde se escribe antes de tocar nada.
    fn agent_path_confirm(&self, cli: &'static str, dir: &std::path::Path, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let confirm_id = format!("agent-path-confirm-{cli}");
        let text = tf(
            "pill.code.agentsTab.addToPathConfirm",
            &[("dir", &dir.display().to_string()), ("target", &atic_agents::user_path::user_path_target_desc())],
        );
        let yes_id = confirm_id.clone();
        let yes = cx.listener(move |view, _: &ClickEvent, _, cx| {
            view.expanded.remove(&yes_id);
            view.add_agent_to_path(cli, cx);
        });
        let no = cx.listener(move |view, _: &ClickEvent, _, cx| {
            view.expanded.remove(&confirm_id);
            cx.notify();
        });
        div()
            .mx(px(14.))
            .mb(px(10.))
            .px(px(12.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .rounded(px(t.r_btn.min(13.)))
            .bg(t.bg)
            .text_size(px(12.5))
            .text_color(t.muted)
            .child(text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        gpui_m3::Button::new(("agent-path-yes", index), tr("pill.code.agentsTab.addToPath"))
                            .tonal()
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(yes),
                    )
                    .child(
                        gpui_m3::Button::new(("agent-path-no", index), tr("pill.code.worktree.discardCancel"))
                            .text()
                            .size(gpui_m3::ButtonSize::Small)
                            .on_click(no),
                    ),
            )
            .into_any_element()
    }

    /// Agrega la carpeta del agente al PATH del usuario (ya confirmado), en segundo plano, y avisa.
    fn add_agent_to_path(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { atic_agents::user_path::persist_agent_dir(cli) }).await;
            let _ = this.update(cx, |view, cx| {
                let text = match result {
                    Ok(atic_agents::user_path::PersistOutcome::Added) => tr("pill.code.agentsTab.addToPathDone").to_string(),
                    Ok(atic_agents::user_path::PersistOutcome::AlreadyThere) => tr("pill.code.agentsTab.addToPathAlready").to_string(),
                    Err(error) => tf("pill.code.agentsTab.addToPathError", &[("error", &error)]),
                };
                view.show_toast(text, cx);
                view.load_agent_versions(cx);
            });
        })
        .detach();
    }

    /// Instala o actualiza un agente en la terminal integrada.
    pub(super) fn run_agent_command(&mut self, command: &str, name: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let home = crate::paths::home().map(std::ffi::OsString::from).map(PathBuf::from);
        self.settings_open = false;
        self.run_in_terminal(command.to_string(), name, home, window, cx);
    }

    /// «Iniciar sesión» del menú ⋮ de una cuenta sin sesión: abre la terminal
    /// con el login del CLI y su env (agy vigila y guarda la nueva al terminar).
    pub(super) fn login_account(&mut self, cli: &'static str, id: &str, window: &mut gpui::Window, cx: &mut Context<Self>) {
        self.account_menu = None;
        let Some(provider) = provider_of(cli) else { return };
        let name = self
            .configs
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.id == id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| id.to_string());
        let title = tf("pill.code.agentDetails.loginTitle", &[("name", &name)]);
        if cli == "agy" {
            self.run_in_terminal_with_env("agy".to_string(), &title, None, Vec::new(), window, cx);
            self.begin_login_watch("agy");
            self.watch_agy_login(id.to_string(), cx);
        } else {
            let login = super::agent_details::auth_commands(cli).map(|(login, _)| login).unwrap_or("claude");
            let env = self.account_env_for(provider, id);
            self.run_in_terminal_with_env(with_resolved_cli(cli, login), &title, None, env, window, cx);
            self.begin_login_watch(cli);
        }
        self.accounts_dirty = true;
        self.load_account_rows(cx);
    }

    /// La tarjeta de un agente instalado: cabecera, «Mostrar en el chat» y,
    /// si lleva varias cuentas, sus filas (separadas por divisores, sin cajas
    /// anidadas). Los demás conservan su detalle plegable.
    fn installed_card(&self, row: &AgentRow, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let version = self.agent_versions.get(row.cli).cloned();
        let installed = version.as_ref().is_some_and(Option::is_some);
        let current = version.as_ref().and_then(Option::as_deref);
        let latest = self.agent_latest.get(row.cli).and_then(|v| v.as_deref());
        let chat = row.cli == "claude" || acp::agent(row.cli).is_some();
        let where_ = if chat { tr("pill.code.agentsTab.chatAndTerminal") } else { tr("pill.code.agentsTab.terminalOnly") };
        let checking = version.is_none() || (installed && self.latest_loading && agent_accounts::latest_npm_package(row.cli).is_some());
        let status: SharedString = match (current, latest) {
            (Some(current), Some(new)) if agent_accounts::is_newer(current, new) => {
                tf("pill.code.agentsTab.versionLatest", &[("where", &where_), ("current", &current), ("latest", &new)]).into()
            }
            (Some(current), _) => tf("pill.code.agentsTab.version", &[("where", &where_), ("version", &current)]).into(),
            (None, _) if checking => tf("pill.code.agentsTab.checkingStatus", &[("where", &where_)]).into(),
            (None, _) => {
                let report = self.setup_reports.get(row.cli);
                match super::agent_setup::missing_status(row.cli, report) {
                    Some(desktop) => desktop.into(),
                    None if report.is_some_and(|report| report.broken_node) => tr("pill.code.agentSetup.nodeBroken").into(),
                    None if report.is_some_and(|report| report.node.is_none()) => tf("pill.code.agentSetup.needsNode", &[("where", &where_)]).into(),
                    None => tf("pill.code.agentsTab.notInstalled", &[("where", &where_)]).into(),
                }
            }
        };
        let hidden = self.configs.agent_hidden(row.cli);
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(px(16.))
            .bg(scheme.surface_container_low)
            .border_1()
            .border_color(scheme.outline_variant)
            .when(hidden && installed, |el| el.opacity(0.6));
        // Cabecera: logo, nombre y versión a la izquierda; Actualizar a la derecha.
        let mut head_actions = div().flex().items_center().gap(px(8.)).flex_none();
        if installed {
            let command = update_command(row.cli, current).unwrap_or(row.install);
            let (cli, name) = (row.cli, row.name);
            head_actions = head_actions.child(
                gpui_m3::Button::new(("agent-update", index), tr("pill.code.agentsTab.update"))
                    .tonal()
                    .size(gpui_m3::ButtonSize::Small)
                    .tooltip(command)
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        let command = with_resolved_cli(cli, command);
                        view.run_agent_command(&command, &tf("pill.code.agentsTab.updateTitle", &[("name", &name)]), window, cx)
                    })),
            );
            // Su carpeta no está en el PATH del usuario: botón con confirmación en la misma fila.
            if self.agent_path_offers.contains_key(row.cli) {
                let confirm_id = format!("agent-path-confirm-{}", row.cli);
                let id = confirm_id.clone();
                head_actions = head_actions.child(
                    gpui_m3::Button::new(("agent-add-path", index), tr("pill.code.agentsTab.addToPath"))
                        .text()
                        .size(gpui_m3::ButtonSize::Small)
                        .tooltip(tr("pill.code.agentsTab.consoleSeesIt"))
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            view.expanded.insert(id.clone());
                            cx.notify();
                        })),
                );
            }
        }
        card = card.child(
            div()
                .id(("agent-row", index))
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(14.))
                .pt(px(12.))
                .pb(px(if installed && (is_multi_account(row.cli) || row.cli != "claude") { 4. } else { 12. }))
                .child(svg().path(row.logo).size(px(22.)).flex_none().text_color(scheme.on_surface))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).child(row.name))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(scheme.on_surface_variant)
                                .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                                .truncate()
                                .child(status),
                        ),
                )
                .child(head_actions),
        );
        // «Mostrar en el chat» (Claude es el de siempre: no se oculta). La
        // fila mide 40 px y la etiqueta también cambia: dos blancos grandes.
        if installed && row.cli != "claude" {
            let cli = row.cli;
            let weak = cx.weak_entity();
            let toggle = move |on: bool, _: &mut gpui::Window, cx: &mut gpui::App| {
                let _ = weak.update(cx, |view: &mut CodeView, cx| {
                    view.configs.set_agent_hidden(cli, !on);
                    cx.notify();
                });
            };
            let label = cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.configs.set_agent_hidden(cli, !view.configs.agent_hidden(cli));
                cx.notify();
            });
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(40.))
                    .px(px(14.))
                    .child(
                        div()
                            .id(("agent-show-label", index))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(13.))
                            .text_color(scheme.on_surface)
                            .cursor_pointer()
                            .tooltip(crate::hover::tip(if hidden { tr("pill.code.agentsTab.hiddenTip") } else { tr("pill.code.agentsTab.shownTip") }))
                            .on_click(label)
                            .child(tr("pill.code.agentsTab.showInChat")),
                    )
                    .child(gpui_m3::Switch::new(("agent-switch", index), !hidden).on_toggle(toggle)),
            );
        }
        let path_confirm = self
            .agent_path_offers
            .get(row.cli)
            .filter(|_| self.expanded.contains(&format!("agent-path-confirm-{}", row.cli)))
            .map(|dir| self.agent_path_confirm(row.cli, dir, index, cx));
        card = card.children(path_confirm);
        if installed && is_multi_account(row.cli) {
            card = card.child(self.account_block(row, index, cx));
        }
        // El detalle (cuenta, uso, suscripciones, herramientas de Atic), plegable:
        // solo para los de una cuenta; los multicuenta ya muestran sus filas.
        if installed && !is_multi_account(row.cli) {
            let open = self.agent_details_open(row.cli);
            let cli = row.cli;
            card = card.child(
                div().flex().justify_end().px(px(10.)).pb(px(8.)).child(
                    gpui_m3::IconButton::new(("agent-details", index), if open { "chevron-up" } else { "chevron-down" })
                        .size(px(32.))
                        .target(px(40.))
                        .tooltip(tr("pill.code.agentDetails.toggle"))
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_agent_details(cli, cx))),
                ),
            );
            if open {
                card = card.child(self.agent_details(row.cli, row.name, index, cx));
            }
            // Sin instalar y con un paso corriendo o que falló: sus pasos, para ver en qué va.
            let setting_up = self.setup_run.as_ref().is_some_and(|run| run.agent == row.cli)
                || self.setup_failed.as_ref().is_some_and(|failed| failed.agent == row.cli);
            let steps = setting_up.then(|| self.agent_setup_steps(row.cli, cx)).flatten().map(|steps| div().px(px(14.)).pb(px(10.)).child(steps));
            card = card.children(steps);
        }
        card.into_any_element()
    }

    /// Las filas de cuenta de Claude, Codex o Antigravity: la de siempre más
    /// las extras, separadas por divisores, y «+ Agregar cuenta».
    fn account_block(&self, row: &AgentRow, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let provider = provider_of(row.cli).unwrap_or(AccountProvider::Claude);
        let marked = self.configs.default_account(provider);
        let mut ids: Vec<(String, String, bool)> = vec![(
            "default".to_string(),
            tr("pill.code.agentAccounts.mainAccount").to_string(),
            marked.is_none(),
        )];
        for account in self.configs.accounts_for(provider) {
            let is_default = marked.as_deref() == Some(account.id.as_str());
            let name = if account.name.is_empty() { account.id.clone() } else { account.name.clone() };
            ids.push((account.id, name, is_default));
        }
        let mut body = div().flex().flex_col().px(px(14.)).pb(px(12.));
        let mut first = true;
        for (position, (id, name, is_default)) in ids.into_iter().enumerate() {
            if !first {
                body = body.child(gpui_m3::Divider::horizontal());
            }
            first = false;
            // El id de animación de cada fila combina tarjeta y fila: único en la vista.
            let slot = index * 32 + position;
            body = body.child(self.account_row(row, &id, &name, is_default, slot, cx));
        }
        let cli = row.cli;
        body = body.child(
            div().pt(px(6.)).child(
                gpui_m3::Button::new(("agent-account-add", index), tf("pill.code.agentAccounts.addAccount", &[("name", &row.name)]))
                    .text()
                    .size(gpui_m3::ButtonSize::Small)
                    .icon("plus")
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.open_account_dialog(cli, cx))),
            ),
        );
        let _ = scheme;
        body.into_any_element()
    }

    /// Una fila de cuenta: avatar con inicial, nombre + «Predeterminada»,
    /// «correo · plan» y la cuota con su barra.
    fn account_row(&self, row: &AgentRow, id: &str, name: &str, is_default: bool, slot: usize, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let info = self.account_infos.get(&(row.cli.to_string(), id.to_string()));
        let line2: SharedString = match info {
            Some(info) => match (&info.email, &info.plan) {
                (Some(email), Some(plan)) => format!("{email} · {plan}").into(),
                (Some(email), None) => email.clone().into(),
                (None, Some(plan)) => tf("pill.code.agentDetails.plan", &[("plan", plan)]).into(),
                (None, None) if info.signed_in => tr("pill.code.agentDetails.signedIn").into(),
                (None, None) => tr("pill.code.agentDetails.signedOut").into(),
            },
            None => tr("pill.code.agentDetails.loading").into(),
        };
        let mut text = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).truncate().child(name.to_string()))
                    .when(is_default, |el| {
                        el.child(gpui_m3::Badge::tonal(gpui_m3::Tone::Secondary, tr("pill.code.agentAccounts.defaultBadge")).height(px(18.)))
                    }),
            )
            .child(div().text_size(px(12.)).text_color(scheme.on_surface_variant).truncate().child(line2));
        // La cuota: texto con números tabulares y barra (naranja desde el 80 %).
        if let Some(quota) = info.and_then(|info| info.quota.as_ref()) {
            let color = if quota.hot { scheme.error } else { scheme.on_surface_variant };
            let mut label: String = quota.text.to_string();
            if let Some(back) = info.and_then(|info| info.resets.clone()) {
                label.push_str(&format!(" · {back}"));
            }
            text = text.child(
                div().flex().flex_col().gap(px(3.)).pt(px(3.)).child(
                    div()
                        .text_size(px(12.))
                        .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                        .text_color(color)
                        .truncate()
                        .child(label),
                ).child(gpui_m3::LinearProgress::new(("acct-quota", slot), (quota.used.clamp(0., 100.) / 100.) as f32).height(px(6.)).danger(quota.hot)),
            );
        }
        let signed_in = info.is_some_and(|info| info.signed_in);
        div()
            .flex()
            .items_start()
            .gap(px(10.))
            .py(px(8.))
            .child(gpui_m3::Avatar::new(name.to_string()).size(px(32.)))
            .child(text)
            .child(self.account_actions(row.cli, id, signed_in, is_default, slot, cx))
            .into_any_element()
    }

    /// Las acciones de una cuenta, a la vista y en la misma fila (sin menú que empuje lo de
    /// abajo): entrar o salir, predeterminada, usarla (agy) y quitar. Cerrar sesión pide
    /// confirmación ahí mismo: los botones se cambian por «¿Cerrar sesión?» con sus dos opciones.
    fn account_actions(&self, cli: &'static str, id: &str, signed_in: bool, is_default: bool, slot: usize, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let key = (cli.to_string(), id.to_string());
        let confirming = self.account_menu.as_ref() == Some(&key);
        let row = div().flex().flex_none().items_center().gap(px(2.));
        if confirming {
            let (id_ok, id_cancel) = (id.to_string(), key.clone());
            return row
                .gap(px(6.))
                .pl(px(10.))
                .rounded(px(20.))
                .bg(scheme.surface_container_high)
                // La cuenta de siempre es la del equipo: su logout la cierra también en la terminal
                // y en todo lo que use ese agente. Se dice antes de confirmar.
                .child(div().text_size(px(12.5)).text_color(scheme.on_surface).child(tr(if id == "default" {
                    "pill.code.agentAccounts.logoutConfirmMain"
                } else {
                    "pill.code.agentAccounts.logoutConfirm"
                })))
                .child(
                    gpui_m3::Button::new(("acct-logout-no", slot), tr("pill.code.agentAccounts.cancel"))
                        .text()
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            if view.account_menu.as_ref() == Some(&id_cancel) {
                                view.account_menu = None;
                            }
                            cx.notify();
                        })),
                )
                .child(
                    gpui_m3::Button::new(("acct-logout-yes", slot), tr("pill.code.agentDetails.logout"))
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.account_menu = None;
                            view.logout_account(cli, &id_ok, window, cx);
                        })),
                )
                .into_any_element();
        }
        let mut row = row;
        if signed_in {
            let key = key.clone();
            row = row.child(
                gpui_m3::IconButton::new(("acct-logout", slot), "icons/log-out.svg")
                    .size(px(32.))
                    .target(px(40.))
                    .tooltip(tr("pill.code.agentDetails.logout"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.account_menu = Some(key.clone());
                        cx.notify();
                    })),
            );
        } else {
            let id = id.to_string();
            row = row.child(
                gpui_m3::IconButton::new(("acct-login", slot), "icons/log-in.svg")
                    .size(px(32.))
                    .target(px(40.))
                    .tooltip(tr("pill.code.agentDetails.login"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.login_account(cli, &id, window, cx))),
            );
        }
        if cli == "agy" && id != "default" {
            let id = id.to_string();
            row = row.child(
                gpui_m3::IconButton::new(("acct-use", slot), "check")
                    .size(px(32.))
                    .target(px(40.))
                    .tooltip(tr("pill.code.agentAccounts.menuUse"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.use_agy_account(&id, cx))),
            );
        }
        if !is_default {
            let id = id.to_string();
            row = row.child(
                gpui_m3::IconButton::new(("acct-default", slot), "star")
                    .size(px(32.))
                    .target(px(40.))
                    .tooltip(tr("pill.code.agentAccounts.menuDefault"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.make_default_account(cli, &id, cx))),
            );
        }
        if id != "default" {
            row = row.child(
                gpui_m3::IconButton::new(("acct-remove", slot), "trash")
                    .size(px(32.))
                    .target(px(40.))
                    .tooltip(tr("pill.code.agentAccounts.menuRemove"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.account_menu = None;
                        view.account_confirm = Some(key.clone());
                        cx.notify();
                    })),
            );
        }
        row.into_any_element()
    }

    /// El diálogo «Agregar cuenta de X»: nombre, qué comparte, si queda como
    /// predeterminada y «Iniciar sesión» para entrar en la terminal.
    pub(super) fn add_account_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.account_dialog.as_ref()?;
        let agent_name = rows().into_iter().find(|row| row.cli == dialog.cli).map(|row| row.name).unwrap_or(dialog.cli);
        let scheme = *gpui_m3::Theme::of(cx);
        let groups = agent_accounts::share_groups(dialog.provider);
        let mut body = gpui_m3::Dialog::new("account-add").title(tf("pill.code.agentAccounts.addTitle", &[("name", &agent_name)]));
        let mut content = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).child(tr("pill.code.agentAccounts.nameLabel")))
            .child(dialog.name.clone());
        if !groups.is_empty() {
            let mut share = div().flex().flex_col().gap(px(2.));
            share = share.child(
                div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).child(tr("pill.code.agentAccounts.shareTitle")),
            );
            for (index, group) in groups.iter().enumerate() {
                let on = dialog.share.get(index).copied().unwrap_or(false);
                let view = cx.weak_entity();
                share = share.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(40.))
                        .child(gpui_m3::Checkbox::new(("acct-share", index), on).on_change(move |on, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                if let Some(dialog) = view.account_dialog.as_mut() {
                                    if let Some(slot) = dialog.share.get_mut(index) {
                                        *slot = on;
                                    }
                                }
                                cx.notify();
                            });
                        }))
                        .child(
                            div()
                                .id(("acct-share-label", index))
                                .flex_1()
                                .text_size(px(13.))
                                .text_color(scheme.on_surface)
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    if let Some(dialog) = view.account_dialog.as_mut() {
                                        if let Some(slot) = dialog.share.get_mut(index) {
                                            *slot = !*slot;
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(tr(group.label_key)),
                        ),
                );
            }
            content = content.child(share);
        }
        {
            let view = cx.weak_entity();
            let on = dialog.use_default;
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(40.))
                    .child(gpui_m3::Checkbox::new("acct-default", on).on_change(move |on, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(dialog) = view.account_dialog.as_mut() {
                                dialog.use_default = on;
                            }
                            cx.notify();
                        });
                    }))
                    .child(
                        div()
                            .id("acct-default-label")
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(scheme.on_surface)
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                if let Some(dialog) = view.account_dialog.as_mut() {
                                    dialog.use_default = !dialog.use_default;
                                }
                                cx.notify();
                            }))
                            .child(tr("pill.code.agentAccounts.useDefault")),
                    ),
            );
        }
        body = body.child(content);
        body = body
            .action(
                gpui_m3::Button::new("acct-cancel", tr("pill.code.agentAccounts.cancel"))
                    .text()
                    .size(gpui_m3::ButtonSize::Medium)
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.account_dialog = None;
                        cx.notify();
                    })),
            )
            .action(
                gpui_m3::Button::new("acct-confirm", tr("pill.code.agentAccounts.startLogin"))
                    .filled()
                    .size(gpui_m3::ButtonSize::Medium)
                    .icon("check")
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| view.confirm_account_dialog(window, cx))),
            );
        Some(body.into_any_element())
    }

    /// La confirmación de «Quitar»: borra la carpeta y olvida la cuenta.
    pub(super) fn remove_account_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (cli, id) = self.account_confirm.clone()?;
        let provider = provider_of(&cli)?;
        let name = self
            .configs
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.id == id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| id.clone());
        let dir = self
            .configs
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.id == id)
            .and_then(|a| a.dir.clone())
            .or_else(|| super::accounts::account_dir(provider, &id))
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        let mut body = gpui_m3::Dialog::new("account-remove").title(tf("pill.code.agentAccounts.removeTitle", &[("name", &name)]));
        body = body.child(div().text_size(px(13.5)).child(tf("pill.code.agentAccounts.removeBody", &[("name", &name), ("dir", &dir)])));
        body = body
            .action(
                gpui_m3::Button::new("acct-remove-cancel", tr("pill.code.agentAccounts.cancel"))
                    .text()
                    .size(gpui_m3::ButtonSize::Medium)
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.account_confirm = None;
                        cx.notify();
                    })),
            )
            .action(
                gpui_m3::Button::new("acct-remove-confirm", tr("pill.code.agentAccounts.removeConfirm"))
                    .filled()
                    .size(gpui_m3::ButtonSize::Medium)
                    .icon("trash")
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.remove_account_now(&cli, &id, cx))),
            );
        Some(body.into_any_element())
    }

    pub(super) fn agents_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let scheme = *gpui_m3::Theme::of(cx);
        let outdated = self.outdated_clis();
        let mut head = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .pb(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(13.))
                    .text_color(scheme.on_surface_variant)
                    .child(tr("pill.code.agentsTab.intro")),
            )
            .child(
                div().flex_none().child(gpui_m3::Button::new("agents-recheck", if self.versions_loading { tr("pill.code.agentsTab.checking") } else { tr("pill.code.agentsTab.recheck") })
                    .outlined()
                    .size(gpui_m3::ButtonSize::Small)
                    .icon("refresh")
                    .disabled(self.versions_loading)
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                        view.agent_latest.clear();
                        view.load_agent_versions(cx);
                        view.load_agent_latest(cx);
                        view.schedule_agents_poll(window, cx);
                    }))),
            );
        if !outdated.is_empty() {
            let label: SharedString = if outdated.len() == 1 {
                tr("pill.code.agentsTab.updateOne").into()
            } else {
                tf("pill.code.agentsTab.updateAll", &[("count", &outdated.len())]).into()
            };
            head = head.child(
                div().flex_none().child(
                    gpui_m3::Button::new("agents-update-all", label)
                        .filled()
                        .size(gpui_m3::ButtonSize::Small)
                        .icon("up")
                        .disabled(self.versions_loading)
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            let outdated = view.outdated_clis();
                            view.update_all_agents(&outdated, window, cx);
                        })),
                ),
            );
        }
        let section = |title: SharedString| {
            div().pt(px(8.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(scheme.on_surface).child(title)
        };
        let mut installed = div().flex().flex_col().gap(px(8.));
        let mut to_install: Vec<AgentRow> = Vec::new();
        for (index, row) in rows().into_iter().enumerate() {
            let version = self.agent_versions.get(row.cli).cloned();
            let is_installed = version.as_ref().is_some_and(Option::is_some);
            if version.is_some() && is_installed {
                installed = installed.child(self.installed_card(&row, index, cx));
            } else if version.is_some() {
                to_install.push(row);
            } else {
                // Todavía revisando: se dibuja como tarjeta para no saltar el layout.
                installed = installed.child(self.installed_card(&row, index, cx));
            }
        }
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(head)
            .child(section(tr("pill.code.agentsTab.installedSection").into()))
            .child(installed);
        if !to_install.is_empty() {
            let mut grid = div().flex().flex_col().gap(px(8.));
            let mut install_count: usize = 0;
            for pair in to_install.chunks(2) {
                let mut line = div().flex().gap(px(8.));
                for row in pair {
                    let install_index = install_count;
                    install_count += 1;
                    let cli = row.cli;
                    line = line.child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .rounded(px(16.))
                            .bg(scheme.surface_container_low)
                            .border_1()
                            .border_color(scheme.outline_variant)
                            .px(px(14.))
                            .py(px(12.))
                            .child(svg().path(row.logo).size(px(22.)).flex_none().text_color(scheme.on_surface))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(scheme.on_surface).child(row.name))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(scheme.on_surface_variant)
                                            .truncate()
                                            .child(if row.cli == "claude" || acp::agent(row.cli).is_some() {
                                                tr("pill.code.agentsTab.chatAndTerminal")
                                            } else {
                                                tr("pill.code.agentsTab.terminalOnly")
                                            }),
                                    ),
                            )
                            .child(
                                gpui_m3::Button::new(("agent-install", install_index), tr("pill.code.agentsTab.install"))
                                    .tonal()
                                    .size(gpui_m3::ButtonSize::Small)
                                    .tooltip(row.install)
                                    .disabled(self.setup_run.is_some())
                                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.start_agent_setup(cli, None, window, cx))),
                            ),
                    );
                }
                if pair.len() == 1 {
                    line = line.child(div().flex_1());
                }
                grid = grid.child(line);
            }
            list = list.child(section(tr("pill.code.agentsTab.toInstallSection").into())).child(grid);
        }
        // Sin instalar y con un paso corriendo o que falló: sus pasos, para ver en qué va.
        for row in to_install {
            let setting_up = self.setup_run.as_ref().is_some_and(|run| run.agent == row.cli)
                || self.setup_failed.as_ref().is_some_and(|failed| failed.agent == row.cli);
            if setting_up {
                if let Some(steps) = self.agent_setup_steps(row.cli, cx) {
                    list = list.child(div().px(px(14.)).child(steps));
                }
            }
        }
        // Las herramientas de Atic en las consolas de un CLI.
        list = list.child(div().mt(px(16.)).child(self.delegation_sections(cx)));
        // Lo propio de Claude: los valores del proyecto abierto (modelo, permisos, esfuerzo…).
        list = list.child(div().mt(px(16.)).child(self.project_defaults_m3(cx)));
        // Los diálogos de cuentas se dibujan en la raíz de la ventana (view.rs): los Ajustes ya
        // son un diálogo diferido y GPUI no admite uno diferido dentro de otro (se caía).
        list.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_version_es_lo_legible() {
        assert_eq!(short_version("grok 1.0.52 (0920c8169e27) [stable]"), "1.0.52");
        assert_eq!(short_version("opencode v2.0.24"), "2.0.24");
        assert_eq!(short_version("2.1.299 (Claude Code)"), "2.1.299");
        assert_eq!(short_version("2026.09.28-64d2043"), "2026.09.28-64d2043");
    }

    #[test]
    fn opencode_1_se_actualiza_a_la_2() {
        assert_eq!(update_command("opencode", Some("1.19.5")), Some("opencode upgrade --major"));
        assert_eq!(update_command("opencode", Some("2.2.7")), Some("opencode upgrade"));
        assert_eq!(update_command("opencode", None), Some("opencode upgrade"));
        assert_eq!(update_command("codex", Some("1.0.0")), Some("codex update"));
        assert!(old_opencode("opencode", Some("1.19.5")));
        assert!(!old_opencode("opencode", Some("2.2.7")));
        assert!(!old_opencode("codex", Some("1.0.0")));
    }

    #[test]
    fn el_comando_solo_cambia_si_empieza_con_el_cli() {
        assert_eq!(with_resolved_cli("opencode", "npm install -g @opencode/cli"), "npm install -g @opencode/cli");
        assert_eq!(with_resolved_cli("opencode", "opencodex login"), "opencodex login");
    }

    #[test]
    fn la_lista_tiene_a_todos_sin_gemini() {
        let rows = rows();
        assert!(rows.iter().any(|r| r.cli == "claude"));
        assert!(rows.iter().any(|r| r.cli == "agy"));
        // Gemini CLI se retiró: Antigravity lo reemplaza.
        assert!(!rows.iter().any(|r| r.cli == "gemini"));
        // Cada uno se sabe instalar.
        assert!(rows.iter().all(|r| !r.install.is_empty()));
    }

    #[test]
    fn solo_claude_y_codex_preguntan_su_ultima_version() {
        assert!(agent_accounts::latest_npm_package("claude").is_some());
        assert!(agent_accounts::latest_npm_package("codex").is_some());
        for cli in ["opencode", "cursor-agent", "grok", "agy"] {
            assert!(agent_accounts::latest_npm_package(cli).is_none(), "{cli}");
        }
    }
}
