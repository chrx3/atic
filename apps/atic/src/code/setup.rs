//! «Conecta un proveedor para chatear»: lo que el chat necesita en la máquina, por
//! proveedor (Node para correrlos, su CLI y su sesión). Si ningún proveedor está listo,
//! el inicio muestra la tarjeta con la lista de los seis para elegir cuál conectar;
//! al elegir uno se ven sus pasos (`agent_setup.rs`): uno por uno o «Instalar lo que
//! falta», en la terminal integrada, a la vista, y la tarjeta se revisa sola hasta que
//! alguno queda listo.
//!
//! Basta un proveedor conectado: no tiene que ser Claude. La primera revisión elige
//! con qué agente parte una conversación nueva: el último que se usó o, si Claude no
//! está listo, uno que sí esté.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, FontWeight, SharedString};

use super::style::t;
use super::{acp, agent_setup, sidecar, CodeView};
use crate::i18n::{t as tr, tf};

/// Cada cuánto se revisa mientras un paso corre en la terminal, y hasta cuándo.
const POLL: Duration = Duration::from_secs(3);
const POLL_FOR: Duration = Duration::from_secs(15 * 60);

/// Lo que hay en la máquina.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Setup {
    pub node: bool,
    pub claude: bool,
    pub signed_in: bool,
}

impl Setup {
    pub fn ready(&self) -> bool {
        self.node && self.claude && self.signed_in
    }
}

/// Revisa todo, con la ruta de Claude Code que encontró y los agentes ACP instalados;
/// lanza procesos, así que va en otro hilo.
pub(super) fn check() -> (Setup, Option<PathBuf>, Vec<&'static str>) {
    let claude = sidecar::claude_path();
    let found = Setup {
        // `node_path` ya comprueba que arranque (`node -v`): un Node roto
        // cuenta como que falta y la tarjeta ofrece repararlo.
        node: sidecar::node_path().is_some(),
        signed_in: claude.as_deref().is_some_and(signed_in),
        claude: claude.is_some(),
    };
    let others = acp::AGENTS.iter().filter(|agent| crate::agents::on_path(agent.cli)).map(|agent| agent.cli).collect();
    (found, claude, others)
}

