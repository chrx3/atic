//! «Conecta un proveedor para chatear»: lo que el chat necesita en la máquina, por
//! proveedor (Node para correrlos, su CLI y su sesión). Si ningún proveedor está listo,
//! el inicio muestra la tarjeta con una cuadrícula compacta de los seis para elegir
//! cuál conectar; debajo, el panel de acción del elegido con UN SOLO BOTÓN PRINCIPAL
//! por estado, siempre con la acción siguiente (`ProviderFlow`): instalar, entrar con
//! ayuda paso a paso, o empezar a chatear. Toda celda es el objetivo del clic y
//! ninguna se deshabilita mientras corre un paso; lo que corre se sigue en su panel
//! con «Ver la terminal».
//!
//! Basta un proveedor conectado: no tiene que ser Claude. La primera revisión elige
//! con qué agente parte una conversación nueva: el último que se usó o, si Claude no
//! está listo, uno que sí esté.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, svg, AnyElement, ClickEvent, Context, Corners, ElementId, FontWeight, SharedString};

use super::style::t;
use super::{acp, agent_setup, sidecar, CodeView};
use crate::i18n::{t as tr, tf};
use gpui_m3::interaction::keyboard_focus;

/// Cada cuánto se revisa mientras un paso corre en la terminal, y hasta cuándo.
const POLL: Duration = Duration::from_secs(3);
const POLL_FOR: Duration = Duration::from_secs(15 * 60);

/// Cada cuánto se revisa mientras un inicio de sesión está en curso, y hasta cuándo:
/// rápido un rato para detectarlo en el acto, luego al ritmo normal.
pub(super) const LOGIN_POLL: Duration = Duration::from_secs(2);
pub(super) const LOGIN_WATCH_FOR: Duration = Duration::from_secs(5 * 60);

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
    signed_in_with_env(claude, &[])
}

/// Lo mismo, con el env de la cuenta (su `CLAUDE_CONFIG_DIR`). Fase B lo usa
/// para revisar cada cuenta sin tocar la de siempre.
pub(super) fn signed_in_with_env(claude: &Path, env: &[(String, String)]) -> bool {
    let mut command = std::process::Command::new(claude);
    atic_agents::exe::apply_fresh_path(&mut command);
    for (name, value) in env {
        command.env(name, value);
    }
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

/// Lo que el panel de acción ofrece para el proveedor elegido. Todo proveedor es
/// elegible, también uno ya listo: elegirlo lo pone como agente del chat nuevo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SetupPanel {
    /// No está: instalarlo con su flujo completo.
    Install,
    /// Instalado sin sesión confirmada: entrar con su comando.
    SignIn,
    /// Antigravity sin sesión confirmada: se abre y se entra con Google ahí.
    Open,
    /// Instalado, con sesión y con cuota: confirmar para chatear con él.
    Ready,
    /// Instalado y con sesión, pero sin cuota hoy: avisar y dejar elegir otro.
    NoQuota,
}

/// Qué acción corresponde a cada estado, en el orden en que se revisa (primero lo
/// que falta para instalar, luego la cuota). Pura.
pub(super) fn setup_panel_for(cli: &'static str, installed: bool, signed_in: Option<bool>, quota_ok: bool) -> SetupPanel {
    if !installed {
        return SetupPanel::Install;
    }
    if signed_in == Some(false) {
        return SetupPanel::SignIn;
    }
    if !quota_ok {
        return SetupPanel::NoQuota;
    }
    match agent_setup::provider_action(cli, installed, signed_in) {
        agent_setup::ProviderAction::Install => SetupPanel::Install,
        agent_setup::ProviderAction::SignIn => SetupPanel::SignIn,
        agent_setup::ProviderAction::Open => SetupPanel::Open,
        agent_setup::ProviderAction::Ready => SetupPanel::Ready,
    }
}

/// El recorrido INSTALAR → INICIAR SESIÓN → LISTO de un proveedor en la tarjeta:
/// un solo botón principal por estado, siempre con la acción siguiente. Pura.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ProviderFlow {
    /// Sin instalar: «Instalar <nombre>».
    NotInstalled,
    /// Instalando: progreso con «Ver la terminal».
    Installing,
    /// Terminó con error: qué pasó, «Reintentar» y «Ver la terminal».
    InstallFailed,
    /// Instalado sin sesión: ayuda paso a paso e «Iniciar sesión».
    NeedsLogin,
    /// Entrando: ayuda contextual con «Ver la terminal».
    LoggingIn,
    /// Con sesión: «Listo» y «Empezar a chatear».
    Ready,
}

/// Lo que le puede pasar al recorrido. Pura.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ProviderEvent {
    StartInstall,
    InstallOk,
    InstallErr,
    StartLogin,
    LoginDetected,
    LoginTimeout,
    Recheck,
}

