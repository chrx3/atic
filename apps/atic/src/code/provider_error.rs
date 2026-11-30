//! Los fallos de un proveedor de IA en lenguaje simple.
//!
//! Cuando un agente no puede responder (sin sesión, sin cuota, sin red, sin
//! programa…), el chat no muestra su texto crudo en una burbuja roja: muestra
//! una tarjeta con un título corto, una frase de qué pasó y qué hacer, el
//! botón que lleva al paso siguiente y el texto técnico plegado en «Ver
//! detalles». Una sola tarjeta por fallo: los avisos repetidos del mismo turno
//! se fusionan en vez de apilarse.
//!
//! `classify_provider_error` es pura (el texto del agente → el tipo de fallo)
//! para poder probarla con textos reales de cada agente.

use crate::i18n::{t, tf};
use super::config::{Provider, ProviderState};

/// Cómo falló el proveedor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderFailure {
    /// Hay que entrar con la cuenta (falta la sesión o la clave no vale).
    NeedsLogin,
    /// El programa no está en este equipo.
    NotInstalled,
    /// Llegó a su límite de uso.
    NoQuota,
    /// No hay red o el agente no contesta a tiempo.
    Offline,
    /// El programa está pero no arrancó (carpeta de trabajo ausente, permisos…).
    CantStart,
    /// Falló por otro motivo: se reintenta y el detalle técnico lo explica.
    Other,
}

/// Lo último que un proveedor dijo de su sesión: la evidencia observada de
/// que hay que entrar. No alcanza con lo instalado ni con el llavero (en una
/// máquina nueva el llavero puede decir que hay sesión mientras el agente
/// responde «Authentication required»): lo que el propio agente dice manda.
///
/// Se anota cuando el sondeo de opciones o la apertura de una sesión falla con
/// `NeedsLogin` y se olvida cuando el proveedor responde, cuando termina bien
/// su inicio de sesión o al volver a revisar. Pura, para probarla.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderNote {
    pub failure: ProviderFailure,
    pub at: std::time::Instant,
}

impl ProviderNote {
    pub fn new(failure: ProviderFailure) -> Self {
        Self { failure, at: std::time::Instant::now() }
    }
}

/// Cuánto vale lo observado: 30 minutos o hasta nueva evidencia. Una nota
/// vieja no bloquea para siempre si el usuario entró por fuera.
pub const PROVIDER_NOTE_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// ¿Sigue vigente la nota? Pura.
pub fn note_active(note: &ProviderNote) -> bool {
    note.at.elapsed() < PROVIDER_NOTE_TTL
}

/// Con sesión según lo detectado, salvo que el proveedor haya pedido entrar
/// (nota vigente de `NeedsLogin`). Pura: `None` sin evidencia.
pub fn observed_signed_in(note: Option<&ProviderNote>, detected: bool) -> bool {
    if note.is_some_and(|note| note.failure == ProviderFailure::NeedsLogin && note_active(note)) {
        return false;
    }
    detected
}

/// ¿Merece guardarse lo que dijo el agente? Solo habla de la sesión o de que
/// no arrancó (lo que el menú distingue de «sin modelos»): la cuota va por su
/// lado y la red se dice al reintentar, sin manchar el estado. Pura.
pub fn should_record_note(failure: ProviderFailure) -> bool {
    matches!(failure, ProviderFailure::NeedsLogin | ProviderFailure::CantStart)
}

