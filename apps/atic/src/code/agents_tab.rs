//! La pestaña «Agentes» de la configuración: los CLI de agentes que Atic Code sabe
//! usar, con su versión instalada, si se muestran en el chat y la terminal, y botones
//! para instalarlos o actualizarlos (corren en la terminal integrada, a la vista).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, FontWeight, SharedString};

use super::style::t;
use crate::i18n::{t as tr, tf};
use super::{acp, CodeView};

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
    /// instale o inicie fuera (otra terminal) aparece sin «Volver a comprobar» ni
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
    /// «Volver a comprobar»).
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
                cx.notify();
            });
        })
        .detach();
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

    pub(super) fn agents_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let head = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .pb(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(13.))
                    .text_color(t.muted)
                    .child(tr("pill.code.agentsTab.intro")),
            )
            .child(
                div().flex_none().child(gpui_m3::Button::new("agents-recheck", if self.versions_loading { tr("pill.code.agentsTab.checking") } else { tr("pill.code.agentsTab.recheck") })
                    .text()
                    .size(gpui_m3::ButtonSize::Small)
                    .icon("refresh")
                    .disabled(self.versions_loading)
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                        view.load_agent_versions(cx);
                        view.schedule_agents_poll(window, cx);
                    })),
            ));
        let mut list = div().flex().flex_col().gap(px(6.));
        for (index, row) in rows().into_iter().enumerate() {
            let version = self.agent_versions.get(row.cli).cloned();
            let installed = version.as_ref().is_some_and(Option::is_some);
            let checked = version.is_some();
            let chat = row.cli == "claude" || acp::agent(row.cli).is_some();
            let where_ = if chat { tr("pill.code.agentsTab.chatAndTerminal") } else { tr("pill.code.agentsTab.terminalOnly") };
            let status: SharedString = match &version {
                Some(Some(version)) => tf("pill.code.agentsTab.version", &[("where", &where_), ("version", version)]).into(),
                Some(None) => {
                    let report = self.setup_reports.get(row.cli);
                    match super::agent_setup::missing_status(row.cli, report) {
                        Some(desktop) => desktop.into(),
                        None if report.is_some_and(|report| report.broken_node) => tr("pill.code.agentSetup.nodeBroken").into(),
                        None if report.is_some_and(|report| report.node.is_none()) => tf("pill.code.agentSetup.needsNode", &[("where", &where_)]).into(),
                        None => tf("pill.code.agentsTab.notInstalled", &[("where", &where_)]).into(),
                    }
                }
                None => tf("pill.code.agentsTab.checkingStatus", &[("where", &where_)]).into(),
            };
            let hidden = self.configs.agent_hidden(row.cli);
            let mut actions = div().flex().items_center().gap(px(8.)).flex_none();
            // Instalar hace todo lo que falta en orden (Node, el CLI, la sesión): `agent_setup.rs`.
            if checked && !installed {
                let cli = row.cli;
                actions = actions.child(
                    gpui_m3::Button::new(("agent-install", index), tr("pill.code.agentsTab.install"))
                        .tonal()
                        .size(gpui_m3::ButtonSize::Small)
                        .tooltip(row.install)
                        .disabled(self.setup_run.is_some())
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.start_agent_setup(cli, None, window, cx))),
                );
            }
            // OpenCode 1 se ve igual que uno al día: el rótulo dice que hay que pasar a la 2.
            if installed && old_opencode(row.cli, version.as_ref().and_then(Option::as_deref)) {
                actions = actions.child(
                    div()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(999.))
                        .bg(t.accent_soft)
                        .text_size(px(12.))
                        .text_color(t.on_accent_soft)
                        .child(tr("pill.code.agentsTab.oldOpenCode")),
                );
            }
            if installed {
                let command = update_command(row.cli, version.as_ref().and_then(Option::as_deref)).unwrap_or(row.install);
                let (cli, name) = (row.cli, row.name);
                actions = actions.child(
                    gpui_m3::Button::new(("agent-update", index), tr("pill.code.agentsTab.update"))
                        .text()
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
                    actions = actions.child(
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
                // Claude es el de siempre: no se oculta.
                if row.cli != "claude" {
                    let cli = row.cli;
                    actions = actions.child(
                        div()
                            .id(("agent-show", index))
                            .tooltip(crate::hover::tip(if hidden { tr("pill.code.agentsTab.hiddenTip") } else { tr("pill.code.agentsTab.shownTip") }))
                            .child(gpui_m3::Switch::new(("agent-switch", index), !hidden).on_toggle({
                                let view = cx.weak_entity();
                                move |on, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        view.configs.set_agent_hidden(cli, !on);
                                        cx.notify();
                                    });
                                }
                            })),
                    );
                }
            }
            // El detalle (cuenta, uso, suscripciones, herramientas de Atic), plegable.
            let open = installed && self.agent_details_open(row.cli);
            if installed {
                let cli = row.cli;
                actions = actions.child(
                    gpui_m3::IconButton::new(("agent-details", index), if open { "chevron-up" } else { "chevron-down" })
                        .size(px(32.))
                        .tooltip(tr("pill.code.agentDetails.toggle"))
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.toggle_agent_details(cli, cx))),
                );
            }
            let details = open.then(|| self.agent_details(row.cli, row.name, index, cx));
            let path_confirm = self
                .agent_path_offers
                .get(row.cli)
                .filter(|_| self.expanded.contains(&format!("agent-path-confirm-{}", row.cli)))
                .map(|dir| self.agent_path_confirm(row.cli, dir, index, cx));
            // Sin instalar y con un paso corriendo o que falló: sus pasos, para ver en qué va.
            let setting_up = !installed
                && (self.setup_run.as_ref().is_some_and(|run| run.agent == row.cli) || self.setup_failed.as_ref().is_some_and(|failed| failed.agent == row.cli));
            let steps = setting_up.then(|| self.agent_setup_steps(row.cli, cx)).flatten().map(|steps| div().px(px(14.)).pb(px(10.)).child(steps));
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(t.r_ctl.min(14.)))
                    .bg(t.control)
                    .child(div()
                    .id(("agent-row", index))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(10.))
                    .when(hidden && installed, |el| el.opacity(0.6))
                    .child(svg().path(row.logo).size(px(22.)).flex_none().text_color(t.text))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(row.name))
                            .child(div().text_size(px(12.)).text_color(t.muted).truncate().child(status)),
                    )
                    .child(actions))
                    .children(path_confirm)
                    .children(details)
                    .children(steps),
            );
        }
        div().flex().flex_col().child(head).child(list).child(div().mt(px(16.)).child(self.delegation_sections(cx))).into_any_element()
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
}