/// El estado siguiente. Lo que no avanza (mirar de nuevo, repetir un aviso) deja igual.
pub(super) fn next_flow(flow: ProviderFlow, event: ProviderEvent) -> ProviderFlow {
    use ProviderEvent as E;
    use ProviderFlow as F;
    match (flow, event) {
        (F::NotInstalled, E::StartInstall) | (F::InstallFailed, E::StartInstall) => F::Installing,
        (F::Installing, E::InstallOk) => F::NeedsLogin,
        (F::Installing, E::InstallErr) => F::InstallFailed,
        (F::NeedsLogin, E::StartLogin) | (F::LoggingIn, E::StartLogin) => F::LoggingIn,
        (F::NeedsLogin, E::LoginDetected) | (F::LoggingIn, E::LoginDetected) => F::Ready,
        (F::LoggingIn, E::LoginTimeout) => F::NeedsLogin,
        (F::Ready, E::StartInstall) => F::Installing,
        (F::Ready, E::StartLogin) => F::LoggingIn,
        _ => flow,
    }
}

/// En qué punto del recorrido va un proveedor, según lo detectado y lo que corre.
/// La cuota se mira aparte (`SetupPanel::NoQuota`); el inicio de sesión en curso
/// (`login_watch`: se abrió la terminal para entrar) cuenta como entrando aunque el
/// paso no corra como tal (Antigravity se abre, no corre un comando).
pub(super) fn flow_for(
    cli: &'static str,
    installed: bool,
    signed_in: Option<bool>,
    running: Option<agent_setup::Step>,
    failed: Option<agent_setup::Step>,
    login_watch: bool,
) -> ProviderFlow {
    use agent_setup::Step as S;
    use ProviderFlow as F;
    match running {
        Some(S::Node) | Some(S::Cli) => return F::Installing,
        Some(S::SignIn) => return F::LoggingIn,
        None => {}
    }
    if matches!(failed, Some(S::Node) | Some(S::Cli)) {
        return F::InstallFailed;
    }
    if !installed {
        return F::NotInstalled;
    }
    // Entrar falló: se enseña el error, no se finge que sigue entrando.
    if login_watch && failed.is_none() {
        return F::LoggingIn;
    }
    if signed_in == Some(false) || (cli == "agy" && signed_in != Some(true)) {
        return F::NeedsLogin;
    }
    F::Ready
}

impl CodeView {
    /// Empieza a esperar el inicio de sesión: la tarjeta enseña la ayuda y el sondeo
    /// va rápido un rato para detectarlo en el acto.
    pub(super) fn begin_login_watch(&mut self, cli: &'static str) {
        self.setup_login = Some((cli, Instant::now() + LOGIN_WATCH_FOR));
    }

    /// Si hay un inicio de sesión en curso (para el sondeo rápido).
    pub(super) fn login_watching(&self) -> bool {
        self.setup_login.is_some_and(|(_, until)| Instant::now() < until)
    }
}

/// De quién es el panel de acción: el elegido manda; sin elegido, un paso que corre
/// o que falló; sin nada no hay panel. Pura: sin elegido no hay acción.
pub(super) fn setup_panel_target(
    selected: Option<&'static str>,
    run: Option<&'static str>,
    failed: Option<&'static str>,
) -> Option<&'static str> {
    selected.or(run).or(failed)
}