static NOTES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<&'static str, ProviderNote>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn store() -> std::sync::MutexGuard<'static, std::collections::HashMap<&'static str, ProviderNote>> {
    NOTES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Publica una nota para los sitios que no ven la vista (el onboarding lee lo
/// mismo que Atic Code). La vista llama a esto junto con su propio registro.
pub fn note_store_record(cli: &'static str, note: ProviderNote) {
    store().insert(cli, note);
}

/// Olvida lo publicado de un proveedor.
pub fn note_store_clear(cli: &'static str) {
    store().remove(cli);
}

/// Olvida todo lo publicado (el botón «Volver a revisar»).
pub fn note_store_clear_all() {
    store().clear();
}

/// La nota vigente de un proveedor para otro sitio (`None`: sin evidencia o
/// caducada). El agente de Claude va con `"claude"`.
pub fn stored_note(cli: &'static str) -> Option<ProviderNote> {
    store().get(&cli).filter(|note| note_active(note)).copied()
}

/// Lo que ofrece la tarjeta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureAction {
    /// Vuelve a mandar el mismo mensaje.
    Retry,
    /// Abre el login del proveedor en la consola de Atic.
    Login,
    /// Instala el programa con su flujo de Atic Code.
    Install,
    /// Abre el menú para cambiar de proveedor.
    ChooseProvider,
}

/// La tarjeta de un fallo: quién falló, cómo, el texto técnico original y el
/// mensaje del usuario para reintentarlo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFailureCard {
    /// El agente (`None`: Claude). Es `&'static str` como `Chat::acp`.
    pub agent: Option<&'static str>,
    pub failure: ProviderFailure,
    /// El texto técnico tal cual llegó (va plegado en «Ver detalles»).
    pub detail: String,
    /// El último mensaje del usuario, para reenviarlo.
    pub retry: Option<String>,
}

impl ProviderFailureCard {
    pub fn new(agent: Option<&'static str>, raw: &str, retry: Option<String>) -> Self {
        Self { agent, failure: classify_provider_error(agent, raw), detail: raw.trim().to_string(), retry }
    }

    /// El nombre para mostrar: el del agente o Claude.
    pub fn agent_label(&self) -> &'static str {
        self.agent.and_then(super::acp::agent).map(|agent| agent.name).unwrap_or("Claude")
    }

    /// El título corto, en lenguaje simple.
    pub fn title(&self) -> String {
        let name = self.agent_label();
        match self.failure {
            ProviderFailure::NeedsLogin => tf("pill.code.providerError.titleLogin", &[("name", &name)]),
            ProviderFailure::NotInstalled => tf("pill.code.providerError.titleNotInstalled", &[("name", &name)]),
            ProviderFailure::NoQuota => tf("pill.code.providerError.titleNoQuota", &[("name", &name)]),
            ProviderFailure::Offline => t("pill.code.providerError.titleOffline").to_string(),
            ProviderFailure::CantStart => tf("pill.code.providerError.titleCantStart", &[("name", &name)]),
            ProviderFailure::Other => tf("pill.code.providerError.titleOther", &[("name", &name)]),
        }
    }

    /// Una frase de qué pasó y qué hacer.
    pub fn body(&self) -> String {
        match self.failure {
            ProviderFailure::NeedsLogin => t("pill.code.providerError.bodyLogin").to_string(),
            ProviderFailure::NotInstalled => t("pill.code.providerError.bodyNotInstalled").to_string(),
            ProviderFailure::NoQuota => t("pill.code.providerError.bodyNoQuota").to_string(),
            ProviderFailure::Offline => t("pill.code.providerError.bodyOffline").to_string(),
            ProviderFailure::CantStart => t("pill.code.providerError.bodyCantStart").to_string(),
            ProviderFailure::Other => t("pill.code.providerError.bodyOther").to_string(),
        }
    }

    /// La ayuda bajo el botón de entrar: dónde pasa el login.
    pub fn help(&self) -> Option<String> {
        (self.failure == ProviderFailure::NeedsLogin).then(|| t("pill.code.providerError.loginHelp").to_string())
    }

    /// El botón principal: el paso siguiente.
    pub fn primary(&self) -> FailureAction {
        match self.failure {
            ProviderFailure::NeedsLogin => FailureAction::Login,
            ProviderFailure::NotInstalled => FailureAction::Install,
            ProviderFailure::NoQuota => FailureAction::ChooseProvider,
            ProviderFailure::Offline | ProviderFailure::CantStart | ProviderFailure::Other => FailureAction::Retry,
        }
    }

    /// Los secundarios (como mucho uno).
    pub fn secondaries(&self) -> Vec<FailureAction> {
        match self.failure {
            ProviderFailure::NeedsLogin => vec![FailureAction::ChooseProvider],
            _ => Vec::new(),
        }
    }
}