/// Con qué agente parte una conversación nueva (`None` es Claude): el último elegido si
/// sigue a mano; si no, o si era Claude y no está listo, el primer agente ACP visible.
fn start_agent(last: Option<&str>, claude_ready: bool, visible: &[&'static str]) -> Option<&'static str> {
    let last = match last {
        Some("claude") if claude_ready => return None,
        Some(cli) => visible.iter().copied().find(|c| *c == cli),
        None => None,
    };
    last.or_else(|| if claude_ready { None } else { visible.first().copied() })
}

/// `claude auth status` responde un JSON con `loggedIn`. Se corta a los 10 s.
pub(super) fn signed_in(claude: &Path) -> bool {
    let mut command = std::process::Command::new(claude);
    atic_agents::exe::apply_fresh_path(&mut command);
    command
        .args(["auth", "status"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                return false;
            }
        }
    }
    let mut out = String::new();
    let Some(mut stdout) = child.stdout.take() else {
        return false;
    };
    if std::io::Read::read_to_string(&mut stdout, &mut out).is_err() {
        return false;
    }
    logged_in(&out)
}

fn logged_in(status: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(status)
        .ok()
        .and_then(|value| value.get("loggedIn").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// El orden de la lista de la tarjeta: el de desempate del predeterminado
/// (`config::Provider::ORDER`, por su id de agente).
pub(super) fn setup_order() -> Vec<&'static str> {
    super::config::Provider::ORDER.iter().map(|provider| provider.agent_id()).collect()
}

/// De quién se ven los pasos: un paso corriendo o que falló manda; si no, el elegido.
/// Pura: sin elección no hay pasos, no se asume ninguno.
pub(super) fn setup_steps_for(selected: Option<&'static str>, run: Option<&'static str>, failed: Option<&'static str>) -> Option<&'static str> {
    run.or(failed).or(selected)
}

/// Si algún proveedor sirve (instalado y sin sesión ausente): con uno la tarjeta sobra.
/// Pura.
pub(super) fn any_provider_connected(checks: &[(bool, Option<bool>)]) -> bool {
    checks.iter().any(|(installed, signed_in)| agent_setup::provider_connected(*installed, *signed_in))
}

impl CodeView {
    /// Revisa en segundo plano. Con `poll`, sigue revisando mientras falte algo (un
    /// paso corriendo en la terminal), hasta `POLL_FOR`.
    pub(super) fn load_setup(&mut self, poll: bool, cx: &mut Context<Self>) {
        if poll {
            self.setup_poll_until = Some(Instant::now() + POLL_FOR);
        }
        if self.setup_checking {
            return;
        }
        self.setup_checking = true;
        // Los pasos de Claude y, si se eligió otro, los de ese agente (`agent_setup.rs`).
        let acp = self.current_agent();
        cx.spawn(async move |this, cx| loop {
            let (found, claude, others, reports) = cx
                .background_spawn(async move {
                    let (found, claude, others) = check();
                    let mut reports = vec![("claude", agent_setup::inspect("claude", false))];
                    if let Some(cli) = acp {
                        reports.push((cli, agent_setup::inspect(cli, true)));
                    }
                    (found, claude, others, reports)
                })
                .await;
            let again = this
                .update(cx, |view, cx| {
                    view.setup_checking = false;
                    for (cli, mut report) in reports {
                        if cli == "claude" {
                            report.signed_in = found.claude.then_some(found.signed_in);
                        }
                        view.store_setup_report(cli, report);
                    }
                    if view.setup.is_none() {
                        view.pick_start_agent(found, others, cx);
                    }
                    // Claude Code recién instalado: el agente que haya quedado vivo sin él
                    // (si se intentó chatear antes) se cierra y la próxima petición lo
                    // levanta con la ruta nueva.
                    if found.claude && view.setup.is_some_and(|setup| !setup.claude) {
                        view.sidecar.shutdown();
                    }
                    if claude.is_some() {
                        view.claude_path = claude;
                    }
                    if view.setup != Some(found) {
                        view.setup = Some(found);
                        cx.notify();
                    }
                    let polling = view.setup_poll_until.is_some_and(|until| Instant::now() < until);
                    let again = polling && !found.ready();
                    if again {
                        view.setup_checking = true;
                    } else {
                        view.setup_poll_until = None;
                    }
                    again
                })
                .unwrap_or(false);
            if !again {
                break;
            }
            cx.background_executor().timer(POLL).await;
        })
        .detach();
    }

    /// La primera vez: lo último elegido en cada agente ACP vuelve a sus borradores, y la
    /// conversación nueva parte con el agente que toca (`start_agent`).
    fn pick_start_agent(&mut self, found: Setup, others: Vec<&'static str>, cx: &mut Context<Self>) {
        for (cli, draft) in self.acp_drafts.iter_mut() {
            if let Some(wanted) = self.configs.acp_choices.get(*cli) {
                draft.apply_wanted(wanted);
            }
        }
        // La lista de instalados la llena también `CodeView::new`; lo que se vio aquí sirve
        // si esta revisión termina antes.
        for cli in others {
            if !self.acp_installed.contains(&cli) {
                self.acp_installed.push(cli);
            }
        }
        if self.next_agent.is_some() {
            return;
        }
        let claude_ready = found.claude && found.signed_in;
        if let Some(cli) = start_agent(self.configs.last_agent.as_deref(), claude_ready, &self.visible_acp()) {
            self.choose_agent(Some(cli), cx);
        }
    }

    /// Elige un proveedor en la tarjeta: pasa a ser el agente del chat nuevo (como en
    /// `pick_start_agent`) y se revisa su sesión para enseñar sus pasos.
    fn choose_setup_provider(&mut self, cli: &'static str, cx: &mut Context<Self>) {
        if self.setup_failed.as_ref().is_some_and(|failed| failed.agent != cli) {
            self.setup_failed = None;
        }
        self.setup_selected = Some(cli);
        self.choose_agent(if cli == "claude" { None } else { Some(cli) }, cx);
        self.refresh_agent_setup(cli, cx);
    }

    /// Lo que se sabe de un proveedor para la lista: instalado y sesión (`None`: aún
    /// sin revisar).
    fn setup_row_state(&self, cli: &'static str) -> (bool, Option<bool>) {
        let report = self.setup_reports.get(cli);
        let installed = if cli == "claude" {
            self.setup.is_some_and(|setup| setup.claude) || self.claude_path.is_some() || report.is_some_and(|report| report.cli)
        } else {
            self.acp_installed.contains(&cli) || report.is_some_and(|report| report.cli)
        };
        let signed_in = match cli {
            "claude" => report.and_then(|report| report.signed_in).or_else(|| self.setup.map(|setup| setup.signed_in)),
            _ => report.and_then(|report| report.signed_in),
        };
        (installed, signed_in)
    }

    /// La tarjeta del inicio cuando ningún proveedor está listo; `None` si alguno sirve
    /// (el chat usa ese) o aún no se revisa (así no parpadea para quien ya tiene todo).
    /// Lista los seis proveedores para elegir cuál conectar; al elegir uno se ven sus
    /// pasos debajo. Un paso corriendo o que falló manda: se ven los pasos de su agente.
    pub(super) fn setup_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let run = self.setup_run.as_ref().map(|run| run.agent);
        let failed = self.setup_failed.as_ref().map(|failed| failed.agent);
        if run.or(failed).is_none() && (self.setup.is_none() || !self.no_provider_ready(cx)) {
            return None;
        }
        let steps_for = setup_steps_for(self.setup_selected, run, failed);
        let t = t();
        let busy = self.setup_run.is_some();
        let checking: SharedString = if self.setup_checking { tr("pill.code.setup.checking").into() } else { tr("pill.code.setup.recheck").into() };
        let mut list = div().flex().flex_col().gap(px(6.));
        for (index, cli) in setup_order().into_iter().enumerate() {
            let (installed, signed_in) = self.setup_row_state(cli);
            let action = agent_setup::provider_action(cli, installed, signed_in);
            let state: SharedString = if let Some(short) = agent_setup::missing_status(cli, self.setup_reports.get(cli)) {
                short.into()
            } else {
                match action {
                    agent_setup::ProviderAction::Install => tr("pill.code.setup.statusNotInstalled").into(),
                    agent_setup::ProviderAction::SignIn | agent_setup::ProviderAction::Open => tr("pill.code.setup.statusNoSession").into(),
                    agent_setup::ProviderAction::Ready => tr("pill.code.setup.statusReady").into(),
                }
            };
            let (name, logo) =
                crate::agents::AGENTS.iter().find(|agent| agent.cli == cli).map(|agent| (agent.name, agent.logo)).unwrap_or((cli, "icons/agents/claude.svg"));
            let doing: AnyElement = match action {
                agent_setup::ProviderAction::Ready => div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(gpui_m3::Icon::new("check").size(px(16.)).color(t.accent))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.accent).child(tr("pill.code.setup.ready")))
                    .into_any_element(),
                agent_setup::ProviderAction::Open => {
                    let line = agent_setup::connect_command_resolved(cli);
                    div()
                        .flex_none()
                        .child(
                            gpui_m3::Button::new(("setup-provider-open", index), tr("pill.code.setup.open"))
                                .tonal()
                                .size(gpui_m3::ButtonSize::Small)
                                .disabled(busy)
                                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                                    view.choose_setup_provider(cli, cx);
                                    if let Some(line) = line.as_ref() {
                                        view.run_agent_command(line, &tf("pill.code.agentDetails.loginTitle", &[("name", &name)]), window, cx);
                                    }
                                })),
                        )
                        .into_any_element()
                }
                _ => {
                    let label = if action == agent_setup::ProviderAction::SignIn { tr("pill.code.setup.signIn") } else { tr("pill.code.setup.install") };
                    div()
                        .flex_none()
                        .child(
                            gpui_m3::Button::new(("setup-provider-go", index), label)
                                .tonal()
                                .size(gpui_m3::ButtonSize::Small)
                                .disabled(busy)
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.choose_setup_provider(cli, cx))),
                        )
                        .into_any_element()
                }
            };
            list = list.child(
                div()
                    .id(("setup-provider", index))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(t.r_ctl.min(14.)))
                    .bg(t.control)
                    .child(svg().path(logo).size(px(22.)).flex_none().text_color(t.text))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                            .child(div().text_size(px(12.)).text_color(t.muted).truncate().child(state)),
                    )
                    .child(doing),
            );
        }
        let mut card = div()
            .id("code-setup")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(tr("pill.code.setup.title")))
                            .child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.lead"))),
                    )
                    .child(
                        div().flex_none().child(
                            gpui_m3::Button::new("setup-recheck", checking)
                                .text()
                                .size(gpui_m3::ButtonSize::Small)
                                .icon("refresh")
                                .disabled(self.setup_checking)
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    if view.setup_run.is_none() {
                                        view.setup_failed = None;
                                    }
                                    view.load_setup(false, cx);
                                    let again = view
                                        .setup_run
                                        .as_ref()
                                        .map(|run| run.agent)
                                        .or_else(|| view.setup_failed.as_ref().map(|failed| failed.agent))
                                        .or(view.setup_selected);
                                    if let Some(cli) = again {
                                        view.refresh_agent_setup(cli, cx);
                                    }
                                })),
                        ),
                    ),
            )
            .child(list);
        if let Some(cli) = steps_for {
            let intro: SharedString = tf("pill.code.agentSetup.intro", &[("name", &agent_setup::agent_name(cli))]).into();
            let body: AnyElement = match self.agent_setup_steps(cli, cx) {
                Some(steps) => steps,
                None => div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.checking")).into_any_element(),
            };
            card = card.child(div().flex().flex_col().gap(px(6.)).child(div().text_size(px(12.5)).text_color(t.muted).child(intro)).child(body));
        }
        Some(card.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_sesion_sale_del_json_de_auth_status() {
        assert!(logged_in(r#"{ "loggedIn": true, "authMethod": "claude.ai" }"#));
        assert!(!logged_in(r#"{ "loggedIn": false }"#));
        assert!(!logged_in("Not logged in"));
        assert!(!logged_in(""));
    }

    #[test]
    fn sin_claude_listo_parte_con_otro_agente() {
        let visible = ["opencode", "cursor-agent"];
        // Sin nada guardado: Claude si está listo; si no, el primero que haya.
        assert_eq!(start_agent(None, true, &visible), None);
        assert_eq!(start_agent(None, false, &visible), Some("opencode"));
        // El último elegido gana mientras siga a mano.
        assert_eq!(start_agent(Some("cursor-agent"), true, &visible), Some("cursor-agent"));
        assert_eq!(start_agent(Some("claude"), true, &visible), None);
        // Claude elegido pero sin instalar o sin sesión: otro que sí esté.
        assert_eq!(start_agent(Some("claude"), false, &visible), Some("opencode"));
        // Uno que ya no está (o se ocultó): Claude si se puede.
        assert_eq!(start_agent(Some("grok"), true, &visible), None);
        // Sin ningún otro, Claude aunque falte algo: la tarjeta dice qué.
        assert_eq!(start_agent(None, false, &[]), None);
    }

    #[test]
    fn sin_elegido_no_hay_pasos_y_lo_que_corre_manda() {
        // Sin proveedor elegido no se asume ninguno.
        assert_eq!(setup_steps_for(None, None, None), None);
        assert_eq!(setup_steps_for(Some("codex"), None, None), Some("codex"));
        // Un paso corriendo o que falló manda sobre lo elegido.
        assert_eq!(setup_steps_for(Some("codex"), Some("claude"), None), Some("claude"));
        assert_eq!(setup_steps_for(Some("codex"), None, Some("opencode")), Some("opencode"));
        assert_eq!(setup_steps_for(Some("codex"), Some("claude"), Some("opencode")), Some("claude"));
    }

    #[test]
    fn con_un_proveedor_listo_la_tarjeta_no_se_muestra() {
        // Nada instalado: se muestra.
        assert!(!any_provider_connected(&[(false, None), (false, None)]));
        // Instalado y con sesión: conectado.
        assert!(any_provider_connected(&[(false, None), (true, Some(true))]));
        // Instalado sin dato de sesión (Cursor, Grok): cuenta como conectado.
        assert!(any_provider_connected(&[(true, None)]));
        // Instalado pero con sesión ausente, o sin instalar: no alcanza.
        assert!(!any_provider_connected(&[(true, Some(false)), (false, None)]));
        assert!(!any_provider_connected(&[(false, Some(true))]));
    }

    #[test]
    fn cada_proveedor_muestra_su_accion() {
        use super::super::agent_setup::{provider_action, ProviderAction};
        // Sin instalar: instalar, haya o no sesión.
        assert_eq!(provider_action("claude", false, None), ProviderAction::Install);
        assert_eq!(provider_action("codex", false, Some(false)), ProviderAction::Install);
        // Instalado con sesión ausente: entrar.
        assert_eq!(provider_action("claude", true, Some(false)), ProviderAction::SignIn);
        assert_eq!(provider_action("codex", true, Some(false)), ProviderAction::SignIn);
        // Con sesión: listo.
        assert_eq!(provider_action("opencode", true, Some(true)), ProviderAction::Ready);
        // Sin forma de saber la sesión (Cursor, Grok): instalado alcanza.
        assert_eq!(provider_action("cursor-agent", true, None), ProviderAction::Ready);
        assert_eq!(provider_action("grok", true, None), ProviderAction::Ready);
        // Antigravity sin sesión confirmada: se abre.
        assert_eq!(provider_action("agy", true, None), ProviderAction::Open);
        assert_eq!(provider_action("agy", true, Some(true)), ProviderAction::Ready);
    }

    #[test]
    fn los_pasos_son_los_de_cada_proveedor() {
        use super::super::agent_setup::{steps, Step};
        // Node, el CLI y la sesión, en orden.
        assert_eq!(steps("claude"), vec![Step::Node, Step::Cli, Step::SignIn]);
        assert_eq!(steps("codex"), vec![Step::Node, Step::Cli, Step::SignIn]);
        // Antigravity no tiene inicio de sesión por comando.
        assert_eq!(steps("agy"), vec![Step::Node, Step::Cli]);
        assert!(!steps("agy").contains(&Step::SignIn));
        // La lista cubre a los seis, en el orden del predeterminado.
        assert_eq!(setup_order(), vec!["claude", "codex", "opencode", "agy", "cursor-agent", "grok"]);
    }
}