/// Preselección para la pantalla: si hay exactamente un proveedor listo, ese; si
/// no, ninguno (no se asume ninguno). Pura.
pub(super) fn setup_preselect(ready: &[&'static str]) -> Option<&'static str> {
    if ready.len() == 1 { Some(ready[0]) } else { None }
}

/// Los pasos que le faltan al proveedor, en orden. La sesión sin dato cuenta como
/// pendiente: «Instalar lo que falta» la pide al llegar a ella. Pura: para la lista
/// compacta del panel.
pub(super) fn setup_pending(cli: &'static str, report: &agent_setup::Report) -> Vec<agent_setup::Step> {
    agent_setup::steps(cli).into_iter().filter(|step| !report.done(*step, cli)).collect()
}

/// Si algún proveedor sirve (instalado y sin sesión ausente): con uno la tarjeta sobra.
/// Pura.
pub(super) fn any_provider_connected(checks: &[(bool, Option<bool>)]) -> bool {
    checks.iter().any(|(installed, signed_in)| agent_setup::provider_connected(*installed, *signed_in))
}

impl CodeView {
    /// Revisa en segundo plano. Con `poll`, sigue revisando mientras falte algo (un
    /// paso corriendo en la terminal), hasta `POLL_FOR`. Con un inicio de sesión en
    /// curso (`begin_login_watch`), revisa rápido (`LOGIN_POLL`) hasta
    /// `LOGIN_WATCH_FOR` para detectarlo en el acto y vuelve al ritmo normal después.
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
            // El inicio de sesión en curso se revisa con su sesión, vaya en el agente que vaya.
            let watch = this.update(cx, |view, _| view.setup_login).unwrap_or(None);
            let (found, claude, others, reports) = cx
                .background_spawn(async move {
                    let (found, claude, others) = check();
                    let mut reports = vec![("claude", agent_setup::inspect("claude", false))];
                    if let Some(cli) = acp {
                        reports.push((cli, agent_setup::inspect(cli, true)));
                    }
                    if let Some((cli, _)) = watch.filter(|(cli, _)| Some(*cli) != acp && *cli != "claude") {
                        reports.push((cli, agent_setup::inspect(cli, true)));
                    }
                    (found, claude, others, reports)
                })
                .await;
            let (again, fast) = this
                .update(cx, |view, cx| {
                    view.setup_checking = false;
                    for (cli, mut report) in reports {
                        if cli == "claude" {
                            report.signed_in = found.claude.then_some(found.signed_in);
                        }
                        view.store_setup_report(cli, report);
                    }
                    if view.setup.is_none() {
                        view.pick_start_agent(found, others, claude, cx);
                    }
                    // Claude Code recién instalado: el agente que haya quedado vivo sin él
                    // (si se intentó chatear antes) se cierra y la próxima petición lo
                    // levanta con la ruta nueva.
                    if found.claude && view.setup.is_some_and(|setup| !setup.claude) {
                        view.sidecar.shutdown();
                    }
                    if view.setup != Some(found) {
                        view.setup = Some(found);
                        cx.notify();
                    }
                    view.reconcile_default_provider(cx);
                    // Inicio de sesión en curso: detectado (`LoginDetected`, la tarjeta
                    // se actualiza sola) o vencido (`LoginTimeout`, al ritmo normal).
                    if let Some((cli, until)) = view.setup_login {
                        let signed = view.setup_reports.get(cli).and_then(|report| report.signed_in);
                        if signed == Some(true) {
                            view.setup_login = None;
                            view.setup_fresh_install = None;
                            // Entró: se olvida lo anotado y se vuelve a sondear al
                            // agente en segundo plano, para que el menú muestre
                            // sus modelos y la tarjeta pase a «Listo».
                            view.clear_provider_note(Some(cli));
                            if acp::agent(cli).is_some() {
                                view.refresh_agent(cli, cx);
                            }
                            cx.notify();
                        } else if Instant::now() >= until {
                            view.setup_login = None;
                            cx.notify();
                        }
                    }
                    let polling = view.setup_poll_until.is_some_and(|until| Instant::now() < until);
                    let watching = view.setup_login.is_some();
                    let again = (polling && !found.ready()) || watching;
                    if again {
                        view.setup_checking = true;
                    } else {
                        view.setup_poll_until = None;
                    }
                    (again, watching)
                })
                .unwrap_or((false, false));
            if !again {
                break;
            }
            cx.background_executor().timer(if fast { LOGIN_POLL } else { POLL }).await;
        })
        .detach();
    }

    /// La primera vez: lo último elegido en cada agente ACP vuelve a sus borradores, y la
    /// conversación nueva parte con el agente que toca (`start_agent`).
    fn pick_start_agent(&mut self, found: Setup, others: Vec<&'static str>, claude: Option<PathBuf>, cx: &mut Context<Self>) {
        for (cli, draft) in self.acp_drafts.iter_mut() {
            if let Some(wanted) = self.configs.acp_choices.get(*cli) {
                draft.apply_wanted(wanted);
            }
        }
        // La lista de instalados la llena también `CodeView::new`; lo que se vio aquí sirve
        // si esta revisión termina antes (con su aviso si hay consolas abiertas).
        self.apply_installed(others, claude, cx);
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
        if self.setup_fresh_install.is_some_and(|fresh| fresh != cli) {
            self.setup_fresh_install = None;
        }
        self.setup_selected = Some(cli);
        self.choose_agent(if cli == "claude" { None } else { Some(cli) }, cx);
        self.refresh_agent_setup(cli, cx);
    }

    /// Lo que se sabe de un proveedor para la lista: instalado y sesión (`None`: aún
    /// sin revisar). Lo observado manda sobre lo revisado: si el agente pidió
    /// entrar, consta sin sesión; Antigravity sin evidencia usa el llavero, como
    /// en `provider_states`, para que la tarjeta no diga «Listo» de más.
    pub(super) fn setup_row_state(&self, cli: &'static str) -> (bool, Option<bool>) {
        let report = self.setup_reports.get(cli);
        let installed = if cli == "claude" {
            self.setup.is_some_and(|setup| setup.claude) || self.claude_path.is_some() || report.is_some_and(|report| report.cli)
        } else {
            self.acp_installed.contains(&cli) || report.is_some_and(|report| report.cli)
        };
        let mut signed_in = match cli {
            "claude" => report.and_then(|report| report.signed_in).or_else(|| self.setup.map(|setup| setup.signed_in)),
            _ => report.and_then(|report| report.signed_in),
        };
        if self.provider_note(Some(cli)).is_some_and(|note| note.failure == super::provider_error::ProviderFailure::NeedsLogin) {
            signed_in = Some(false);
        } else if cli == "agy" && signed_in.is_none() {
            signed_in = Some(Self::agy_keyring_session());
        }
        (installed, signed_in)
    }

    /// La tarjeta del inicio cuando ningún proveedor está listo; `None` si alguno sirve
    /// (el chat usa ese) o aún no se revisa (así no parpadea para quien ya tiene todo).
    /// Cuadrícula compacta para elegir proveedor (toda la celda es el clic; la elegida
    /// lleva borde de acento y anillo marcado) y, debajo a ancho completo, el panel de
    /// acción del elegido: sus pasos y un solo botón principal. Un paso que corre o que
    /// falló se ve en su propia celda y en su panel al elegirlo; elegir otro mientras
    /// tanto está permitido y no pierde lo que ya corre.
    pub(super) fn setup_card(&self, window: &mut gpui::Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let run = self.setup_run.as_ref().map(|run| run.agent);
        let failed = self.setup_failed.as_ref().map(|failed| failed.agent);
        if run.or(failed).is_none() && (self.setup.is_none() || !self.no_provider_ready(cx)) {
            return None;
        }
        let t = t();
        // Estado por proveedor: la cuadrícula y el panel usan lo mismo (instalado,
        // sesión y cuota, como `provider_states`, sin cambiarlo).
        let mut cells: Vec<(&'static str, SetupPanel)> = Vec::new();
        for cli in setup_order() {
            let (installed, signed_in) = self.setup_row_state(cli);
            let quota_ok = !self.migrate_quota_hit(cli, cx).0;
            cells.push((cli, setup_panel_for(cli, installed, signed_in, quota_ok)));
        }
        // Sin elegido, un único proveedor listo viene preseleccionado en pantalla:
        // elegirlo de verdad lo confirma como agente del chat nuevo.
        let ready: Vec<&'static str> = cells.iter().filter(|cell| cell.1 == SetupPanel::Ready).map(|cell| cell.0).collect();
        let selected = self.setup_selected.or(setup_preselect(&ready));
        // Cuadrícula adaptable (3 columnas en ancho normal, 2 si es angosto): cada
        // celda es el objetivo del clic, sin botones dentro, y nunca se deshabilita.
        let mut grid = div().flex().flex_wrap().gap(px(8.));
        for (index, (cli, panel)) in cells.iter().enumerate() {
            let cli = *cli;
            let panel = *panel;
            let chosen = selected == Some(cli);
            let running = run == Some(cli);
            // El color nunca va solo: siempre con su texto de estado.
            let status: SharedString = if running {
                tr("pill.code.setup.installing").into()
            } else if let Some(short) = agent_setup::missing_status(cli, self.setup_reports.get(cli)) {
                short.into()
            } else {
                match panel {
                    SetupPanel::Install => tr("pill.code.setup.statusNotInstalled").into(),
                    SetupPanel::SignIn | SetupPanel::Open => tr("pill.code.setup.statusNoSession").into(),
                    SetupPanel::Ready => tr("pill.code.setup.statusReady").into(),
                    SetupPanel::NoQuota => tr("pill.code.setup.statusNoQuota").into(),
                }
            };
            let dot = if running {
                t.accent
            } else {
                match panel {
                    SetupPanel::Install => t.muted,
                    SetupPanel::SignIn | SetupPanel::Open | SetupPanel::NoQuota => t.warn,
                    SetupPanel::Ready => t.ok,
                }
            };
            let (name, logo) =
                crate::agents::AGENTS.iter().find(|agent| agent.cli == cli).map(|agent| (agent.name, agent.logo)).unwrap_or((cli, "icons/agents/claude.svg"));
            let state_mark = if running {
                gpui_m3::LoadingIndicator::new().size(px(12.)).into_any_element()
            } else {
                div().size(px(8.)).flex_none().rounded_full().bg(dot).into_any_element()
            };
            let ring = div()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .size(px(18.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .when(chosen, |el| el.border_2().border_color(t.accent).child(div().size(px(8.)).rounded_full().bg(t.accent)))
                .when(!chosen, |el| el.border_1().border_color(t.muted.opacity(0.5)));
            // Tab llega a cada proveedor y Enter o Espacio lo eligen (su `on_click`),
            // con el anillo de foco de M3.
            let cell_id = ElementId::from(("setup-provider", index));
            grid = grid.child(keyboard_focus(
                div()
                    .id(cell_id.clone())
                    .relative()
                    .flex_1()
                    .min_w(px(190.))
                    .min_h(px(72.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(12.))
                    // Con el anillo arriba a la derecha, el texto deja ese hueco para no pisarlo.
                    .pr(px(32.))
                    .py(px(10.))
                    .overflow_hidden()
                    .rounded(px(12.))
                    .cursor_pointer()
                    .when(chosen, |el| el.border_2().border_color(t.accent).bg(t.accent_soft))
                    .when(!chosen, |el| el.border_1().border_color(t.border).bg(t.control).hover(|hover| hover.bg(t.hover)))
                    .child(svg().path(logo).size(px(28.)).flex_none().text_color(t.text))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .overflow_hidden()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).truncate().child(name))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w(px(0.))
                                    .text_size(px(12.))
                                    .text_color(t.muted)
                                    .child(state_mark)
                                    .child(div().flex_1().min_w(px(0.)).truncate().child(status)),
                            ),
                    )
                    .child(ring)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.choose_setup_provider(cli, cx))),
                &cell_id,
                Corners::all(px(12.)),
                false,
                window,
                cx,
            ));
        }
        let checking: SharedString = if self.setup_checking { tr("pill.code.setup.checking").into() } else { tr("pill.code.setup.recheck").into() };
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
                                    // Volver a revisar olvida lo observado y vuelve a
                                    // sondear a cada agente en segundo plano (nunca en
                                    // `render`): si responde, queda listo; si pide
                                    // entrar, se vuelve a anotar con su botón.
                                    view.clear_provider_notes();
                                    for cli in view.visible_acp() {
                                        view.refresh_agent(cli, cx);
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
            .child(grid);
        // El panel de acción, a ancho completo y pegado a la cuadrícula: sin cajas
        // dentro de cajas, solo una línea que lo separa.
        card = card.child(div().h(px(1.)).w_full().bg(t.border));
        let target = setup_panel_target(selected, run, failed);
        let body: AnyElement = match selected {
            Some(cli) => self.setup_action_panel(cli, cx),
            None => match target {
                Some(cli) => match self.agent_setup_steps(cli, cx) {
                    Some(steps) => steps,
                    None => div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.checking")).into_any_element(),
                },
                None => div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.pickNone")).into_any_element(),
            },
        };
        card = card.child(body);
        Some(card.into_any_element())
    }

    /// El botón secundario «Ver la terminal»: el paso corre ahí a la vista.
    fn setup_view_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        gpui_m3::Button::new("setup-terminal", tr("pill.code.setup.viewTerminal"))
            .text()
            .size(gpui_m3::ButtonSize::Small)
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                view.terminals.update(cx, |terminals, cx| terminals.show(window, cx));
            }))
            .into_any_element()
    }

    /// El panel de acción del proveedor elegido: UN SOLO BOTÓN PRINCIPAL por estado,
    /// siempre con la acción siguiente (ver `flow_for`). Sin instalar enseña lo que
    /// falta; al pedir la sesión, la ayuda paso a paso; al terminar, el éxito en verde.
    fn setup_action_panel(&self, cli: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let name = agent_setup::agent_name(cli);
        // Instalado, con sesión y sin cuota: avisar y dejar elegir otro (sin flujo).
        if self.migrate_quota_hit(cli, cx).0 {
            return div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(tf("pill.code.setup.quotaTitle", &[("name", &name)])),
                )
                .child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.quotaHint")))
                .into_any_element();
        }
        let (installed, signed_in) = self.setup_row_state(cli);
        let running = self.setup_run.as_ref().filter(|run| run.agent == cli).map(|run| run.step);
        let failed = self.setup_failed.as_ref().filter(|failed| failed.agent == cli);
        let watching = self.setup_login.is_some_and(|(watched, _)| watched == cli);
        let flow = flow_for(cli, installed, signed_in, running, failed.map(|failed| failed.step), watching);
        // Lo recién instalado se celebra en verde al pedir la sesión.
        let fresh = self.setup_fresh_install == Some(cli);
        let (title, action): (SharedString, Option<AnyElement>) = match flow {
            ProviderFlow::NotInstalled => (
                tf("pill.code.setup.installTitle", &[("name", &name)]).into(),
                Some(
                    gpui_m3::Button::new("setup-primary", tf("pill.code.setup.installName", &[("name", &name)]))
                        .filled()
                        .size(gpui_m3::ButtonSize::Small)
                        .icon("import")
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.start_agent_setup(cli, None, window, cx)))
                        .into_any_element(),
                ),
            ),
            ProviderFlow::Installing => (tr("pill.code.setup.installing").into(), Some(self.setup_view_terminal(cx))),
            ProviderFlow::InstallFailed => {
                let step = failed.map(|failed| failed.step).unwrap_or(agent_setup::Step::Cli);
                (
                    tf("pill.code.setup.installTitle", &[("name", &name)]).into(),
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                gpui_m3::Button::new("setup-primary", tr("pill.code.agentSetup.retry"))
                                    .filled()
                                    .size(gpui_m3::ButtonSize::Small)
                                    .icon("refresh")
                                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.start_agent_setup(cli, Some(step), window, cx))),
                            )
                            .child(self.setup_view_terminal(cx))
                            .into_any_element(),
                    ),
                )
            }
            ProviderFlow::NeedsLogin => (
                tf("pill.code.agentSetup.signInTitle", &[("name", &name)]).into(),
                Some(
                    gpui_m3::Button::new("setup-primary", tr("pill.code.setup.signIn"))
                        .filled()
                        .size(gpui_m3::ButtonSize::Small)
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            if cli == "agy" {
                                // Sin comando de sesión: se abre y se entra con Google ahí.
                                if let Some(line) = agent_setup::connect_command_resolved(cli) {
                                    view.begin_login_watch(cli);
                                    view.run_agent_command(&line, &tf("pill.code.agentDetails.loginTitle", &[("name", &name)]), window, cx);
                                }
                            } else {
                                view.start_agent_setup(cli, Some(agent_setup::Step::SignIn), window, cx);
                            }
                        }))
                        .into_any_element(),
                ),
            ),
            ProviderFlow::LoggingIn => (tf("pill.code.agentSetup.signInTitle", &[("name", &name)]).into(), Some(self.setup_view_terminal(cx))),
            ProviderFlow::Ready => (
                tf("pill.code.setup.readyChat", &[("name", &name)]).into(),
                Some(
                    gpui_m3::Button::new("setup-primary", tr("pill.code.setup.startChat"))
                        .filled()
                        .size(gpui_m3::ButtonSize::Small)
                        .icon("check")
                        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                            view.choose_setup_provider(cli, cx);
                            view.focus_composer(window, cx);
                        }))
                        .into_any_element(),
                ),
            ),
        };
        // El éxito final va en verde (con su texto, nunca el color solo).
        let title_color = if flow == ProviderFlow::Ready { t.ok } else { t.text };
        let mut panel_el = div().flex().flex_col().gap(px(6.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(title_color)
                        .child(title),
                )
                .when_some(action, |el, action| el.child(div().flex_none().child(action))),
        );
        match flow {
            ProviderFlow::NotInstalled => {
                match self.setup_reports.get(cli) {
                    Some(report) => {
                        let pending = setup_pending(cli, report);
                        for (position, step) in agent_setup::steps(cli).into_iter().enumerate() {
                            let done = !pending.contains(&step);
                            let mark = if done {
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(t.accent)
                                    .child(gpui_m3::Icon::new("check").size(px(12.)).color(t.on_accent))
                                    .into_any_element()
                            } else {
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(t.muted.opacity(0.5))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.muted)
                                    .child((position + 1).to_string())
                                    .into_any_element()
                            };
                            panel_el = panel_el.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(mark)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_size(px(12.5))
                                            .text_color(if done { t.muted } else { t.text })
                                            .truncate()
                                            .child(agent_setup::step_title(step, cli)),
                                    ),
                            );
                        }
                    }
                    None => {
                        panel_el = panel_el.child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.checking")));
                    }
                }
            }
            ProviderFlow::Installing => {
                panel_el = panel_el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(gpui_m3::LoadingIndicator::new().size(px(16.)))
                        .child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.setup.installingNote"))),
                );
            }
            ProviderFlow::InstallFailed => {
                if let Some(failure) = failed {
                    panel_el = panel_el.child(div().text_size(px(12.5)).text_color(t.bad).child(failure.message.clone()));
                    if failure.node_download {
                        panel_el = panel_el.child(
                            div().pt(px(4.)).child(
                                gpui_m3::Button::new("setup-node-site", tr("pill.code.agentSetup.openNodeSite"))
                                    .text()
                                    .size(gpui_m3::ButtonSize::Small)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                        if let Err(error) = crate::launcher::shell_open(agent_setup::NODE_DOWNLOAD) {
                                            view.show_toast(error, cx);
                                        }
                                    })),
                            ),
                        );
                    }
                }
            }
            ProviderFlow::NeedsLogin | ProviderFlow::LoggingIn => {
                if fresh {
                    panel_el = panel_el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(gpui_m3::Icon::new("check").size(px(14.)).color(t.ok))
                            .child(div().text_size(px(12.5)).text_color(t.ok).child(tf("pill.code.setup.installedOk", &[("name", &name)]))),
                    );
                }
                match agent_setup::login_help(cli) {
                    Some(help) => {
                        panel_el = panel_el.child(login_help_steps(&help));
                    }
                    None => {
                        panel_el = panel_el.child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.agentSetup.signInDesc")));
                    }
                }
                if flow == ProviderFlow::LoggingIn {
                    panel_el = panel_el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(gpui_m3::LoadingIndicator::new().size(px(16.)))
                            .child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.agentSetup.signingIn"))),
                    );
                }
            }
            ProviderFlow::Ready => {}
        }
        panel_el.into_any_element()
    }
}