/// La etiqueta de un botón de la tarjeta, en el idioma de la app.
pub fn action_label(action: FailureAction) -> &'static str {
    match action {
        FailureAction::Retry => t("pill.code.providerError.actionRetry"),
        FailureAction::Login => t("pill.code.providerError.actionLogin"),
        FailureAction::Install => t("pill.code.providerError.actionInstall"),
        FailureAction::ChooseProvider => t("pill.code.providerError.actionChoose"),
    }
}

/// El nombre del proveedor para el selector y el aviso («Claude», «Codex»…).
/// Es `&'static str` como `acp::agent().name`, para no allocar en el `render`.
pub fn provider_label(provider: Provider) -> &'static str {
    match provider.cli() {
        None => "Claude",
        Some(cli) => super::acp::agent(cli).map(|agent| agent.name).unwrap_or(cli),
    }
}

/// Los proveedores listos a los que puede pasar el mensaje que falló, sin el
/// que falló. El último usado con éxito va primero; el resto sigue
/// `Provider::ORDER`. Pura: la tarjeta la usa para su selector.
pub fn failover_options(states: &[ProviderState], failed: Provider, last_used: Option<Provider>) -> Vec<Provider> {
    let ready = |provider: Provider| states.iter().any(|state| state.provider == provider && state.ready());
    let mut out = Vec::new();
    if let Some(last) = last_used.filter(|last| *last != failed && ready(*last)) {
        out.push(last);
    }
    for provider in Provider::ORDER.into_iter().filter(|candidate| *candidate != failed && Some(*candidate) != last_used) {
        if ready(provider) {
            out.push(provider);
        }
    }
    out
}

/// El espacio de la conversación nueva tras un fallo: el mismo de la que
/// falló mientras siga existiendo; si no, los chats sueltos. Pura: la carpeta
/// la resuelve quien llama (la de origen, o `loose_dir` al caer a sueltos).
pub fn failover_workspace(origin: u64, workspace_exists: impl Fn(u64) -> bool) -> u64 {
    if origin == super::LOOSE || workspace_exists(origin) { origin } else { super::LOOSE }
}

/// El texto crudo del agente (o el nuestro que lo envuelve) → el tipo de fallo.
/// Pura: el orden importa, de lo más específico a lo más general (un texto de
/// login que además nombra un archivo sigue siendo login). Hoy los patrones son
/// los mismos para todos los agentes; `agent` queda para afinar por proveedor
/// sin cambiar a quien llama.
pub fn classify_provider_error(_agent: Option<&'static str>, raw: &str) -> ProviderFailure {
    let lower = raw.to_lowercase();
    let has = |hints: &[&str]| hints.iter().any(|hint| lower.contains(hint));
    // Sin sesión o con la clave vencida (en inglés o español, el original va en detalles).
    if has(&[
        "authentication required",
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "401",
        "login required",
        "please log in",
        "please login",
        "please run",
        "/login",
        "sign in",
        "sign-in",
        "signin",
        "inicia sesión",
        "iniciar sesión",
        "sesión ha expirado",
        "invalid api key",
        "invalid_api_key",
        "api key",
        "invalid token",
        "expired token",
        "token expired",
        "no auth",
        "missing auth",
        "auth failed",
        "authentication failed",
        "necesita autentic",
        "debes iniciar",
        "credenciales",
        "credentials",
        "no has iniciado",
    ]) {
        return ProviderFailure::NeedsLogin;
    }
    // Llegó a su límite: la suscripción vencida de OpenCode también avisa en español.
    if has(&[
        "rate limit",
        "ratelimit",
        "too many requests",
        "usage limit",
        "usage exceeded",
        "exceeded your",
        "quota",
        "cuota",
        "cupo",
        "429",
        "402",
        "payment required",
        "insufficient",
        "funds",
        "saldo",
        "sin saldo",
        "no tiene saldo",
        "se quedó sin",
        "subscription",
        "suscripción",
        "suscripcion",
        "límite",
        "limite de uso",
        "billing",
        "facturación",
        "upgrade",
        "exhausted",
    ]) {
        return ProviderFailure::NoQuota;
    }
    // Sin red, o el agente no contesta.
    if has(&[
        "network",
        " de red",
        "sin red",
        "internet",
        "offline",
        "dns",
        "enotfound",
        "eai_again",
        "getaddrinfo",
        "timeout",
        "timed out",
        "tiempo de espera",
        "no respondió",
        "no responde",
        "connection",
        "conexión",
        "econn",
        "socket",
        "fetch failed",
        "proxy",
        "tls",
        "ssl",
        "certific",
    ]) {
        return ProviderFailure::Offline;
    }
    // El programa no está (el `resolve` de Atic no lo encontró o el sistema no lo conoce).
    if has(&["no se encontró", "not found", "command not found", "no se reconoce", "is not recognized", "not installed", "no está instalado", "missing executable", "no such command", "no existe el programa"]) {
        return ProviderFailure::NotInstalled;
    }
    // Está pero no arrancó: al lanzar con una carpeta de trabajo ausente el
    // sistema dice ENOENT igual que si faltara el programa.
    if has(&[
        "enoent",
        "no such file",
        "os error 2",
        "permission denied",
        "permiso denegado",
        "acceso denegado",
        "eacces",
        "eperm",
        "not executable",
        "no se pudo iniciar",
        "could not start",
        "failed to start",
        "failed to spawn",
        "spawn",
        "no se pudo lanzar",
        "crashed",
        "se cerró",
        "exit code",
    ]) {
        return ProviderFailure::CantStart;
    }
    ProviderFailure::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn kind(raw: &str) -> ProviderFailure {
        classify_provider_error(Some("agy"), raw)
    }

    #[test]
    fn cada_agente_sin_sesion_pide_entrar() {
        // Claude y Codex hablan de `/login`; OpenCode y Antigravity de autenticación.
        assert_eq!(kind("Invalid API key · Please run /login"), ProviderFailure::NeedsLogin);
        assert_eq!(kind("Error: Not logged in. Run `codex login`"), ProviderFailure::NeedsLogin);
        assert_eq!(kind("Authentication required"), ProviderFailure::NeedsLogin);
        assert_eq!(kind("Error 401: Unauthorized"), ProviderFailure::NeedsLogin);
        assert_eq!(kind("Please sign in to continue"), ProviderFailure::NeedsLogin);
        assert_eq!(kind("Invalid API key (grok)"), ProviderFailure::NeedsLogin);
    }

    #[test]
    fn el_texto_mezclado_tambien_pide_entrar() {
        // Lo que vio el dueño: el aviso nuestro envuelve el inglés del agente.
        assert_eq!(kind("No se pudo abrir la sesión: Authentication required. Inicia sesión con `agy` en la terminal."), ProviderFailure::NeedsLogin);
        assert_eq!(kind("No se pudo iniciar Antigravity: not logged in, token=***"), ProviderFailure::NeedsLogin);
    }

    #[test]
    fn sin_programa_hay_que_instalar() {
        assert_eq!(kind("No se encontró Antigravity en este equipo."), ProviderFailure::NotInstalled);
        assert_eq!(kind("agy: command not found"), ProviderFailure::NotInstalled);
        assert_eq!(kind("'agy' is not recognized as an internal or external command"), ProviderFailure::NotInstalled);
    }

    #[test]
    fn el_enoent_del_lanzamiento_no_es_falta_de_programa() {
        // La carpeta de trabajo ausente falla igual que un programa ausente: es CantStart.
        assert_eq!(kind("No se pudo iniciar Antigravity: No such file or directory (os error 2) (cwd: /perfil/nuevo/code-chats)"), ProviderFailure::CantStart);
        assert_eq!(kind("spawn agy ENOENT"), ProviderFailure::CantStart);
    }

    #[test]
    fn sin_cuota_en_los_dos_idiomas() {
        assert_eq!(kind("Rate limit exceeded, retry in 30s"), ProviderFailure::NoQuota);
        assert_eq!(kind("Error 429: too many requests"), ProviderFailure::NoQuota);
        assert_eq!(kind("Tu suscripción de OpenCode Go no está activa, así que sus modelos no responden."), ProviderFailure::NoQuota);
        assert_eq!(kind("Tu cuenta de OpenCode Zen no tiene saldo, así que sus modelos de pago no responden."), ProviderFailure::NoQuota);
    }

    #[test]
    fn sin_red_o_sin_respuesta_se_reintenta() {
        assert_eq!(kind("fetch failed: getaddrinfo ENOTFOUND api.anthropic.com"), ProviderFailure::Offline);
        assert_eq!(kind("Antigravity no respondió a tiempo."), ProviderFailure::Offline);
        assert_eq!(kind("socket hang up"), ProviderFailure::Offline);
    }

    #[test]
    fn lo_que_no_se_reconoce_lleva_a_reintentar() {
        assert_eq!(kind("No se pudo abrir la sesión de Antigravity."), ProviderFailure::Other);
        assert_eq!(kind("La sesión no está abierta"), ProviderFailure::Other);
    }

    #[test]
    fn cada_tipo_lleva_su_boton_principal() {
        let card = |failure| ProviderFailureCard { agent: Some("agy"), failure, detail: "x".into(), retry: None };
        assert_eq!(card(ProviderFailure::NeedsLogin).primary(), FailureAction::Login);
        assert_eq!(card(ProviderFailure::NotInstalled).primary(), FailureAction::Install);
        assert_eq!(card(ProviderFailure::NoQuota).primary(), FailureAction::ChooseProvider);
        assert_eq!(card(ProviderFailure::Offline).primary(), FailureAction::Retry);
        assert_eq!(card(ProviderFailure::CantStart).primary(), FailureAction::Retry);
        assert_eq!(card(ProviderFailure::Other).primary(), FailureAction::Retry);
        // Solo entrar ofrece además cambiar de proveedor.
        assert_eq!(card(ProviderFailure::NeedsLogin).secondaries(), vec![FailureAction::ChooseProvider]);
        assert!(card(ProviderFailure::Offline).secondaries().is_empty());
    }

    #[test]
    fn el_titulo_nombra_al_proveedor_y_la_ayuda_solo_al_entrar() {
        let login = ProviderFailureCard::new(Some("agy"), "Authentication required", None);
        assert!(login.title().contains("Antigravity"), "{}", login.title());
        assert!(login.help().is_some_and(|help| help.contains("navegador")));
        let retry = ProviderFailureCard::new(Some("agy"), "socket hang up", Some("hola".into()));
        assert!(retry.help().is_none());
        assert_eq!(retry.retry.as_deref(), Some("hola"));
        // Sin agente, es Claude.
        let claude = ProviderFailureCard::new(None, "Invalid API key", None);
        assert!(claude.title().contains("Claude"), "{}", claude.title());
    }

    fn algunos_listos() -> Vec<ProviderState> {
        // Claude, Codex y OpenCode listos; Antigravity sin sesión; Cursor y Grok sin instalar.
        [
            (Provider::Claude, true, true, true),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, true, true, true),
            (Provider::Antigravity, true, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, false, false, true),
        ]
        .into_iter()
        .map(|(provider, installed, signed_in, quota_ok)| ProviderState { provider, installed, signed_in, quota_ok })
        .collect()
    }

    #[test]
    fn sin_otro_listo_no_hay_a_donde_pasar() {
        // El único listo es el que falló.
        let solo = vec![ProviderState { provider: Provider::Claude, installed: true, signed_in: true, quota_ok: true }];
        assert!(failover_options(&solo, Provider::Claude, None).is_empty());
        // Sin sesión en ninguno, tampoco aunque se pida el último usado.
        let all: Vec<ProviderState> = Provider::ORDER
            .into_iter()
            .map(|provider| ProviderState { provider, installed: true, signed_in: false, quota_ok: true })
            .collect();
        assert!(failover_options(&all, Provider::Claude, Some(Provider::Codex)).is_empty());
        assert!(failover_options(&[], Provider::Claude, None).is_empty());
    }

    #[test]
    fn el_que_fallo_se_excluye_y_solo_salen_listos() {
        assert_eq!(failover_options(&algunos_listos(), Provider::Claude, None), vec![Provider::Codex, Provider::OpenCode]);
        assert_eq!(failover_options(&algunos_listos(), Provider::Codex, None), vec![Provider::Claude, Provider::OpenCode]);
    }

    #[test]
    fn el_ultimo_usado_listo_va_primero() {
        assert_eq!(
            failover_options(&algunos_listos(), Provider::Claude, Some(Provider::OpenCode)),
            vec![Provider::OpenCode, Provider::Codex]
        );
        // El último usado sin sesión no vale: manda el orden.
        assert_eq!(failover_options(&algunos_listos(), Provider::Claude, Some(Provider::Cursor)), vec![Provider::Codex, Provider::OpenCode]);
        // Ni el que falló, aunque sea el último usado.
        assert_eq!(failover_options(&algunos_listos(), Provider::Claude, Some(Provider::Claude)), vec![Provider::Codex, Provider::OpenCode]);
    }

    #[test]
    fn la_conversacion_nueva_hereda_el_proyecto_y_si_no_va_a_sueltas() {
        assert_eq!(failover_workspace(7, |id| id == 7), 7);
        assert_eq!(failover_workspace(super::super::LOOSE, |_| false), super::super::LOOSE);
        assert_eq!(failover_workspace(7, |_| false), super::super::LOOSE);
    }

    #[test]
    fn lo_observado_manda_sobre_lo_detectado() {
        // El agente pidió entrar: sin sesión aunque el llavero diga que sí.
        let login = ProviderNote::new(ProviderFailure::NeedsLogin);
        assert!(!observed_signed_in(Some(&login), true));
        assert!(!observed_signed_in(Some(&login), false));
        // Sin nota, vale lo detectado.
        assert!(observed_signed_in(None, true));
        assert!(!observed_signed_in(None, false));
        // Otro fallo (no arrancó) no quita la sesión.
        let cant = ProviderNote::new(ProviderFailure::CantStart);
        assert!(observed_signed_in(Some(&cant), true));
        assert!(!observed_signed_in(Some(&cant), false));
    }

    #[test]
    fn la_nota_caduca_a_los_treinta_minutos() {
        let vieja = ProviderNote { failure: ProviderFailure::NeedsLogin, at: Instant::now() - Duration::from_secs(31 * 60) };
        assert!(!note_active(&vieja));
        // Caducada, vuelve a valer lo detectado.
        assert!(observed_signed_in(Some(&vieja), true));
        let fresca = ProviderNote { failure: ProviderFailure::NeedsLogin, at: Instant::now() - Duration::from_secs(29 * 60) };
        assert!(note_active(&fresca));
        assert!(!observed_signed_in(Some(&fresca), true));
    }

    #[test]
    fn solo_se_anota_lo_de_la_sesion_o_el_arranque() {
        assert!(should_record_note(ProviderFailure::NeedsLogin));
        assert!(should_record_note(ProviderFailure::CantStart));
        assert!(!should_record_note(ProviderFailure::NotInstalled));
        assert!(!should_record_note(ProviderFailure::NoQuota));
        assert!(!should_record_note(ProviderFailure::Offline));
        assert!(!should_record_note(ProviderFailure::Other));
    }

    #[test]
    fn el_registro_compartido_guarda_y_olvida() {
        // Clave que ningún otro test toca.
        note_store_record("grok", ProviderNote::new(ProviderFailure::NeedsLogin));
        assert!(stored_note("grok").is_some_and(|note| note.failure == ProviderFailure::NeedsLogin));
        assert!(!observed_signed_in(stored_note("grok").as_ref(), true));
        note_store_clear("grok");
        assert!(stored_note("grok").is_none());
        assert!(observed_signed_in(stored_note("grok").as_ref(), true));
    }
}