/// La ayuda paso a paso para entrar, en palabras llanas (ver `login_help`): pasos
/// numerados y una frase de cierre.
fn login_help_steps(help: &agent_setup::LoginHelp) -> AnyElement {
    let t = t();
    let mut list = div().flex().flex_col().gap(px(4.));
    for (index, step) in help.steps.iter().enumerate() {
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(18.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(t.muted.opacity(0.5))
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted)
                        .child((index + 1).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(tr(step)),
                ),
        );
    }
    list.child(div().pl(px(26.)).text_size(px(12.)).text_color(t.muted).child(tr(help.note))).into_any_element()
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
    fn el_panel_es_del_elegido_y_sin_elegido_no_hay_accion() {
        // Sin proveedor elegido no se asume ninguno.
        assert_eq!(setup_panel_target(None, None, None), None);
        assert_eq!(setup_panel_target(Some("codex"), None, None), Some("codex"));
        // El elegido manda sobre lo que corre o falló de otro.
        assert_eq!(setup_panel_target(Some("codex"), Some("claude"), None), Some("codex"));
        assert_eq!(setup_panel_target(Some("codex"), None, Some("opencode")), Some("codex"));
        // Sin elegido, un paso que corre o falló sí muestra de quién es.
        assert_eq!(setup_panel_target(None, Some("claude"), Some("opencode")), Some("claude"));
        assert_eq!(setup_panel_target(None, None, Some("opencode")), Some("opencode"));
    }

    #[test]
    fn cada_estado_tiene_su_panel() {
        // Sin instalar: instalar, haya o no cuota.
        assert_eq!(setup_panel_for("codex", false, None, true), SetupPanel::Install);
        assert_eq!(setup_panel_for("codex", false, Some(false), false), SetupPanel::Install);
        // Instalado sin sesión: entrar, aunque tenga cuota.
        assert_eq!(setup_panel_for("codex", true, Some(false), true), SetupPanel::SignIn);
        assert_eq!(setup_panel_for("claude", true, Some(false), false), SetupPanel::SignIn);
        // Instalado con sesión pero sin cuota: aviso, no instalación.
        assert_eq!(setup_panel_for("codex", true, Some(true), false), SetupPanel::NoQuota);
        assert_eq!(setup_panel_for("opencode", true, None, false), SetupPanel::NoQuota);
        // Instalado con sesión y cuota: listo...
        assert_eq!(setup_panel_for("codex", true, Some(true), true), SetupPanel::Ready);
        assert_eq!(setup_panel_for("cursor-agent", true, None, true), SetupPanel::Ready);
        // ...salvo Antigravity sin sesión confirmada, que se abre.
        assert_eq!(setup_panel_for("agy", true, None, true), SetupPanel::Open);
        assert_eq!(setup_panel_for("agy", true, Some(true), true), SetupPanel::Ready);
    }

    #[test]
    fn todo_proveedor_se_puede_elegir() {
        // Los seis tienen panel instalados o no, con sesión o sin ella: ninguno es
        // inelegible. Elegir uno listo lo pone como agente del chat nuevo.
        for cli in setup_order() {
            let _ = setup_panel_for(cli, false, None, true);
            let _ = setup_panel_for(cli, true, None, true);
            let _ = setup_panel_for(cli, true, Some(true), true);
        }
        assert_eq!(setup_panel_for("codex", true, Some(true), true), SetupPanel::Ready);
    }

    #[test]
    fn el_flujo_avanza_instalar_entrar_listo() {
        use ProviderEvent as E;
        use ProviderFlow as F;
        // Instalar: empieza, termina bien (pide la sesión) o mal (reintenta).
        assert_eq!(next_flow(F::NotInstalled, E::StartInstall), F::Installing);
        assert_eq!(next_flow(F::Installing, E::InstallOk), F::NeedsLogin);
        assert_eq!(next_flow(F::Installing, E::InstallErr), F::InstallFailed);
        assert_eq!(next_flow(F::InstallFailed, E::StartInstall), F::Installing);
        // Entrar: empieza, se detecta o vence y se vuelve a pedir.
        assert_eq!(next_flow(F::NeedsLogin, E::StartLogin), F::LoggingIn);
        assert_eq!(next_flow(F::LoggingIn, E::LoginDetected), F::Ready);
        assert_eq!(next_flow(F::NeedsLogin, E::LoginDetected), F::Ready);
        assert_eq!(next_flow(F::LoggingIn, E::LoginTimeout), F::NeedsLogin);
        // Listo aguanta miradas y reinstalaciones o sesiones nuevas.
        assert_eq!(next_flow(F::Ready, E::Recheck), F::Ready);
        assert_eq!(next_flow(F::Ready, E::LoginDetected), F::Ready);
        assert_eq!(next_flow(F::Ready, E::StartInstall), F::Installing);
        assert_eq!(next_flow(F::Ready, E::StartLogin), F::LoggingIn);
        // Lo que no avanza deja igual.
        assert_eq!(next_flow(F::NotInstalled, E::Recheck), F::NotInstalled);
        assert_eq!(next_flow(F::NotInstalled, E::LoginDetected), F::NotInstalled);
        assert_eq!(next_flow(F::Installing, E::Recheck), F::Installing);
        assert_eq!(next_flow(F::Installing, E::StartLogin), F::Installing);
        assert_eq!(next_flow(F::InstallFailed, E::Recheck), F::InstallFailed);
        assert_eq!(next_flow(F::NeedsLogin, E::Recheck), F::NeedsLogin);
        assert_eq!(next_flow(F::NeedsLogin, E::InstallOk), F::NeedsLogin);
        assert_eq!(next_flow(F::LoggingIn, E::Recheck), F::LoggingIn);
        assert_eq!(next_flow(F::LoggingIn, E::InstallOk), F::LoggingIn);
    }

    #[test]
    fn cada_estado_tiene_su_flujo() {
        use agent_setup::Step as S;
        use ProviderFlow as F;
        // Lo que corre manda: instalar o entrar.
        assert_eq!(flow_for("codex", false, None, Some(S::Node), None, false), F::Installing);
        assert_eq!(flow_for("codex", true, None, Some(S::Cli), None, false), F::Installing);
        assert_eq!(flow_for("codex", true, Some(false), Some(S::SignIn), None, false), F::LoggingIn);
        // Falló instalando: reintentar. Falló entrando: se pide de nuevo.
        assert_eq!(flow_for("codex", true, None, None, Some(S::Cli), false), F::InstallFailed);
        assert_eq!(flow_for("codex", false, None, None, Some(S::Node), false), F::InstallFailed);
        assert_eq!(flow_for("codex", true, Some(false), None, Some(S::SignIn), false), F::NeedsLogin);
        // Sin instalar: instalar. Instalado sin sesión: entrar.
        assert_eq!(flow_for("codex", false, None, None, None, false), F::NotInstalled);
        assert_eq!(flow_for("codex", true, Some(false), None, None, false), F::NeedsLogin);
        // Antigravity instalado sin sesión confirmada: entrar (se abre).
        assert_eq!(flow_for("agy", true, None, None, None, false), F::NeedsLogin);
        assert_eq!(flow_for("agy", true, Some(true), None, None, false), F::Ready);
        // Con sesión: listo. Entrando (aunque corra fuera, como `agy`): entrando.
        assert_eq!(flow_for("opencode", true, Some(true), None, None, false), F::Ready);
        assert_eq!(flow_for("cursor-agent", true, None, None, None, false), F::Ready);
        assert_eq!(flow_for("agy", true, None, None, None, true), F::LoggingIn);
        assert_eq!(flow_for("codex", true, Some(false), None, None, true), F::LoggingIn);
        // Pero si entrar falló, se enseña el error aunque siga la espera.
        assert_eq!(flow_for("codex", true, Some(false), None, Some(S::SignIn), true), F::NeedsLogin);
    }

    #[test]
    fn el_panel_muestra_los_pasos_de_cada_proveedor() {
        use super::super::agent_setup::{Report, Step};
        fn report(node: bool, npm: bool, cli: bool, signed_in: Option<bool>) -> Report {
            Report {
                node: node.then(|| std::path::PathBuf::from("/x/node")),
                npm: npm.then(|| std::path::PathBuf::from("/x/npm")),
                broken_node: false,
                cli,
                desktop: false,
                signed_in,
            }
        }
        // Fresco: Node, el CLI y la sesión, en orden...
        assert_eq!(setup_pending("codex", &report(false, false, false, None)), vec![Step::Node, Step::Cli, Step::SignIn]);
        // ...salvo Antigravity, que no tiene inicio de sesión por comando.
        assert_eq!(setup_pending("agy", &report(false, false, false, None)), vec![Step::Node, Step::Cli]);
        // Con Node y CLI, la sesión pendiente si no hay dato o se sabe que falta.
        assert_eq!(setup_pending("codex", &report(true, true, true, None)), vec![Step::SignIn]);
        assert_eq!(setup_pending("codex", &report(true, true, true, Some(false))), vec![Step::SignIn]);
        // Todo listo: nada pendiente.
        assert!(setup_pending("opencode", &report(true, true, true, Some(true))).is_empty());
    }

    #[test]
    fn uno_solo_listo_viene_preseleccionado() {
        assert_eq!(setup_preselect(&[]), None);
        assert_eq!(setup_preselect(&["codex"]), Some("codex"));
        assert_eq!(setup_preselect(&["codex", "opencode"]), None);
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
