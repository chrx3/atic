//! La configuración de Claude de cada espacio de trabajo: el modelo, cómo pide
//! permisos, el esfuerzo y si muestra el razonamiento. Vale para las
//! conversaciones nuevas y se aplica en vivo a las abiertas. Se guarda en
//! `code-claude.json`, aparte de los espacios.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Los modos de permisos de Claude Code, con su nombre en la interfaz.
pub const MODES: [(&str, &str); 4] = [
    ("default", "Preguntar"),
    ("acceptEdits", "Editar automáticamente"),
    ("plan", "Plan"),
    ("bypassPermissions", "Omitir permisos"),
];

/// Los modos de menos a más permisivo, con su riesgo (1–4): así se presentan
/// en los menús. `MODES` no se toca: sus ids son los que se guardan en disco.
pub const MODE_ORDER: [(&str, u8); 4] = [("plan", 1), ("default", 2), ("acceptEdits", 3), ("bypassPermissions", 4)];

/// Los umbrales de contexto (tokens) que ofrece «Autocompactar al llegar a»; 0 es no hacerlo.
pub const AUTO_COMPACT_CHOICES: [u64; 5] = [0, 150_000, 200_000, 300_000, 500_000];

/// Los esfuerzos, de menos a más (los de la referencia). Sin elegir, decide Claude Code.
pub const EFFORTS: [(&str, &str); 5] = [("low", "Bajo"), ("medium", "Medio"), ("high", "Alto"), ("xhigh", "Muy alto"), ("max", "Máximo")];

/// El nombre de un esfuerzo en el idioma de ahora (`EFFORTS` guarda el de fábrica, en español).
pub fn effort_name(id: &str) -> &'static str {
    match id {
        "low" => crate::i18n::t("pill.code.config.effortLow"),
        "medium" => crate::i18n::t("pill.code.config.effortMedium"),
        "high" => crate::i18n::t("pill.code.config.effortHigh"),
        "xhigh" => crate::i18n::t("pill.code.config.effortXhigh"),
        "max" => crate::i18n::t("pill.code.config.effortMax"),
        _ => crate::i18n::t("pill.code.config.default"),
    }
}

pub fn effort_label(id: &str) -> &'static str {
    effort_name(id)
}

/// El nombre de un modo de permisos en el idioma de ahora (`MODES` guarda el de fábrica).
pub fn mode_name(id: &str) -> &'static str {
    match id {
        "acceptEdits" => crate::i18n::t("pill.code.config.modeAcceptEdits"),
        "plan" => crate::i18n::t("pill.code.config.modePlan"),
        "bypassPermissions" => crate::i18n::t("pill.code.config.modeBypass"),
        _ => crate::i18n::t("pill.code.config.modeAsk"),
    }
}

/// Lo que explica cada modo en su menú.
pub fn mode_hint(id: &str) -> &'static str {
    match id {
        "acceptEdits" => crate::i18n::t("pill.code.config.hintAcceptEdits"),
        "plan" => crate::i18n::t("pill.code.config.hintPlan"),
        "bypassPermissions" => crate::i18n::t("pill.code.config.hintBypass"),
        _ => crate::i18n::t("pill.code.config.hintAsk"),
    }
}

/// El nivel de autonomía que resume el modo de permisos guardado, en tres niveles
/// comprensibles: Preguntar siempre / Aceptar ediciones / Autónomo, sin preguntar.
/// El modo `plan` y los que no se conocen preguntan (lo seguro). El predeterminado de
/// fábrica sigue siendo preguntar: nadie llega a Autónomo sin elegirlo a propósito.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutonomyLevel {
    Ask,
    AcceptEdits,
    Autonomous,
}

impl AutonomyLevel {
    pub const ALL: [AutonomyLevel; 3] = [AutonomyLevel::Ask, AutonomyLevel::AcceptEdits, AutonomyLevel::Autonomous];

    /// El nivel del modo guardado (`default`, `acceptEdits`, `bypassPermissions`…).
    pub fn of_mode(mode: &str) -> Self {
        match mode {
            "acceptEdits" => AutonomyLevel::AcceptEdits,
            "bypassPermissions" => AutonomyLevel::Autonomous,
            _ => AutonomyLevel::Ask,
        }
    }

    /// El modo guardado que corresponde al nivel.
    pub fn mode(self) -> &'static str {
        match self {
            AutonomyLevel::Ask => "default",
            AutonomyLevel::AcceptEdits => "acceptEdits",
            AutonomyLevel::Autonomous => "bypassPermissions",
        }
    }

    /// ¿No pregunta nada?
    pub fn is_autonomous(self) -> bool {
        matches!(self, AutonomyLevel::Autonomous)
    }
}

/// Los modelos mientras el sidecar no diga cuáles hay: los alias de Claude Code.
pub const MODELS: [(&str, &str); 4] = [("", "Predeterminado"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")];

/// Los modelos a la vista y los demás (índices en `list`): de cada familia
/// («Opus 4.1», «Opus 4.5»…) solo el más nuevo, más el elegido y los que no
/// tienen versión (el predeterminado). Como `splitModels` de la referencia.
pub fn split_models(list: &[(String, String)], current: &str) -> (Vec<usize>, Vec<usize>) {
    let parse = |name: &str| -> Option<(String, f64)> {
        let mut parts = name.split_whitespace();
        let family = parts.next()?;
        let version = parts.next()?.parse().ok()?;
        parts.next().is_none().then(|| (family.to_string(), version))
    };
    let mut newest: HashMap<String, f64> = HashMap::new();
    for (_, name) in list {
        if let Some((family, version)) = parse(name) {
            let best = newest.entry(family).or_insert(version);
            *best = best.max(version);
        }
    }
    let (mut main, mut more) = (Vec::new(), Vec::new());
    for (index, (id, name)) in list.iter().enumerate() {
        let shown = match parse(name) {
            None => true,
            Some((family, version)) => newest.get(&family) == Some(&version) || id == current,
        };
        if shown { main.push(index) } else { more.push(index) }
    }
    (main, more)
}

/// El nombre de un modelo: el de la lista de Claude Code (`list`, con
/// «Default (recommended)» como «Predeterminado») o el del id
/// («claude-haiku-4-5-2025…» → «Haiku 4.5»). Como `modelName` de la referencia.
pub fn model_name(list: &[(String, String)], id: &str) -> String {
    if let Some((_, name)) = list.iter().find(|(model, _)| model == id) {
        return if name.eq_ignore_ascii_case("Default (recommended)") || name == "Predeterminado" { crate::i18n::t("pill.code.config.default").into() } else { name.clone() };
    }
    if let Some(name) = short_model(id) {
        return name;
    }
    if id == "default" {
        return crate::i18n::t("pill.code.config.default").into();
    }
    let mut chars = id.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// `claude-<familia>-<mayor>[-<menor>][-<fecha>]`, como la expresión de la referencia.
fn short_model(id: &str) -> Option<String> {
    let rest = id.strip_prefix("claude-")?;
    let mut parts = rest.split('-');
    let family = parts.next().filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_lowercase()))?;
    let major = parts.next().filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit()))?;
    let digits = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    let mut minor = None;
    let mut date = None;
    for part in parts {
        if !digits(part) {
            return None;
        }
        match (minor, date) {
            (None, None) if part.len() <= 2 => minor = Some(part),
            (_, None) if part.len() == 8 => date = Some(part),
            _ => return None,
        }
    }
    let mut name = family.to_string();
    name[..1].make_ascii_uppercase();
    Some(match minor {
        Some(minor) => format!("{name} {major}.{minor}"),
        None => format!("{name} {major}"),
    })
}

/// El mismo modelo aunque uno venga como alias del selector («opus») y otro
/// como id («claude-opus-4-5»). Como `sameModel` de la referencia.
pub fn same_model(list: &[(String, String)], a: &str, b: &str) -> bool {
    a == b || model_name(list, a) == model_name(list, b)
}

/// El modelo de `list` que corresponde a `current`: el mismo valor o, si
/// `current` no está en la lista (el id de una sesión retomada), el del mismo
/// nombre. Como `isCurrent` del submenú de modelos de la referencia.
pub fn current_model<'a>(list: &'a [(String, String)], current: &str) -> Option<&'a str> {
    list.iter()
        .find(|(id, _)| id == current)
        .or_else(|| list.iter().find(|(id, _)| same_model(list, current, id)))
        .map(|(id, _)| id.as_str())
}

/// La versión de Claude Code más vieja con la que se comprobó el modo código: la 2.1.293
/// (la que trae el SDK) no lo tiene y la 2.1.346 sí.
pub const CODE_MODE_MIN_CLAUDE: &str = "2.1.346";

/// Si la versión instalada de Claude Code alcanza para el modo código. Sin versión conocida, no.
pub fn supports_code_mode(version: Option<&str>) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect() };
    version.is_some_and(|v| parts(v) >= parts(CODE_MODE_MIN_CLAUDE))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeConfig {
    /// Vacío: el de Claude Code.
    pub model: String,
    pub permission_mode: String,
    pub effort: String,
    pub thinking: bool,
    pub ultracode: bool,
    pub fast_mode: bool,
    /// Cambiar de modelo cuando Claude Code marca un mensaje.
    pub switch_model_on_flag: bool,
    /// «default» o el nombre de un estilo de salida.
    pub output_style: String,
    pub sandbox: bool,
    /// Claude in Chrome: se fija al abrir la sesión.
    pub chrome: bool,
    /// El modo código experimental de Claude Code (scripts en vez de una herramienta por paso).
    /// Se fija al abrir la sesión; pide Opus y un Claude Code reciente, si no, no hace nada.
    pub code_mode: bool,
    pub remote_control: bool,
    /// Compactar una conversación larga que quedó inactiva justo antes de que
    /// venza el caché de prompts (beta): retomarla sale más barato.
    pub compact_idle: bool,
    /// Compactar una conversación de Claude al pasar de esta cantidad de tokens de contexto,
    /// cuando no está en uso. 0: no hacerlo (Claude Code compacta solo cerca del tope).
    pub auto_compact_tokens: u64,
    /// Con un turno en curso, Enter manda el mensaje dentro de ese turno (dirigirlo) en
    /// vez de dejarlo en la cola. Alt+Enter hace lo contrario.
    pub follow_up_steer: bool,
    /// La cuenta de cada proveedor multicuenta en este proyecto
    /// (`"claude"` / `"codex"` / `"agy"` → id de cuenta). Sin entrada, la de siempre.
    pub accounts: HashMap<String, String>,
}

/// Las tres opciones de Ajustes → Conversaciones. Valen para todos los proyectos
/// (`Configs::conv_global`) salvo los que tengan las suyas (`Configs::conv_project`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConvPrefs {
    pub compact_idle: bool,
    pub auto_compact_tokens: u64,
    pub follow_up_steer: bool,
}

impl Default for ConvPrefs {
    fn default() -> Self {
        let base = ClaudeConfig::default();
        Self { compact_idle: base.compact_idle, auto_compact_tokens: base.auto_compact_tokens, follow_up_steer: base.follow_up_steer }
    }
}

impl ConvPrefs {
    fn of(config: &ClaudeConfig) -> Self {
        Self { compact_idle: config.compact_idle, auto_compact_tokens: config.auto_compact_tokens, follow_up_steer: config.follow_up_steer }
    }

    fn put(&self, config: &mut ClaudeConfig) {
        config.compact_idle = self.compact_idle;
        config.auto_compact_tokens = self.auto_compact_tokens;
        config.follow_up_steer = self.follow_up_steer;
    }
}

impl Default for ClaudeConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            permission_mode: "default".into(),
            effort: String::new(),
            thinking: false,
            ultracode: false,
            fast_mode: false,
            switch_model_on_flag: true,
            output_style: "default".into(),
            sandbox: false,
            chrome: false,
            code_mode: false,
            remote_control: false,
            compact_idle: false,
            auto_compact_tokens: 0,
            follow_up_steer: true,
            accounts: HashMap::new(),
        }
    }
}

impl ClaudeConfig {
    pub fn mode_label(&self) -> &'static str {
        mode_name(&self.permission_mode)
    }

    /// Lo que se suma a `start` para abrir una sesión con esta configuración.
    pub fn start_params(&self, params: &mut Value) {
        if !self.model.is_empty() {
            params["model"] = json!(self.model);
        }
        if !self.effort.is_empty() {
            params["effort"] = json!(self.effort);
        }
        params["permissionMode"] = json!(self.permission_mode);
        params["thinking"] = json!(self.thinking);
        params["chrome"] = json!(self.chrome);
        // Apagado no se manda: así vale el ATIC_CODE_MODE del sidecar (el respaldo `repl`).
        if self.code_mode {
            params["codeMode"] = json!("original");
        }
        params["remoteControl"] = json!(self.remote_control);
        params["flags"] = self.flags(None);
    }

    /// Los ajustes de Claude Code que van por `applyFlags`, como en la referencia: todos
    /// (al abrir una sesión) o solo los que cambiaron respecto de `before`. El
    /// esfuerzo no: es de cada conversación (`sync_chat_settings`).
    pub fn flags(&self, before: Option<&ClaudeConfig>) -> Value {
        let mut flags = serde_json::Map::new();
        let changed = |pick: fn(&ClaudeConfig) -> Value| before.is_none_or(|b| pick(b) != pick(self));
        if changed(|c| json!(c.thinking)) {
            flags.insert("alwaysThinkingEnabled".into(), json!(self.thinking));
        }
        if changed(|c| json!(c.ultracode)) {
            flags.insert("ultracode".into(), json!(self.ultracode));
        }
        if changed(|c| json!(c.fast_mode)) {
            flags.insert("fastMode".into(), json!(self.fast_mode));
        }
        if changed(|c| json!(c.switch_model_on_flag)) {
            flags.insert("switchModelsOnFlag".into(), json!(self.switch_model_on_flag));
        }
        if changed(|c| json!(c.output_style)) {
            flags.insert("outputStyle".into(), json!(self.output_style));
        }
        if changed(|c| json!(c.sandbox)) && (before.is_some() || self.sandbox) {
            flags.insert("sandbox".into(), json!({ "enabled": self.sandbox }));
        }
        Value::Object(flags)
    }
}

/// El ancho de lectura por defecto de Atic Code (el del composer de siempre).
fn default_chat_width() -> f32 {
    super::view::THREAD_W
}

/// Los anchos que ofrece Apariencia (0 = todo el ancho, para el ajuste «Ancho del chat»).
pub const CHAT_WIDTHS: [f32; 5] = [0., 680., 860., 1040., 1220.];

/// El ancho de la lista que corresponde al guardado: el igual o, si no, el más cercano.
pub fn chat_width_index(current: f32) -> usize {
    if current <= 0. {
        return 0;
    }
    CHAT_WIDTHS
        .iter()
        .enumerate()
        .skip(1)
        .min_by(|(_, a), (_, b)| (current - **a).abs().partial_cmp(&(current - **b).abs()).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// La letra de Atic Code (Apariencia): Inter por defecto, como t3code; Roboto, la de
/// Material 3; o la del sistema (Segoe UI en Windows, San Francisco en macOS).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeFont {
    #[default]
    Inter,
    Roboto,
    System,
}

impl CodeFont {
    pub const ALL: [CodeFont; 3] = [CodeFont::Inter, CodeFont::Roboto, CodeFont::System];

    pub fn family(self) -> &'static str {
        match self {
            CodeFont::Inter => gpui_m3::theme::FONT_FAMILY,
            CodeFont::Roboto => gpui_m3::theme::ROBOTO_FONT_FAMILY,
            CodeFont::System => crate::fonts::UI_TEXT,
        }
    }

    /// Su nombre en la Apariencia (Inter y Roboto se escriben igual en todo idioma).
    pub fn label(self) -> String {
        match self {
            CodeFont::Inter => "Inter".into(),
            CodeFont::Roboto => "Roboto".into(),
            CodeFont::System => crate::i18n::t("pill.code.config.fontSystem").into(),
        }
    }
}

/// Cómo se elige el modelo de un subagente al delegar (Atic Code → Opciones).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelMode {
    /// Decide el orquestador (lo que trae el pedido; vacío = heredar del padre).
    #[default]
    Orchestrator,
    /// Valen `by_role` y el refinamiento por `by_kind`.
    Configured,
    /// Todo lo vacío se rellena con `single`.
    Single,
}

/// Un modelo con su backend y esfuerzo: vacío = no fijado; `backend` vacío = auto.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelRef {
    pub backend: String,
    pub model: String,
    pub effort: String,
}

/// Los modelos predeterminados por rol para delegar. Todo opcional: sin
/// entradas equivale a `Orchestrator` y nunca falla por config incompleta.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelPrefs {
    pub mode: ModelMode,
    pub single: ModelRef,
    /// Clave = rol (`implementation`, `research`, `review`, `design`, `test`, `general`).
    pub by_role: HashMap<String, ModelRef>,
    /// Clave = `kind` (`plan`, `patch`, `review`, `apply`); solo refina cuando el
    /// backend resultante es vacío o `auto`.
    pub by_kind: HashMap<String, ModelRef>,
}

impl ModelPrefs {
    /// ¿Es uno de los modelos que el usuario dejó como predeterminado en el modo vigente?
    pub fn chosen_by_user(&self, backend: &str, model: &str) -> bool {
        let same = |pref: &ModelRef| !pref.model.trim().is_empty() && pref.model.trim() == model && (pref.backend.trim().is_empty() || pref.backend.trim() == backend);
        match self.mode {
            ModelMode::Orchestrator => false,
            ModelMode::Single => same(&self.single),
            ModelMode::Configured => self.by_role.values().chain(self.by_kind.values()).any(same),
        }
    }

    /// Resuelve qué modelo usar al delegar, campo por campo (`backend`/`model`/`effort`
    /// se rellenan independientemente). Pura, sin I/O: lo que el pedido ya trae (no
    /// vacío, como una mención `@modelo`) siempre gana; un `backend` desconocido no se
    /// valida acá (lo hace el hub).
    pub fn resolve(&self, role: Option<&str>, kind: Option<&str>, request: &ModelRef) -> ModelRef {
        fn trimmed(value: &str) -> String {
            value.trim().to_string()
        }
        // «claude» y «claude-code» son el mismo agente.
        fn same_backend(a: &str, b: &str) -> bool {
            let norm = |s: &str| {
                let s = s.trim().to_ascii_lowercase();
                if s == "claude-code" { "claude".to_string() } else { s }
            };
            norm(a) == norm(b)
        }
        fn fill(out: &mut ModelRef, from: &ModelRef) {
            if out.backend.trim().is_empty() {
                out.backend = trimmed(&from.backend);
            }
            // El modelo y el esfuerzo de un predeterminado son de SU agente: si el pedido
            // eligió otro agente, no se le pasan (un modelo de OpenCode a Claude lo rompe).
            let backend = out.backend.trim();
            let of_other_agent = !backend.is_empty()
                && !backend.eq_ignore_ascii_case("auto")
                && !from.backend.trim().is_empty()
                && !same_backend(backend, &from.backend);
            if of_other_agent {
                return;
            }
            if out.model.trim().is_empty() {
                out.model = trimmed(&from.model);
            }
            if out.effort.trim().is_empty() {
                out.effort = trimmed(&from.effort);
            }
        }
        let mut out = ModelRef { backend: trimmed(&request.backend), model: trimmed(&request.model), effort: trimmed(&request.effort) };
        match self.mode {
            ModelMode::Orchestrator => out,
            ModelMode::Single => {
                fill(&mut out, &self.single);
                out
            }
            ModelMode::Configured => {
                let role_key = role.map(str::trim).filter(|r| !r.is_empty()).unwrap_or("general");
                if let Some(pref) = self.by_role.get(role_key) {
                    fill(&mut out, pref);
                }
                let backend_auto = out.backend.trim().is_empty() || out.backend.eq_ignore_ascii_case("auto");
                if backend_auto {
                    if let Some(kind_key) = kind.map(str::trim).filter(|k| !k.is_empty()) {
                        if let Some(pref) = self.by_kind.get(kind_key) {
                            fill(&mut out, pref);
                        }
                    }
                }
                out
            }
        }
    }
}

/// Un proveedor de Atic Code, en el orden de desempate del predeterminado:
/// Claude, Codex, OpenCode, Antigravity, Cursor y Grok.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    Cursor,
    Grok,
}

impl Provider {
    /// El orden de desempate cuando varios están listos (tras el último usado).
    pub const ORDER: [Provider; 6] =
        [Provider::Claude, Provider::Codex, Provider::OpenCode, Provider::Antigravity, Provider::Cursor, Provider::Grok];

    /// El CLI del agente (`None` es Claude, que no va por ACP).
    pub fn cli(self) -> Option<&'static str> {
        match self {
            Provider::Claude => None,
            Provider::Codex => Some("codex"),
            Provider::OpenCode => Some("opencode"),
            Provider::Antigravity => Some("agy"),
            Provider::Cursor => Some("cursor-agent"),
            Provider::Grok => Some("grok"),
        }
    }

    /// El id para cuotas e informes (`"claude"` o el CLI).
    pub fn agent_id(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            _ => self.cli().unwrap_or("claude"),
        }
    }

    /// El proveedor de un CLI (`None` es Claude). Uno desconocido cuenta como
    /// Claude, como en `delegate::backend_of`.
    pub fn from_cli(cli: Option<&str>) -> Self {
        match cli.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "codex" => Provider::Codex,
            "opencode" => Provider::OpenCode,
            "agy" | "antigravity" => Provider::Antigravity,
            "cursor" | "cursor-agent" => Provider::Cursor,
            "grok" => Provider::Grok,
            _ => Provider::Claude,
        }
    }

    /// El proveedor de un texto guardado (`last_agent`): `None` si no se conoce.
    pub fn parse(text: &str) -> Option<Provider> {
        match text.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Provider::Claude),
            "codex" => Some(Provider::Codex),
            "opencode" => Some(Provider::OpenCode),
            "agy" | "antigravity" => Some(Provider::Antigravity),
            "cursor" | "cursor-agent" => Some(Provider::Cursor),
            "grok" => Some(Provider::Grok),
            _ => None,
        }
    }
}

/// Lo que el predeterminado mira de un proveedor: instalado, con sesión y con
/// cuota. Pura: la vista lo arma con lo que exponen `agent_setup`, `setup` y
/// la cuota de la terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderState {
    pub provider: Provider,
    pub installed: bool,
    pub signed_in: bool,
    pub quota_ok: bool,
}

impl ProviderState {
    /// Listo para empezar: instalado, con sesión y con cuota.
    pub fn ready(self) -> bool {
        self.installed && self.signed_in && self.quota_ok
    }
}

/// Por qué un proveedor no está listo, en el orden en que se revisa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderIssue {
    NotInstalled,
    NoSession,
    NoQuota,
}

impl ProviderIssue {
    /// Lo primero que le falta al estado (`None`: listo).
    pub fn of(state: ProviderState) -> Option<Self> {
        if !state.installed {
            Some(ProviderIssue::NotInstalled)
        } else if !state.signed_in {
            Some(ProviderIssue::NoSession)
        } else if !state.quota_ok {
            Some(ProviderIssue::NoQuota)
        } else {
            None
        }
    }

    /// La razón corta que se muestra junto al proveedor («sin sesión», «sin cuota»).
    pub fn label(self) -> &'static str {
        match self {
            ProviderIssue::NotInstalled => crate::i18n::t("pill.code.agentMenu.notInstalled"),
            ProviderIssue::NoSession => crate::i18n::t("pill.code.agentMenu.noSession"),
            ProviderIssue::NoQuota => crate::i18n::t("pill.code.agentMenu.noQuota"),
        }
    }
}

/// El proveedor con que parte un chat nuevo: el primero que cumple (a)
/// instalado, (b) con sesión y (c) con cuota, respetando antes la preferencia
/// explícita si sirve. Desempata el último usado con éxito y luego
/// `Provider::ORDER`: con Claude sin sesión o sin cuota, otro lo reemplaza.
/// Pura, sin I/O: una preferencia que no sirve se ignora (la vista muestra el
/// motivo) en vez de dejar el chat sin agente.
pub fn default_provider(states: &[ProviderState], last_used: Option<Provider>, prefer: Option<Provider>) -> Option<Provider> {
    let ready = |provider: Provider| states.iter().any(|state| state.provider == provider && state.ready());
    if prefer.is_some_and(ready) {
        return prefer;
    }
    if last_used.is_some_and(ready) {
        return last_used;
    }
    Provider::ORDER.into_iter().find(|provider| ready(*provider))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Configs {
    /// Lo que el archivo trae y esta versión no conoce (una versión más nueva de Atic, p. ej.):
    /// se guarda de vuelta tal cual, para que la pill de dev y la instalada, que comparten el
    /// archivo, no se borren los campos entre sí.
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
    by_workspace: HashMap<u64, ClaudeConfig>,
    /// El último modo de permisos elegido: sigue al usuario entre proyectos, así una
    /// conversación nueva en otro proyecto no vuelve a «Plan» si venía en «Omitir permisos».
    #[serde(default)]
    permission_mode: Option<String>,
    /// Las opciones de Conversaciones para todos los proyectos…
    #[serde(default)]
    conv_global: ConvPrefs,
    /// …y las de los proyectos que las sobrescriben (sin entrada, rige la global).
    #[serde(default)]
    conv_project: HashMap<u64, ConvPrefs>,
    /// Los valores que cada proyecto tenía antes de existir la global ya se pasaron a `conv_project`.
    #[serde(default)]
    conv_migrated: bool,
    /// La letra de toda la ventana (`CodeFont`).
    #[serde(default)]
    pub font: CodeFont,
    /// El estilo y el modo de la ventana: de la app, no de cada proyecto.
    #[serde(default)]
    pub style: super::style::Style,
    #[serde(default)]
    pub mode: super::style::Mode,
    /// La opacidad de los fondos en Liquid Glass (0–100); sin valor, la de fábrica.
    #[serde(default)]
    pub glass_opacity: Option<u8>,
    /// No comprobar el trabajo de los subagentes al terminar (`gate.rs`). Aunque esté
    /// encendida, no corre nada que la persona no haya aprobado por proyecto.
    #[serde(default)]
    pub checks_gate_off: bool,
    /// La línea de estado bajo la caja de texto (modelo y último turno).
    #[serde(default)]
    pub status_line: bool,
    /// Los chips de la fila bajo la caja que el usuario escondió (`STATUS_CHIPS`); sin
    /// entrada, se ven todos.
    #[serde(default)]
    pub status_hidden: Vec<String>,
    /// Los espacios favoritos: van primero en la barra.
    #[serde(default)]
    pub favorites: Vec<u64>,
    /// El orden que dejó el usuario al arrastrar los espacios en la barra. Va
    /// aquí y no en `space-workspaces.json` (la lista de proyectos, con sus carpetas).
    #[serde(default)]
    pub order: Vec<u64>,
    /// Las carpetas de la barra, en el orden en que se ven (p. ej. Trabajo y Personal).
    /// Solo agrupan espacios en la barra: no tocan los proyectos ni el disco.
    #[serde(default)]
    pub groups: Vec<SpaceGroup>,
    /// En qué carpeta de la barra está cada espacio; el que no aparece (o cuya carpeta
    /// ya no existe) queda suelto.
    #[serde(default)]
    pub space_group: HashMap<u64, u64>,
    /// En qué carpeta de la barra está cada chat suelto (por id de sesión); los que no
    /// aparecen siguen en «Chats».
    #[serde(default)]
    pub session_group: HashMap<String, u64>,
    /// Los espacios que ya se abrieron alguna vez: al abrir uno por primera
    /// vez se despliega en la barra (`expandOnOpen` de la referencia).
    #[serde(default)]
    pub opened: Vec<u64>,
    /// El color de acento de cada espacio, por estilo (`#rrggbb`), como los
    /// acentos de proyecto de la referencia. Sin entrada, el del estilo.
    #[serde(default)]
    pub accents: HashMap<u64, HashMap<String, String>>,
    /// El alto de la terminal integrada, como lo dejó el usuario al arrastrar.
    #[serde(default)]
    pub terminal_height: Option<f32>,
    /// Su ancho cuando iba a la derecha en una columna propia. Ya no se usa: a la derecha
    /// va en el panel derecho (`panel_width`); se conserva en el archivo.
    #[serde(default)]
    pub terminal_width: Option<f32>,
    /// El ancho del panel derecho (todas sus pestañas), como lo dejó el usuario al
    /// arrastrar su borde.
    #[serde(default)]
    pub panel_width: Option<f32>,
    /// El del visor de un archivo cuando tenía uno propio. Ya no se usa (ver `panel_width`).
    #[serde(default)]
    pub doc_width: Option<f32>,
    /// El ancho de la barra lateral, igual en los tres estilos.
    #[serde(default)]
    pub sidebar_width: Option<f32>,
    /// La barra como una sola lista de conversaciones (cada una con su proyecto arriba) en
    /// vez de carpetas por proyecto.
    #[serde(default)]
    pub sidebar_list: bool,
    /// Los agentes que el usuario ocultó (por su CLI): no se ofrecen en el chat ni en la
    /// terminal.
    #[serde(default)]
    pub hidden_agents: Vec<String>,
    /// Si va bajo el chat o a su derecha.
    #[serde(default)]
    pub terminal_dock: super::terminal::Dock,
    /// El tamaño de su letra (el zoom); sin valor, el de fábrica.
    #[serde(default)]
    pub terminal_font: Option<f32>,
    /// El ancho máximo del hilo y la caja de texto (0 = todo el ancho). Sin valor
    /// guardado, el de siempre (`view::THREAD_W`).
    #[serde(default = "default_chat_width")]
    pub chat_width: f32,
    /// Los atajos que el usuario cambió (id → tecla); sin entrada, el de fábrica
    /// (`shortcuts::TABLE`).
    #[serde(default)]
    pub shortcuts: HashMap<String, String>,
    /// Cómo avisa una conversación que terminó, falló o pide algo mientras no se mira.
    #[serde(default)]
    pub notify: NotifyMode,
    /// Esconde del chat las herramientas que terminaron bien (quedan los errores, los
    /// subagentes y lo que pide algo).
    #[serde(default)]
    pub hide_ok_tools: bool,
    /// Quien delega decide por sus subagentes: se abren en un modo que no pregunta y lo que
    /// igual pregunten lo contesta él y no el usuario. Para dejar a los agentes trabajando
    /// solos; apagado, los permisos de un subagente son del usuario.
    #[serde(default)]
    pub orchestrator_decides: bool,
    /// Las conversaciones nuevas, de cualquier proveedor, parten sin pedir permisos. Opt-in:
    /// apagado, cada una parte con el modo que el usuario dejó elegido.
    #[serde(default)]
    pub bypass_by_default: bool,
    /// El agente de la última conversación que se empezó (`claude` o el CLI de uno ACP): una
    /// nueva parte con él, y no siempre con Claude.
    #[serde(default)]
    pub last_agent: Option<String>,
    /// Lo último elegido en cada agente ACP (`AcpConfig::wanted`: modelo, esfuerzo, modo),
    /// para que una conversación nueva con él lo herede como hereda lo suyo Claude.
    #[serde(default)]
    pub acp_choices: HashMap<String, Value>,
    /// Qué pasa al elegir otra conversación con la vista dividida (`split.rs`). Una
    /// configuración de antes, sin el campo, queda con lo de fábrica: abrirla sola.
    #[serde(default)]
    pub split_pick: SplitPick,
    /// Cuántos subagentes puede tener trabajando a la vez cada conversación. 0 es lo de
    /// fábrica (`DEFAULT_SUBAGENT_LIMIT`): una configuración de antes no trae el campo.
    #[serde(default)]
    pub subagent_limit: usize,
    /// Cuántos subagentes lanza una conversación desde un mensaje de la persona antes de
    /// preguntarle (`quota_gate.rs`). 0 es sin tope, lo de fábrica.
    #[serde(default)]
    pub batch_limit: usize,
    /// Los modelos predeterminados por rol al delegar (`ModelPrefs`): una
    /// configuración de antes no trae el campo y queda en `Orchestrator`.
    #[serde(default)]
    pub model_prefs: ModelPrefs,
    /// Qué hacer cuando un subagente pide trabajar en una carpeta fuera del proyecto
    /// (`OutsideFolders`): una configuración de antes no trae el campo y pregunta, como siempre.
    #[serde(default)]
    pub outside_folders: OutsideFolders,
    /// Qué hacer cuando un subagente pide un modelo que gasta cuota o saldo y el usuario no lo
    /// eligió (`ModelSpend`). Vale para todos los proyectos y agentes.
    #[serde(default)]
    pub model_spend: ModelSpend,
    /// Cuándo se pide sola una revisión independiente al terminar un subagente
    /// (`review::AutoReview`): una configuración de antes no trae el campo y es nunca.
    #[serde(default)]
    pub auto_review: super::review::AutoReview,
    /// Los modelos que gastan y el usuario permitió siempre (`model_spend::spend_key`).
    #[serde(default)]
    pub model_spend_allowed: Vec<String>,
    /// Las cuentas extra por proveedor (`AgentAccount`). La de siempre es
    /// implícita y no sale en la lista.
    #[serde(default)]
    pub accounts: Vec<super::accounts::AgentAccount>,
    /// La cuenta con que se abrió cada sesión (id de sesión → id de cuenta),
    /// para retomarla con la misma. Con tope (`SESSION_ACCOUNTS_CAP`).
    #[serde(default)]
    pub session_accounts: HashMap<String, String>,
}

/// El modo de un agente ACP que no pregunta nada, si Atic lo conoce y el agente lo ofrece:
/// el acceso total de Codex y el `auto` de Antigravity. OpenCode, Cursor y Grok no tienen un
/// modo así: para ellos Atic contesta «sí» a cada permiso (`permissions::allow_all`).
pub fn acp_bypass_mode(cli: &str, offered: &[&str]) -> Option<&'static str> {
    let mode = match cli {
        "codex" => "full-access",
        "agy" => "auto",
        _ => return None,
    };
    offered.contains(&mode).then_some(mode)
}

/// Subagentes trabajando a la vez por conversación, mientras el usuario no elija otro tope.
pub const DEFAULT_SUBAGENT_LIMIT: usize = 6;
/// El tope más alto que se puede elegir.
pub const MAX_SUBAGENT_LIMIT: usize = 20;
/// Lo que sube el tope cada vez que se pide desde la tarjeta del error.
pub const SUBAGENT_LIMIT_STEP: usize = 2;

/// Al elegir una conversación con la vista dividida (Configuración → General).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitPick {
    /// Se abre sola y los paneles quedan guardados como un grupo en la barra.
    #[default]
    Alone,
    /// Va al panel enfocado (como antes); al arrastrar vuelve la zona de reemplazo.
    Replace,
}

impl SplitPick {
    pub const ALL: [SplitPick; 2] = [SplitPick::Alone, SplitPick::Replace];
}

/// Los chips de la fila bajo la caja que se pueden esconder (Apariencia), con su nombre.
pub const STATUS_CHIPS: [(&str, &str); 5] = [
    ("agents", "pill.code.settingsM3.chipAgents"),
    ("remote", "pill.code.settingsM3.chipRemote"),
    ("usage", "pill.code.settingsM3.chipUsage"),
    ("branch", "pill.code.settingsM3.chipBranch"),
    ("duration", "pill.code.settingsM3.chipDuration"),
];

/// Qué hacer cuando un subagente delega con `cwd` fuera del proyecto (Ajustes y
/// el panel «Subagentes»). `Ask` es lo de siempre: la tarjeta de aprobación.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutsideFolders {
    /// Preguntarle al usuario, con la tarjeta de permiso.
    #[default]
    Ask,
    /// Permitirlo en esta conversación sin preguntar (como decir «Permitir» en la tarjeta).
    Allow,
    /// Rechazarlo con un error claro para el agente.
    Deny,
}

impl OutsideFolders {
    pub const ALL: [OutsideFolders; 3] = [OutsideFolders::Ask, OutsideFolders::Allow, OutsideFolders::Deny];
}

/// Qué hacer cuando un subagente pide un modelo que gasta y el usuario no eligió. Lo de
/// fábrica es permitirlo, como siempre.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelSpend {
    /// Usar el modelo que pida.
    #[default]
    Allow,
    /// Preguntarle al usuario, con la tarjeta de permiso.
    Ask,
    /// Rechazarlo con un error claro para el agente.
    Deny,
}

impl ModelSpend {
    pub const ALL: [ModelSpend; 3] = [ModelSpend::Ask, ModelSpend::Allow, ModelSpend::Deny];

    /// Como lo lee un agente en `selection.spend`.
    pub fn wire(self) -> &'static str {
        match self {
            ModelSpend::Allow => "allow",
            ModelSpend::Ask => "ask",
            ModelSpend::Deny => "deny",
        }
    }
}

/// Lo que se hace con una carpeta fuera del proyecto, ya decidido.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideAction {
    /// La tarjeta de aprobación de siempre.
    Ask,
    /// Dejarla a esta conversación sin preguntar.
    Allow,
    /// Rechazarla: el ajuste es `Deny`.
    Deny,
    /// Rechazarla siempre: es una carpeta sensible, haya el ajuste que haya.
    Sensitive,
}

impl OutsideFolders {
    /// Decide sobre una carpeta fuera del proyecto: lo sensible se rechaza
    /// siempre; el resto sigue este ajuste. Pura, para probarla sin disco ni UI.
    pub fn action(self, sensitive: bool) -> OutsideAction {
        if sensitive {
            return OutsideAction::Sensitive;
        }
        match self {
            OutsideFolders::Ask => OutsideAction::Ask,
            OutsideFolders::Allow => OutsideAction::Allow,
            OutsideFolders::Deny => OutsideAction::Deny,
        }
    }
}

/// Cómo avisa Atic Code (`notify.rs`) cuando no se está mirando la conversación.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    /// El aviso del sistema, como siempre.
    #[default]
    System,
    /// Solo un sonido.
    Sound,
    /// El aviso y el sonido.
    Both,
    /// Nada.
    Off,
}

impl NotifyMode {
    pub const ALL: [NotifyMode; 4] = [NotifyMode::System, NotifyMode::Sound, NotifyMode::Both, NotifyMode::Off];
}

/// Los espacios en el orden de la barra: los favoritos primero y, dentro de
/// cada grupo, el que dejó el usuario al arrastrar (`order`); los que no
/// están en `order` (nuevos) van al final del grupo, en el orden de la lista
/// (como `sidebarProjects` de la referencia).
pub fn sidebar_order(ids: &[u64], favorites: &[u64], order: &[u64]) -> Vec<u64> {
    let mut sorted = ids.to_vec();
    // El sort es estable: los que no tienen lugar guardado conservan el orden de la lista.
    sorted.sort_by_key(|id| order.iter().position(|o| o == id).unwrap_or(usize::MAX));
    let (mut first, rest): (Vec<u64>, Vec<u64>) = sorted.into_iter().partition(|id| favorites.contains(id));
    first.extend(rest);
    first
}

/// Una carpeta de la barra: reúne espacios por tema (trabajo, personal…).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceGroup {
    pub id: u64,
    pub name: String,
    /// Plegada: solo se ve su encabezado.
    #[serde(default)]
    pub collapsed: bool,
}

/// La barra ya repartida: los espacios de cada carpeta (en el orden de las carpetas) y los
/// que quedaron sueltos. Dentro de cada grupo, favoritos primero y luego el orden del usuario.
#[derive(Debug, PartialEq, Eq)]
pub struct SidebarLayout {
    pub groups: Vec<(u64, Vec<u64>)>,
    pub loose: Vec<u64>,
}

pub fn sidebar_layout(ids: &[u64], favorites: &[u64], order: &[u64], groups: &[SpaceGroup], space_group: &HashMap<u64, u64>) -> SidebarLayout {
    let sorted = sidebar_order(ids, favorites, order);
    let in_group = |id: &u64, group: u64| space_group.get(id) == Some(&group);
    let listed: Vec<(u64, Vec<u64>)> = groups.iter().map(|g| (g.id, sorted.iter().copied().filter(|id| in_group(id, g.id)).collect())).collect();
    let loose = sorted.iter().copied().filter(|id| !listed.iter().any(|(_, members)| members.contains(id))).collect();
    SidebarLayout { groups: listed, loose }
}

/// Pone `new` en los mismos lugares de `all` que ocupaba `old` (los demás no se mueven):
/// así reordenar dentro de una carpeta no cambia dónde quedan los de las otras.
pub fn replace_in_slots(all: &[u64], old: &[u64], new: Vec<u64>) -> Vec<u64> {
    let mut next = new.into_iter();
    all.iter().map(|id| if old.contains(id) { next.next().unwrap_or(*id) } else { *id }).collect()
}

impl Configs {
    /// El tope de subagentes trabajando a la vez por conversación.
    pub fn subagent_limit(&self) -> usize {
        match self.subagent_limit {
            0 => DEFAULT_SUBAGENT_LIMIT,
            n => n.min(MAX_SUBAGENT_LIMIT),
        }
    }

    /// Las cuentas extra de un proveedor (fase B les pone UI).
    pub fn accounts_for(&self, provider: super::accounts::AccountProvider) -> Vec<super::accounts::AgentAccount> {
        let mut out: Vec<super::accounts::AgentAccount> = self.accounts.iter().filter(|a| a.provider == provider).cloned().collect();
        // Las que están en disco aunque falten en la lista (la fase B las adopta).
        for (id, dir) in super::accounts::installed_account_dirs(provider) {
            if !out.iter().any(|a| a.id == id) {
                out.push(super::accounts::AgentAccount { provider, id: id.clone(), name: id, dir: Some(dir), default: false, share: Vec::new() });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// La cuenta predeterminada de un proveedor, si se marcó una.
    pub fn default_account(&self, provider: super::accounts::AccountProvider) -> Option<String> {
        self.accounts.iter().filter(|a| a.provider == provider && a.default).map(|a| a.id.clone()).find(|id| !id.is_empty())
    }

    /// Guarda una cuenta extra (la crea o la reemplaza por proveedor e id). Si
    /// viene marcada como predeterminada, las demás del proveedor dejan de
    /// serlo. La UI de Ajustes → Agentes la usa al agregar una cuenta.
    pub fn add_account(&mut self, account: super::accounts::AgentAccount) {
        if account.id.trim().is_empty() || account.id == "default" {
            return;
        }
        if account.default {
            for other in self.accounts.iter_mut().filter(|a| a.provider == account.provider) {
                other.default = false;
            }
        }
        match self.accounts.iter_mut().find(|a| a.provider == account.provider && a.id == account.id) {
            Some(slot) => *slot = account,
            None => self.accounts.push(account),
        }
        self.save();
    }

    /// Quita una cuenta extra por proveedor e id. La de siempre (`"default"`)
    /// es implícita y no se puede quitar. Devuelve si había algo que quitar.
    pub fn remove_account(&mut self, provider: super::accounts::AccountProvider, id: &str) -> bool {
        if id.trim().is_empty() || id == "default" {
            return false;
        }
        let before = self.accounts.len();
        self.accounts.retain(|a| !(a.provider == provider && a.id == id));
        // Las sesiones que la usaban vuelven a la de siempre.
        self.session_accounts.retain(|_, account| account != id);
        let removed = self.accounts.len() != before;
        if removed {
            self.save();
        }
        removed
    }

    /// Marca la cuenta predeterminada de un proveedor. Con `"default"`, ninguna
    /// extra queda marcada y rige la de siempre.
    pub fn set_default_account(&mut self, provider: super::accounts::AccountProvider, id: &str) {
        let id = id.trim();
        for account in self.accounts.iter_mut().filter(|a| a.provider == provider) {
            account.default = account.id == id;
        }
        self.save();
    }

    /// La cuenta con que se abrió una sesión (para retomarla con la misma).
    pub fn account_for_session(&self, session: &str) -> Option<&str> {
        self.session_accounts.get(session).map(String::as_str)
    }

    /// Anota con qué cuenta se abrió una sesión (con tope, sin guardar si es la de siempre).
    pub fn set_session_account(&mut self, session: &str, account: Option<&str>) {
        let session = session.trim();
        if session.is_empty() {
            return;
        }
        match account.map(str::trim).filter(|s| !s.is_empty() && *s != "default") {
            Some(id) => {
                self.session_accounts.insert(session.to_string(), id.to_string());
            }
            None => {
                self.session_accounts.remove(session);
                return;
            }
        }
        while self.session_accounts.len() > super::accounts::SESSION_ACCOUNTS_CAP {
            if let Some(first) = self.session_accounts.keys().next().cloned() {
                self.session_accounts.remove(&first);
            } else {
                break;
            }
        }
        self.save();
    }

    pub fn load() -> Self {
        let mut configs: Self = crate::paths::file("code-claude.json")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| {
                // Instalación nueva: el ancho de lectura de fábrica, no el `Default` de
                // la struct (que deja 0 = «Completo»).
                Self { chat_width: default_chat_width(), ..Self::default() }
            });
        configs.migrate_conv();
        // Solo Material 3 Expressive (`appearance::ONLY_EXPRESSIVE`).
        if crate::appearance::ONLY_EXPRESSIVE {
            configs.style = super::style::Style::Expressive;
        }
        // El modo claro u oscuro es el de «Tema de las ventanas» (`theme::code_mode`).
        if let Some(mode) = crate::theme::code_mode() {
            configs.mode = mode;
        }
        // Para revisar con capturas (`CODE_OPEN` en mod.rs): otro estilo o modo sin tocar
        // lo guardado.
        match std::env::var("CODE_STYLE").as_deref() {
            Ok("formal") => configs.style = super::style::Style::Formal,
            Ok("expressive") => configs.style = super::style::Style::Expressive,
            Ok("glass") => configs.style = super::style::Style::Glass,
            _ => {}
        }
        match std::env::var("CODE_MODE").as_deref() {
            Ok("light") => configs.mode = super::style::Mode::Light,
            Ok("dark") => configs.mode = super::style::Mode::Dark,
            _ => {}
        }
        // Para capturas: otra letra sin tocar lo guardado (como `CODE_STYLE`).
        match std::env::var("CODE_FONT").as_deref() {
            Ok("inter") => configs.font = CodeFont::Inter,
            Ok("roboto") => configs.font = CodeFont::Roboto,
            Ok("system") => configs.font = CodeFont::System,
            _ => {}
        }
        // Los componentes de gpui-m3 dibujan con la letra elegida desde el primer cuadro.
        gpui_m3::theme::set_font_family(configs.font.family());
        configs
    }

    pub fn save(&self) {
        // Una ventana abierta para capturas no guarda nada (ni el estilo de prueba).
        if std::env::var_os("CODE_OPEN").is_some() {
            return;
        }
        let Some(path) = crate::paths::file("code-claude.json") else {
            return;
        };
        match serde_json::to_string_pretty(self) {
            Ok(text) => {
                if let Err(error) = atic_core::write_atomic_str(&path, &text) {
                    tracing::warn!(%error, "atic code: no se guardó la configuración de Claude");
                }
            }
            Err(error) => tracing::warn!(%error, "atic code: configuración sin serializar"),
        }
    }

    pub fn get(&self, workspace: u64) -> ClaudeConfig {
        let mut config = self.by_workspace.get(&workspace).cloned().unwrap_or_default();
        if let Some(mode) = &self.permission_mode {
            config.permission_mode = mode.clone();
        }
        self.conv_prefs(workspace).put(&mut config);
        config
    }

    /// Las opciones de Conversaciones que rigen en el proyecto: las suyas o las globales.
    fn conv_prefs(&self, workspace: u64) -> ConvPrefs {
        self.conv_project.get(&workspace).copied().unwrap_or(self.conv_global)
    }

    /// El proyecto tiene sus propias opciones de Conversaciones (no sigue las globales).
    pub fn conv_overridden(&self, workspace: u64) -> bool {
        self.conv_project.contains_key(&workspace)
    }

    /// Los proyectos con sus propias opciones de Conversaciones, ordenados: son los
    /// que no siguen lo global (p. ej. compactan a su umbral aunque lo global diga «No»).
    pub fn conv_overrides(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.conv_project.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Elegir si el proyecto sigue las opciones globales o tiene las suyas (que parten
    /// copiando las que rigen ahora). Volver a las globales descarta las del proyecto.
    pub fn set_conv_overridden(&mut self, workspace: u64, own: bool) {
        if own == self.conv_overridden(workspace) {
            return;
        }
        if own {
            self.conv_project.insert(workspace, self.conv_global);
        } else {
            self.conv_project.remove(&workspace);
        }
        self.save();
    }

    /// «Aplicar a todos los proyectos»: lo que rige en este pasa a ser lo global y los demás
    /// dejan de tener opciones propias.
    pub fn apply_conv_to_all(&mut self, workspace: u64) {
        self.conv_global = self.conv_prefs(workspace);
        self.conv_project.clear();
        self.save();
    }

    /// Antes cada proyecto guardaba estas opciones dentro de su `ClaudeConfig`: los que se
    /// apartaron de los valores de fábrica conservan los suyos como propios.
    fn migrate_conv(&mut self) {
        if self.conv_migrated {
            return;
        }
        self.conv_migrated = true;
        let custom: Vec<(u64, ConvPrefs)> = self.by_workspace.iter().map(|(id, config)| (*id, ConvPrefs::of(config))).filter(|(_, prefs)| *prefs != ConvPrefs::default()).collect();
        self.conv_project.extend(custom);
    }

    /// El acento propio del espacio en este estilo.
    pub fn accent(&self, workspace: u64, style: super::style::Style) -> Option<u32> {
        self.accents.get(&workspace)?.get(style.key()).and_then(|hex| super::style::parse_hex(hex))
    }

    /// El acento que se ve: el del espacio en el estilo de ahora.
    pub fn active_accent(&self, workspace: Option<u64>) -> Option<u32> {
        self.accent(workspace?, self.style)
    }

    /// Fija (o con `None` quita) el acento del espacio en este estilo.
    pub fn set_accent(&mut self, workspace: u64, style: super::style::Style, color: Option<u32>) {
        match color {
            Some(rgb) => {
                self.accents.entry(workspace).or_default().insert(style.key().to_string(), super::style::to_hex(rgb));
            }
            None => {
                if let Some(map) = self.accents.get_mut(&workspace) {
                    map.remove(style.key());
                    if map.is_empty() {
                        self.accents.remove(&workspace);
                    }
                }
            }
        }
        self.save();
    }

    pub fn toggle_favorite(&mut self, workspace: u64) {
        match self.favorites.iter().position(|id| *id == workspace) {
            Some(index) => {
                self.favorites.remove(index);
            }
            None => self.favorites.push(workspace),
        }
        self.save();
    }

    /// La barra repartida en carpetas y sueltos, para los espacios `ids`.
    pub fn layout(&self, ids: &[u64]) -> SidebarLayout {
        sidebar_layout(ids, &self.favorites, &self.order, &self.groups, &self.space_group)
    }

    /// Crea una carpeta al final de la lista y devuelve su id.
    pub fn create_group(&mut self, name: &str) -> u64 {
        let id = self.groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        self.groups.push(SpaceGroup { id, name: name.trim().to_string(), collapsed: false });
        self.save();
        id
    }

    /// Renombra una carpeta; un nombre vacío no cambia nada.
    pub fn rename_group(&mut self, id: u64, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
            group.name = name.to_string();
            self.save();
        }
    }

    /// Borra la carpeta; sus espacios y chats quedan sueltos.
    pub fn delete_group(&mut self, id: u64) {
        self.groups.retain(|g| g.id != id);
        self.space_group.retain(|_, group| *group != id);
        self.session_group.retain(|_, group| *group != id);
        self.save();
    }

    /// Guarda las carpetas en el orden que quedó tras arrastrarlas.
    pub fn set_groups(&mut self, groups: Vec<SpaceGroup>) {
        self.groups = groups;
        self.save();
    }

    /// Mete un chat suelto en una carpeta, o lo devuelve a «Chats» (`None`).
    pub fn move_session_to_group(&mut self, session: &str, group: Option<u64>) {
        match group {
            Some(id) if self.groups.iter().any(|g| g.id == id) => {
                self.session_group.insert(session.to_string(), id);
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
                    group.collapsed = false;
                }
            }
            _ => {
                self.session_group.remove(session);
            }
        }
        self.save();
    }

    /// La carpeta de un chat suelto, si todavía existe.
    pub fn group_of_session(&self, session: &str) -> Option<u64> {
        self.session_group.get(session).copied().filter(|id| self.groups.iter().any(|g| g.id == *id))
    }

    /// Mete un espacio en una carpeta, o lo deja suelto (`None`). Una carpeta nueva
    /// o plegada se despliega para que se vea adónde fue.
    pub fn move_to_group(&mut self, workspace: u64, group: Option<u64>) {
        match group {
            Some(id) if self.groups.iter().any(|g| g.id == id) => {
                self.space_group.insert(workspace, id);
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
                    group.collapsed = false;
                }
            }
            _ => {
                self.space_group.remove(&workspace);
            }
        }
        self.save();
    }

    pub fn toggle_group(&mut self, id: u64) {
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
            group.collapsed = !group.collapsed;
            self.save();
        }
    }

    /// La carpeta de un espacio, si todavía existe.
    pub fn group_of(&self, workspace: u64) -> Option<u64> {
        self.space_group.get(&workspace).copied().filter(|id| self.groups.iter().any(|g| g.id == *id))
    }

    /// Cambia la barra entre carpetas por proyecto y una sola lista.
    pub fn set_font(&mut self, font: CodeFont) {
        self.font = font;
        gpui_m3::theme::set_font_family(font.family());
        self.save();
    }

    /// ¿Se ve el chip `id` de la fila bajo la caja?
    pub fn status_shown(&self, id: &str) -> bool {
        !self.status_hidden.iter().any(|h| h == id)
    }

    /// Muestra o esconde el chip `id` de la fila bajo la caja.
    pub fn set_status_shown(&mut self, id: &str, shown: bool) {
        self.status_hidden.retain(|h| h != id);
        if !shown {
            self.status_hidden.push(id.to_string());
        }
    }

    pub fn set_sidebar_list(&mut self, list: bool) {
        self.sidebar_list = list;
        self.save();
    }

    pub fn set_terminal_height(&mut self, height: f32) {
        self.terminal_height = Some(height.round());
        self.save();
    }

    /// Muestra u oculta un agente en el chat y la terminal.
    pub fn set_agent_hidden(&mut self, cli: &str, hidden: bool) {
        self.hidden_agents.retain(|c| c != cli);
        if hidden {
            self.hidden_agents.push(cli.to_string());
        }
        self.save();
    }

    /// El agente elegido para empezar (`None` es Claude).
    pub fn set_last_agent(&mut self, cli: Option<&str>) {
        let cli = cli.unwrap_or("claude");
        if self.last_agent.as_deref() != Some(cli) {
            self.last_agent = Some(cli.to_string());
            self.save();
        }
    }

    /// Una conversación nueva de Claude parte sin preguntar si el usuario lo pidió
    /// (`bypass_by_default`). Cambiar el modo después sigue valiendo.
    pub fn apply_bypass_default(&mut self, workspace: u64) {
        let mut config = self.get(workspace);
        if self.bypass_by_default && config.permission_mode != "bypassPermissions" {
            config.permission_mode = "bypassPermissions".into();
            self.set(workspace, config);
        }
    }

    /// Guarda lo elegido en un agente ACP (su `wanted`).
    pub fn set_acp_choices(&mut self, cli: &str, wanted: Value) {
        if self.acp_choices.get(cli) != Some(&wanted) {
            self.acp_choices.insert(cli.to_string(), wanted);
            self.save();
        }
    }

    pub fn agent_hidden(&self, cli: &str) -> bool {
        self.hidden_agents.iter().any(|c| c == cli)
    }

    pub fn set_terminal_dock(&mut self, dock: super::terminal::Dock) {
        self.terminal_dock = dock;
        self.save();
    }

    pub fn set_terminal_font(&mut self, size: f32) {
        self.terminal_font = Some(size);
        self.save();
    }

    /// Guarda el orden de la barra tras arrastrar un espacio.
    pub fn set_order(&mut self, order: Vec<u64>) {
        self.order = order;
        self.save();
    }

    /// La primera vez que se abre un espacio devuelve `true` y lo anota.
    pub fn first_open(&mut self, workspace: u64) -> bool {
        if self.opened.contains(&workspace) {
            return false;
        }
        self.opened.push(workspace);
        self.save();
        true
    }

    pub fn set(&mut self, workspace: u64, mut config: ClaudeConfig) {
        self.permission_mode = Some(config.permission_mode.clone());
        // Las opciones de Conversaciones van al proyecto si tiene las suyas, y si no, a las globales.
        let prefs = ConvPrefs::of(&config);
        if self.conv_overridden(workspace) {
            self.conv_project.insert(workspace, prefs);
        } else {
            self.conv_global = prefs;
        }
        ConvPrefs::default().put(&mut config);
        self.by_workspace.insert(workspace, config);
        self.save();
    }
}

/// Tapa a medias los correos de `text`: se ven las dos primeras letras y el dominio
/// (`an•••@example.com`), lo justo para reconocer la cuenta en una captura.
pub fn mask_emails(text: &str) -> String {
    text.split(' ')
        .map(|word| match word.find('@') {
            Some(at) if at > 0 && word[at + 1..].contains('.') => {
                let shown: String = word[..at].chars().take(2).collect();
                format!("{shown}•••{}", &word[at..])
            }
            _ => word.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_opciones_de_conversaciones_son_globales_y_un_proyecto_las_sobrescribe() {
        let mut configs = Configs::default();
        let mut config = configs.get(1);
        config.auto_compact_tokens = 300_000;
        configs.set(1, config);
        // Sin opciones propias, el cambio es global: lo ven todos los proyectos.
        assert_eq!(configs.get(2).auto_compact_tokens, 300_000);
        // Con las suyas, el proyecto se aparta y lo global no se mueve.
        configs.set_conv_overridden(1, true);
        let mut config = configs.get(1);
        config.auto_compact_tokens = 100_000;
        config.follow_up_steer = false;
        configs.set(1, config);
        assert_eq!(configs.get(1).auto_compact_tokens, 100_000);
        assert!(!configs.get(1).follow_up_steer);
        assert_eq!(configs.get(2).auto_compact_tokens, 300_000);
        assert!(configs.get(2).follow_up_steer);
        // «Aplicar a todos» sube las del proyecto a lo global y borra las propias.
        configs.apply_conv_to_all(1);
        assert_eq!(configs.get(2).auto_compact_tokens, 100_000);
        assert!(!configs.conv_overridden(1));
        // Volver a lo global descarta las del proyecto.
        configs.set_conv_overridden(2, true);
        configs.set_conv_overridden(2, false);
        assert!(!configs.conv_overridden(2));
    }

    #[test]
    fn lo_que_cada_proyecto_tenia_antes_pasa_a_ser_suyo() {
        let mut configs: Configs = serde_json::from_str(r#"{ "by_workspace": { "1": { "auto_compact_tokens": 300000 }, "2": {} } }"#).unwrap();
        configs.migrate_conv();
        assert_eq!(configs.get(1).auto_compact_tokens, 300_000);
        assert!(configs.conv_overridden(1));
        assert!(!configs.conv_overridden(2));
        assert_eq!(configs.get(2).auto_compact_tokens, 0);
    }

    #[test]
    fn bypass_por_defecto_es_opt_in_y_cubre_a_todos_los_proveedores() {
        let mut configs = Configs::default();
        assert!(!configs.bypass_by_default);
        configs.apply_bypass_default(1);
        assert_eq!(configs.get(1).permission_mode, "default");
        configs.bypass_by_default = true;
        configs.apply_bypass_default(1);
        assert_eq!(configs.get(1).permission_mode, "bypassPermissions");
        let old: Configs = serde_json::from_str(r#"{ "by_workspace": {} }"#).unwrap();
        assert!(!old.bypass_by_default);
        assert_eq!(acp_bypass_mode("codex", &["read-only", "full-access"]), Some("full-access"));
        assert_eq!(acp_bypass_mode("agy", &["default", "accept-edits", "auto"]), Some("auto"));
        assert_eq!(acp_bypass_mode("agy", &["default"]), None);
        for cli in ["opencode", "cursor", "grok"] {
            assert_eq!(acp_bypass_mode(cli, &["build", "plan", "full-access", "auto"]), None);
        }
    }

    #[test]
    fn se_sabe_que_proyectos_no_siguen_lo_global() {
        let mut configs: Configs = serde_json::from_str(
            r#"{ "by_workspace": {}, "conv_global": { "auto_compact_tokens": 0 }, "conv_project": { "9": { "auto_compact_tokens": 100000 }, "7": { "follow_up_steer": false } }, "conv_migrated": true }"#,
        )
        .unwrap();
        configs.migrate_conv();
        assert_eq!(configs.conv_overrides(), vec![7, 9]);
        // Lo global dice «No» pero el proyecto 9 compacta a los 100k: los ajustes lo avisan.
        assert_eq!(configs.get(2).auto_compact_tokens, 0);
        assert_eq!(configs.get(9).auto_compact_tokens, 100_000);
    }

    #[test]
    fn el_modo_de_permisos_sigue_en_otro_proyecto() {
        let mut configs = Configs::default();
        configs.by_workspace.insert(1, ClaudeConfig { permission_mode: "plan".into(), ..Default::default() });
        assert_eq!(configs.get(1).permission_mode, "plan");
        configs.permission_mode = Some("bypassPermissions".into());
        assert_eq!(configs.get(1).permission_mode, "bypassPermissions");
        assert_eq!(configs.get(7).permission_mode, "bypassPermissions");
    }

    #[test]
    fn la_predeterminada_es_por_proveedor() {
        use crate::code::accounts::{AccountProvider, AgentAccount};
        let cuenta = |provider: AccountProvider, id: &str, default: bool| AgentAccount { provider, id: id.into(), name: id.into(), dir: None, default, share: vec![] };
        let configs = Configs { accounts: vec![cuenta(AccountProvider::Claude, "a", false), cuenta(AccountProvider::Codex, "b", true)], ..Default::default() };
        assert_eq!(configs.default_account(AccountProvider::Claude), None);
        assert_eq!(configs.default_account(AccountProvider::Codex).as_deref(), Some("b"));
        assert_eq!(configs.accounts_for(AccountProvider::Claude).iter().map(|a| a.id.clone()).collect::<Vec<_>>(), vec!["a"]);
    }

    #[test]
    fn el_tope_de_subagentes_es_seis_salvo_que_se_elija_otro() {
        let old: Configs = serde_json::from_str(r#"{ "by_workspace": {} }"#).unwrap();
        assert_eq!(old.subagent_limit(), DEFAULT_SUBAGENT_LIMIT);
        assert_eq!(DEFAULT_SUBAGENT_LIMIT, 6);
        let chosen: Configs = serde_json::from_str(r#"{ "by_workspace": {}, "subagent_limit": 10 }"#).unwrap();
        assert_eq!(chosen.subagent_limit(), 10);
        let absurd: Configs = serde_json::from_str(r#"{ "by_workspace": {}, "subagent_limit": 500 }"#).unwrap();
        assert_eq!(absurd.subagent_limit(), MAX_SUBAGENT_LIMIT);
    }

    #[test]
    fn las_carpetas_fuera_del_proyecto_preguntan_salvo_que_se_elija_otra_cosa() {
        // Un JSON viejo sin el campo carga con el ajuste de siempre: preguntar.
        let viejo: Configs = serde_json::from_str(r#"{ "by_workspace": {} }"#).unwrap();
        assert_eq!(viejo.outside_folders, OutsideFolders::Ask);
        assert_eq!(Configs::default().outside_folders, OutsideFolders::Ask);
        // El filtro de gasto tampoco viene en una configuración de antes: todo sigue igual.
        assert_eq!(viejo.model_spend, ModelSpend::Allow);
        assert!(viejo.model_spend_allowed.is_empty());
        // Tampoco el tope por tanda: sin tope.
        assert_eq!((viejo.batch_limit, Configs::default().batch_limit), (0, 0));
        // Los tres valores van y vuelven del JSON con su nombre de siempre.
        for (valor, nombre) in [(OutsideFolders::Ask, "ask"), (OutsideFolders::Allow, "allow"), (OutsideFolders::Deny, "deny")] {
            let saved = serde_json::to_value(valor).unwrap();
            assert_eq!(saved, json!(nombre));
            assert_eq!(serde_json::from_value::<OutsideFolders>(saved).unwrap(), valor);
        }
        // Sin lo sensible, manda el ajuste.
        assert_eq!(OutsideFolders::Ask.action(false), OutsideAction::Ask);
        assert_eq!(OutsideFolders::Allow.action(false), OutsideAction::Allow);
        assert_eq!(OutsideFolders::Deny.action(false), OutsideAction::Deny);
        // Lo sensible se rechaza siempre, haya lo que haya.
        for valor in OutsideFolders::ALL {
            assert_eq!(valor.action(true), OutsideAction::Sensitive, "{valor:?}");
        }
    }

    #[test]
    fn el_modo_de_modelos_es_orquestador_y_devuelve_el_pedido() {
        assert_eq!(ModelPrefs::default().mode, ModelMode::Orchestrator);
        assert_eq!(Configs::default().model_prefs.mode, ModelMode::Orchestrator);
        // Sin configurar, lo vacío se hereda del padre: vuelve tal cual.
        let empty = ModelRef::default();
        assert_eq!(ModelPrefs::default().resolve(Some("implementation"), Some("plan"), &empty), empty);
    }

    #[test]
    fn un_json_viejo_sin_model_prefs_carga_como_orquestador() {
        let old: Configs = serde_json::from_str(r#"{ "by_workspace": {} }"#).unwrap();
        assert_eq!(old.model_prefs, ModelPrefs::default());
        assert_eq!(old.model_prefs.mode, ModelMode::Orchestrator);
    }

    #[test]
    fn los_tres_modos_van_y_vuelven_del_json() {
        for mode in [ModelMode::Orchestrator, ModelMode::Configured, ModelMode::Single] {
            let prefs = ModelPrefs { mode, single: ModelRef { backend: "codex".into(), model: "gpt".into(), effort: "high".into() }, ..Default::default() };
            let back: ModelPrefs = serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
            assert_eq!(back, prefs);
        }
        let saved = serde_json::to_value(&ModelPrefs { mode: ModelMode::Configured, ..Default::default() }).unwrap();
        assert_eq!(saved["mode"], "configured");
        let saved = serde_json::to_value(&ModelPrefs { mode: ModelMode::Single, ..Default::default() }).unwrap();
        assert_eq!(saved["mode"], "single");
    }

    #[test]
    fn lo_que_el_pedido_ya_trae_siempre_gana() {
        let request = ModelRef { backend: "cursor".into(), model: "m-pedido".into(), effort: "low".into() };
        let single = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "max".into() },
            ..Default::default()
        };
        assert_eq!(single.resolve(Some("implementation"), Some("plan"), &request), request);
        let mut by_role = HashMap::new();
        by_role.insert("implementation".into(), ModelRef { backend: "codex".into(), model: "m-rol".into(), effort: "max".into() });
        let configured = ModelPrefs { mode: ModelMode::Configured, by_role, ..Default::default() };
        assert_eq!(configured.resolve(Some("implementation"), Some("plan"), &request), request);
    }

    #[test]
    fn el_modo_unico_rellena_lo_vacio_campo_por_campo() {
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "codex".into(), model: "m-single".into(), effort: "high".into() },
            ..Default::default()
        };
        let request = ModelRef { backend: "".into(), model: "m-pedido".into(), effort: "".into() };
        assert_eq!(
            prefs.resolve(Some("test"), Some("patch"), &request),
            ModelRef { backend: "codex".into(), model: "m-pedido".into(), effort: "high".into() }
        );
        // Los espacios se normalizan: cuentan como vacíos.
        let request = ModelRef { backend: "  ".into(), model: "  m-pedido  ".into(), effort: "".into() };
        assert_eq!(
            prefs.resolve(None, None, &request),
            ModelRef { backend: "codex".into(), model: "m-pedido".into(), effort: "high".into() }
        );
    }

    #[test]
    fn el_modelo_de_un_predeterminado_no_se_le_pasa_a_otro_agente() {
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "opencode".into(), model: "opencode-go/muse".into(), effort: "high".into() },
            ..Default::default()
        };
        // Pidió Claude a mano: el modelo y el esfuerzo de OpenCode no le sirven.
        let request = ModelRef { backend: "claude-code".into(), model: "".into(), effort: "".into() };
        assert_eq!(prefs.resolve(Some("implementation"), None, &request), ModelRef { backend: "claude-code".into(), model: "".into(), effort: "".into() });
        // Pidió el mismo agente del predeterminado: se rellena como siempre.
        let request = ModelRef { backend: "opencode".into(), model: "".into(), effort: "".into() };
        assert_eq!(
            prefs.resolve(None, None, &request),
            ModelRef { backend: "opencode".into(), model: "opencode-go/muse".into(), effort: "high".into() }
        );
        // «claude» y «claude-code» son el mismo agente.
        let prefs = ModelPrefs {
            mode: ModelMode::Single,
            single: ModelRef { backend: "claude".into(), model: "sonnet".into(), effort: "".into() },
            ..Default::default()
        };
        let request = ModelRef { backend: "claude-code".into(), model: "".into(), effort: "".into() };
        assert_eq!(prefs.resolve(None, None, &request), ModelRef { backend: "claude-code".into(), model: "sonnet".into(), effort: "".into() });
        // Sin agente pedido, el predeterminado manda completo.
        let request = ModelRef::default();
        assert_eq!(prefs.resolve(None, None, &request), prefs.single);
    }

    #[test]
    fn el_modo_configurado_rellena_por_rol_y_sin_rol_es_general() {
        let mut by_role = HashMap::new();
        by_role.insert("implementation".into(), ModelRef { backend: "codex".into(), model: "m-impl".into(), effort: "".into() });
        by_role.insert("general".into(), ModelRef { backend: "".into(), model: "m-general".into(), effort: "".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, ..Default::default() };
        assert_eq!(
            prefs.resolve(Some("implementation"), None, &ModelRef::default()),
            ModelRef { backend: "codex".into(), model: "m-impl".into(), effort: "".into() }
        );
        // Sin rol rige "general".
        assert_eq!(
            prefs.resolve(None, None, &ModelRef::default()),
            ModelRef { backend: "".into(), model: "m-general".into(), effort: "".into() }
        );
        // Un rol sin entrada no rellena nada.
        assert_eq!(prefs.resolve(Some("research"), None, &ModelRef::default()), ModelRef::default());
    }

    #[test]
    fn el_kind_solo_refina_con_backend_vacio_o_auto() {
        let mut by_role = HashMap::new();
        by_role.insert("general".into(), ModelRef { backend: "".into(), model: "m-rol".into(), effort: "".into() });
        let mut by_kind = HashMap::new();
        by_kind.insert("plan".into(), ModelRef { backend: "".into(), model: "m-kind".into(), effort: "high".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, by_kind, ..Default::default() };
        // El backend sigue vacío: el kind rellena lo que el rol dejó vacío, sin pisarlo.
        assert_eq!(
            prefs.resolve(None, Some("plan"), &ModelRef::default()),
            ModelRef { backend: "".into(), model: "m-rol".into(), effort: "high".into() }
        );
        // Con "auto" (incluso con espacios) también refina.
        let mut by_role = HashMap::new();
        by_role.insert("general".into(), ModelRef { backend: " auto ".into(), model: "".into(), effort: "".into() });
        let mut by_kind = HashMap::new();
        by_kind.insert("plan".into(), ModelRef { backend: "codex".into(), model: "m-kind".into(), effort: "high".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, by_kind, ..Default::default() };
        assert_eq!(
            prefs.resolve(None, Some("plan"), &ModelRef::default()),
            ModelRef { backend: "auto".into(), model: "m-kind".into(), effort: "high".into() }
        );
        // Con un backend concreto el kind no entra.
        let mut by_role = HashMap::new();
        by_role.insert("general".into(), ModelRef { backend: "cursor".into(), model: "".into(), effort: "".into() });
        let mut by_kind = HashMap::new();
        by_kind.insert("plan".into(), ModelRef { backend: "codex".into(), model: "m-kind".into(), effort: "high".into() });
        let prefs = ModelPrefs { mode: ModelMode::Configured, by_role, by_kind, ..Default::default() };
        assert_eq!(
            prefs.resolve(None, Some("plan"), &ModelRef::default()),
            ModelRef { backend: "cursor".into(), model: "".into(), effort: "".into() }
        );
    }

    #[test]
    fn el_modo_configurado_vacio_es_orquestador() {
        let prefs = ModelPrefs { mode: ModelMode::Configured, ..Default::default() };
        let request = ModelRef { backend: "".into(), model: "m-pedido".into(), effort: "".into() };
        assert_eq!(prefs.resolve(Some("implementation"), Some("plan"), &request), request);
        assert_eq!(prefs.resolve(None, None, &ModelRef::default()), ModelRef::default());
    }

    #[test]
    fn la_vista_dividida_abre_sola_salvo_que_se_elija_otra_cosa() {
        // Una configuración de antes, sin el campo: abrir sola.
        let old: Configs = serde_json::from_str(r#"{ "by_workspace": {}, "sidebar_list": true }"#).unwrap();
        assert_eq!(old.split_pick, SplitPick::Alone);
        assert!(old.sidebar_list);
        let replace: Configs = serde_json::from_str(r#"{ "by_workspace": {}, "split_pick": "replace" }"#).unwrap();
        assert_eq!(replace.split_pick, SplitPick::Replace);
        // Y se guarda con el nombre que se lee.
        let saved = serde_json::to_value(&replace).unwrap();
        assert_eq!(saved["split_pick"], "replace");
        assert_eq!(Configs::default().split_pick, SplitPick::Alone);
    }

    #[test]
    fn el_indice_del_ancho_toma_el_mas_cercano() {
        assert_eq!(chat_width_index(0.), 0);
        assert_eq!(chat_width_index(-5.), 0);
        assert_eq!(chat_width_index(700.), 1);
        assert_eq!(chat_width_index(840.), 2);
        assert_eq!(chat_width_index(860.), 2);
        assert_eq!(chat_width_index(2000.), 4);
    }

    #[test]
    fn lo_predeterminado_no_fuerza_modelo_ni_esfuerzo() {
        let mut params = json!({ "key": "c1" });
        ClaudeConfig::default().start_params(&mut params);
        assert_eq!(params["permissionMode"], "default");
        assert!(params.get("model").is_none() && params.get("effort").is_none());

        let config = ClaudeConfig { model: "opus".into(), effort: "high".into(), permission_mode: "plan".into(), thinking: true, ..Default::default() };
        let mut params = json!({});
        config.start_params(&mut params);
        assert_eq!((&params["model"], &params["effort"], &params["thinking"]), (&json!("opus"), &json!("high"), &json!(true)));
        assert_eq!(config.mode_label(), "Plan");
    }

    #[test]
    fn el_modo_codigo_solo_se_manda_encendido() {
        let mut params = json!({});
        ClaudeConfig::default().start_params(&mut params);
        assert!(params.get("codeMode").is_none());

        let mut params = json!({});
        ClaudeConfig { code_mode: true, ..Default::default() }.start_params(&mut params);
        assert_eq!(params["codeMode"], "original");
    }

    #[test]
    fn el_modo_codigo_pide_una_version_reciente() {
        assert!(supports_code_mode(Some("2.1.346")));
        assert!(supports_code_mode(Some("2.2.0")));
        assert!(supports_code_mode(Some("2.1.400")));
        assert!(!supports_code_mode(Some("2.1.293")));
        assert!(!supports_code_mode(Some("1.9.999")));
        assert!(!supports_code_mode(None));
    }

    #[test]
    fn en_vivo_solo_van_los_ajustes_que_cambiaron() {
        let before = ClaudeConfig::default();
        let after = ClaudeConfig { effort: "max".into(), sandbox: true, ..before.clone() };
        // El esfuerzo no se difunde: va a la conversación visible.
        assert_eq!(after.flags(Some(&before)), json!({ "sandbox": { "enabled": true } }));
        // Al abrir, todos menos el sandbox apagado y el esfuerzo (que va aparte).
        let all = before.flags(None);
        assert!(all.get("sandbox").is_none() && all.get("effortLevel").is_none());
        assert_eq!(all["outputStyle"], "default");
    }

    #[test]
    fn cambiar_de_modelo_al_marcar_llega_a_claude_code() {
        // Va al abrir la sesión y, si cambia, en vivo (`switchModelsOnFlag`).
        let before = ClaudeConfig::default();
        assert_eq!(before.flags(None)["switchModelsOnFlag"], true);
        let after = ClaudeConfig { switch_model_on_flag: false, ..before.clone() };
        assert_eq!(after.flags(Some(&before)), json!({ "switchModelsOnFlag": false }));
    }

    #[test]
    fn los_correos_se_tapan_a_medias() {
        assert_eq!(mask_emails("ana@example.com"), "an•••@example.com");
        assert_eq!(mask_emails("ana@example.com's Organization"), "an•••@example.com's Organization");
        assert_eq!(mask_emails("Claude Max"), "Claude Max");
        assert_eq!(mask_emails("a@b"), "a@b");
    }

    #[test]
    fn los_favoritos_van_primero_sin_perder_el_orden() {
        assert_eq!(sidebar_order(&[1, 2, 3, 4], &[], &[]), vec![1, 2, 3, 4]);
        assert_eq!(sidebar_order(&[1, 2, 3, 4], &[3], &[]), vec![3, 1, 2, 4]);
        // Entre favoritos manda el orden de la lista, no el de marcarlos.
        assert_eq!(sidebar_order(&[1, 2, 3, 4], &[4, 2], &[]), vec![2, 4, 1, 3]);
        // Un favorito que ya no existe no aparece.
        assert_eq!(sidebar_order(&[1, 2], &[9, 2], &[]), vec![2, 1]);
    }

    #[test]
    fn el_orden_guardado_manda_dentro_de_cada_grupo() {
        // Sin favoritos, el orden del usuario.
        assert_eq!(sidebar_order(&[1, 2, 3, 4], &[], &[4, 3, 2, 1]), vec![4, 3, 2, 1]);
        // Los favoritos siguen primero y entre ellos manda el orden guardado.
        assert_eq!(sidebar_order(&[1, 2, 3, 4], &[1, 3], &[4, 3, 2, 1]), vec![3, 1, 4, 2]);
        // Un espacio nuevo (sin lugar guardado) va al final de su grupo; uno que ya no existe se ignora.
        assert_eq!(sidebar_order(&[1, 2, 3, 5], &[], &[9, 3, 2, 1]), vec![3, 2, 1, 5]);
        assert_eq!(sidebar_order(&[1, 2, 3, 5, 6], &[6], &[3, 2, 1]), vec![6, 3, 2, 1, 5]);
    }

    fn group(id: u64, name: &str) -> SpaceGroup {
        SpaceGroup { id, name: name.to_string(), collapsed: false }
    }

    #[test]
    fn la_barra_se_reparte_en_carpetas_y_sueltos() {
        let groups = [group(1, "Trabajo"), group(2, "Personal")];
        let placed: HashMap<u64, u64> = [(1, 1), (3, 1), (4, 2)].into();
        let layout = sidebar_layout(&[1, 2, 3, 4, 5], &[], &[], &groups, &placed);
        assert_eq!(layout, SidebarLayout { groups: vec![(1, vec![1, 3]), (2, vec![4])], loose: vec![2, 5] });
        // Dentro de cada carpeta, los favoritos primero y luego el orden guardado.
        let layout = sidebar_layout(&[1, 2, 3, 4, 5], &[3], &[3, 1], &groups, &placed);
        assert_eq!(layout.groups[0], (1, vec![3, 1]));
    }

    #[test]
    fn una_carpeta_borrada_deja_sus_espacios_sueltos() {
        // El mapa guardado puede apuntar a una carpeta que ya no está: ese espacio queda suelto.
        let placed: HashMap<u64, u64> = [(1, 7)].into();
        assert_eq!(sidebar_layout(&[1, 2], &[], &[], &[], &placed), SidebarLayout { groups: vec![], loose: vec![1, 2] });
        // Una carpeta vacía igual se ve.
        let layout = sidebar_layout(&[1], &[], &[], &[group(3, "Vacía")], &HashMap::new());
        assert_eq!(layout.groups, vec![(3, vec![])]);
    }

    #[test]
    fn reordenar_dentro_de_una_carpeta_no_mueve_los_de_afuera() {
        // 1, 3 y 5 son de la carpeta; 2 y 4 están afuera y se quedan donde estaban.
        assert_eq!(replace_in_slots(&[1, 2, 3, 4, 5], &[1, 3, 5], vec![5, 1, 3]), vec![5, 2, 1, 4, 3]);
    }

    #[test]
    fn las_carpetas_se_crean_renombran_y_borran() {
        let mut configs = Configs::default();
        let work = configs.create_group(" Trabajo ");
        let home = configs.create_group("Personal");
        assert_eq!((work, home), (1, 2));
        assert_eq!(configs.groups[0].name, "Trabajo");
        configs.rename_group(home, "  ");
        assert_eq!(configs.groups[1].name, "Personal");
        configs.rename_group(home, "Casa");
        assert_eq!(configs.groups[1].name, "Casa");
        configs.move_to_group(10, Some(work));
        configs.toggle_group(work);
        assert!(configs.groups[0].collapsed);
        // Meter otro espacio en una carpeta plegada la despliega.
        configs.move_to_group(11, Some(work));
        assert!(!configs.groups[0].collapsed);
        assert_eq!(configs.group_of(10), Some(work));
        // Una carpeta que no existe deja el espacio suelto.
        configs.move_to_group(10, Some(99));
        assert_eq!(configs.group_of(10), None);
        configs.delete_group(work);
        assert_eq!(configs.group_of(11), None);
        assert_eq!(configs.groups.len(), 1);
        // Los ids no se repiten aunque se borre la del medio.
        assert_eq!(configs.create_group("Otra"), 3);
    }

    #[test]
    fn los_chats_sueltos_tambien_van_en_carpetas() {
        let mut configs = Configs::default();
        let work = configs.create_group("Trabajo");
        let home = configs.create_group("Casa");
        configs.move_session_to_group("s1", Some(work));
        configs.move_session_to_group("s2", Some(home));
        assert_eq!(configs.group_of_session("s1"), Some(work));
        // Moverlo a otra carpeta lo saca de la anterior; `None` lo devuelve a «Chats».
        configs.move_session_to_group("s1", Some(home));
        assert_eq!(configs.group_of_session("s1"), Some(home));
        configs.move_session_to_group("s1", None);
        assert_eq!(configs.group_of_session("s1"), None);
        // Una carpeta que no existe deja el chat suelto, y borrar la carpeta suelta sus chats.
        configs.move_session_to_group("s3", Some(99));
        assert_eq!(configs.group_of_session("s3"), None);
        configs.delete_group(home);
        assert_eq!(configs.group_of_session("s2"), None);
        assert!(configs.session_group.is_empty());
    }

    #[test]
    fn guardar_conserva_los_campos_que_esta_version_no_conoce() {
        let json = r#"{"by_workspace":{},"space_group":{"5":1},"campo_futuro":{"a":[1,2]},"otro":true}"#;
        let configs: Configs = serde_json::from_str(json).unwrap();
        // Los campos que sí conoce, con claves numéricas, siguen leyéndose.
        assert_eq!(configs.space_group.get(&5), Some(&1));
        let saved: Value = serde_json::from_str(&serde_json::to_string(&configs).unwrap()).unwrap();
        assert_eq!(saved["campo_futuro"], json!({"a": [1, 2]}));
        assert_eq!(saved["otro"], json!(true));
        assert_eq!(saved["space_group"], json!({"5": 1}));
    }

    #[test]
    fn las_carpetas_se_reordenan() {
        let mut configs = Configs::default();
        let (a, b, c) = (configs.create_group("A"), configs.create_group("B"), configs.create_group("C"));
        let mut groups = configs.groups.clone();
        gpui_m3::apply_reorder(&mut groups, gpui_m3::ReorderEvent { from: 2, to: 0 });
        configs.set_groups(groups);
        assert_eq!(configs.groups.iter().map(|g| g.id).collect::<Vec<_>>(), vec![c, a, b]);
    }

    #[test]
    fn de_cada_familia_se_ve_el_modelo_mas_nuevo() {
        let list: Vec<(String, String)> = [("", "Predeterminado"), ("opus-41", "Opus 4.1"), ("opus-45", "Opus 4.5"), ("sonnet-45", "Sonnet 4.5"), ("sonnet-4", "Sonnet 4")]
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect();
        assert_eq!(split_models(&list, ""), (vec![0, 2, 3], vec![1, 4]));
        // El elegido se ve aunque sea viejo.
        assert_eq!(split_models(&list, "opus-41"), (vec![0, 1, 2, 3], vec![4]));
    }

    fn models(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect()
    }

    #[test]
    fn el_nombre_del_modelo_sale_de_la_lista_o_del_id() {
        let list = models(&[("", "Default (recommended)"), ("opus", "Opus 4.5")]);
        assert_eq!(model_name(&list, ""), "Predeterminado");
        assert_eq!(model_name(&list, "opus"), "Opus 4.5");
        assert_eq!(model_name(&[], "claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(model_name(&[], "claude-opus-4-20250514"), "Opus 4");
        assert_eq!(model_name(&[], "claude-sonnet-4-5"), "Sonnet 4.5");
        assert_eq!(model_name(&[], "default"), "Predeterminado");
        assert_eq!(model_name(&[], "sonnet"), "Sonnet");
        // Lo que no es un id de Claude se deja como viene, con mayúscula.
        assert_eq!(model_name(&[], "claude-opus-4-5[1m]"), "Claude-opus-4-5[1m]");
    }

    #[test]
    fn el_submenu_marca_el_alias_del_modelo_retomado() {
        let list = models(&[("", "Predeterminado"), ("opus", "Opus 4.5"), ("sonnet", "Sonnet 4.5")]);
        assert_eq!(current_model(&list, "sonnet"), Some("sonnet"));
        assert_eq!(current_model(&list, ""), Some(""));
        assert_eq!(current_model(&list, "claude-opus-4-5-20251101"), Some("opus"));
        assert_eq!(current_model(&list, "claude-haiku-4-5"), None);
    }

    #[test]
    fn el_alias_y_el_id_son_el_mismo_modelo() {
        let list = models(&[("", "Predeterminado"), ("opus", "Opus 4.5"), ("sonnet", "Sonnet 4.5")]);
        assert!(same_model(&list, "opus", "claude-opus-4-5-20251101"));
        assert!(same_model(&list, "opus", "opus"));
        assert!(!same_model(&list, "sonnet", "claude-opus-4-5"));
        assert!(!same_model(&list, "", "opus"));
        // Sin lista, el alias no tiene versión y no se confunde con un id.
        assert!(!same_model(&[], "opus", "claude-opus-4-5"));
    }

    #[test]
    fn los_tres_niveles_resumen_el_modo_guardado() {
        assert_eq!(AutonomyLevel::of_mode("default"), AutonomyLevel::Ask);
        assert_eq!(AutonomyLevel::of_mode("acceptEdits"), AutonomyLevel::AcceptEdits);
        assert_eq!(AutonomyLevel::of_mode("bypassPermissions"), AutonomyLevel::Autonomous);
        // El plan y los que no se conocen preguntan (lo seguro).
        assert_eq!(AutonomyLevel::of_mode("plan"), AutonomyLevel::Ask);
        assert_eq!(AutonomyLevel::of_mode("raro"), AutonomyLevel::Ask);
        // Y vuelven a su modo.
        for level in AutonomyLevel::ALL {
            assert_eq!(AutonomyLevel::of_mode(level.mode()), level);
        }
        assert!(AutonomyLevel::Autonomous.is_autonomous());
        assert!(!AutonomyLevel::Ask.is_autonomous() && !AutonomyLevel::AcceptEdits.is_autonomous());
    }

    #[test]
    fn de_fabrica_se_pregunta() {
        assert_eq!(ClaudeConfig::default().permission_mode, "default");
        assert_eq!(AutonomyLevel::of_mode(&ClaudeConfig::default().permission_mode), AutonomyLevel::Ask);
    }

    fn states(list: &[(Provider, bool, bool, bool)]) -> Vec<ProviderState> {
        list.iter().map(|(provider, installed, signed_in, quota_ok)| ProviderState { provider: *provider, installed: *installed, signed_in: *signed_in, quota_ok: *quota_ok }).collect()
    }

    fn listo(provider: Provider) -> ProviderState {
        ProviderState { provider, installed: true, signed_in: true, quota_ok: true }
    }

    #[test]
    fn sin_sesion_en_ninguno_no_hay_predeterminado() {
        let all: Vec<ProviderState> = Provider::ORDER.into_iter().map(|provider| ProviderState { provider, installed: true, signed_in: false, quota_ok: true }).collect();
        assert_eq!(default_provider(&all, None, None), None);
        // Tampoco con preferencia o último uso si ninguno tiene sesión.
        assert_eq!(default_provider(&all, Some(Provider::Codex), Some(Provider::Claude)), None);
        // Y sin estados, nada.
        assert_eq!(default_provider(&[], None, None), None);
    }

    #[test]
    fn solo_codex_con_sesion_gana() {
        let all: Vec<ProviderState> = Provider::ORDER
            .into_iter()
            .map(|provider| ProviderState { provider, installed: true, signed_in: provider == Provider::Codex, quota_ok: true })
            .collect();
        assert_eq!(default_provider(&all, None, None), Some(Provider::Codex));
    }

    #[test]
    fn claude_con_sesion_pero_sin_cuota_pierde_con_codex() {
        let all = states(&[
            (Provider::Claude, true, true, false),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, false, false, true),
            (Provider::Antigravity, false, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, false, false, true),
        ]);
        // Claude no es el predeterminado sin cuota, aunque vaya primero.
        assert_eq!(default_provider(&all, None, None), Some(Provider::Codex));
        // Ni pidiéndolo explícito: la preferencia inválida se ignora.
        assert_eq!(default_provider(&all, None, Some(Provider::Claude)), Some(Provider::Codex));
    }

    #[test]
    fn la_preferencia_explicita_valida_gana() {
        let all = states(&[
            (Provider::Claude, true, true, true),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, false, false, true),
            (Provider::Antigravity, false, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, true, true, true),
        ]);
        // Grok listo, aunque el último usado sea Codex y Claude vaya primero.
        assert_eq!(default_provider(&all, Some(Provider::Codex), Some(Provider::Grok)), Some(Provider::Grok));
    }

    #[test]
    fn la_preferencia_sin_sesion_se_ignora_con_el_ultimo_usado() {
        let all = states(&[
            (Provider::Claude, true, false, true),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, false, false, true),
            (Provider::Antigravity, false, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, false, false, true),
        ]);
        // Claude pedido pero sin sesión: vale el último usado con éxito.
        assert_eq!(default_provider(&all, Some(Provider::Codex), Some(Provider::Claude)), Some(Provider::Codex));
        // Y sin último uso, el primero listo en el orden.
        assert_eq!(default_provider(&all, None, Some(Provider::Claude)), Some(Provider::Codex));
    }

    #[test]
    fn el_ultimo_usado_desempata_antes_que_el_orden() {
        let all = states(&[
            (Provider::Claude, false, false, true),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, true, true, true),
            (Provider::Antigravity, false, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, false, false, true),
        ]);
        assert_eq!(default_provider(&all, Some(Provider::OpenCode), None), Some(Provider::OpenCode));
        // Sin último uso, manda el orden: Codex antes que OpenCode.
        assert_eq!(default_provider(&all, None, None), Some(Provider::Codex));
        // El último usado sin sesión no vale: sigue el orden.
        assert_eq!(default_provider(&all, Some(Provider::Grok), None), Some(Provider::Codex));
    }

    #[test]
    fn sin_instalar_no_cuenta_aunque_se_prefiera() {
        let all = states(&[
            (Provider::Claude, false, false, true),
            (Provider::Codex, true, true, true),
            (Provider::OpenCode, false, false, true),
            (Provider::Antigravity, false, false, true),
            (Provider::Cursor, false, false, true),
            (Provider::Grok, false, false, true),
        ]);
        assert_eq!(default_provider(&all, None, Some(Provider::OpenCode)), Some(Provider::Codex));
    }

    #[test]
    fn el_motivo_sale_del_estado_en_orden() {
        assert_eq!(ProviderIssue::of(listo(Provider::Claude)), None);
        let state = ProviderState { provider: Provider::Claude, installed: false, signed_in: false, quota_ok: false };
        assert_eq!(ProviderIssue::of(state), Some(ProviderIssue::NotInstalled));
        let state = ProviderState { provider: Provider::Codex, installed: true, signed_in: false, quota_ok: false };
        assert_eq!(ProviderIssue::of(state), Some(ProviderIssue::NoSession));
        let state = ProviderState { provider: Provider::Codex, installed: true, signed_in: true, quota_ok: false };
        assert_eq!(ProviderIssue::of(state), Some(ProviderIssue::NoQuota));
    }

    #[test]
    fn los_cli_van_y_vuelven_de_proveedor() {
        assert_eq!(Provider::from_cli(None), Provider::Claude);
        assert_eq!(Provider::from_cli(Some("claude-code")), Provider::Claude);
        assert_eq!(Provider::from_cli(Some(" Codex ")), Provider::Codex);
        assert_eq!(Provider::from_cli(Some("cursor-agent")), Provider::Cursor);
        assert_eq!(Provider::from_cli(Some("agy")), Provider::Antigravity);
        assert_eq!(Provider::from_cli(Some("antigravity")), Provider::Antigravity);
        assert_eq!(Provider::from_cli(Some("opencode")), Provider::OpenCode);
        assert_eq!(Provider::from_cli(Some("grok")), Provider::Grok);
        // Uno que no existe cuenta como Claude, igual que el hub.
        assert_eq!(Provider::from_cli(Some("raro")), Provider::Claude);
        assert_eq!(Provider::parse("cursor"), Some(Provider::Cursor));
        assert_eq!(Provider::parse("claude"), Some(Provider::Claude));
        assert_eq!(Provider::parse("raro"), None);
        assert_eq!(Provider::Codex.cli(), Some("codex"));
        assert_eq!(Provider::Claude.cli(), None);
        assert_eq!(Provider::Cursor.agent_id(), "cursor-agent");
        assert_eq!(Provider::Claude.agent_id(), "claude");
    }

    #[test]
    fn las_cuentas_se_agregan_marcan_y_quitan() {
        use super::super::accounts::{AccountProvider, AgentAccount};
        let mut configs = Configs::default();
        let cuenta = |id: &str, default: bool| AgentAccount {
            provider: AccountProvider::Claude,
            id: id.into(),
            name: id.into(),
            dir: None,
            default,
            share: Vec::new(),
        };
        configs.add_account(cuenta("trabajo", true));
        configs.add_account(cuenta("personal", false));
        assert_eq!(configs.default_account(AccountProvider::Claude).as_deref(), Some("trabajo"));
        // Marcar otra desmarca la anterior; "default" deja a la de siempre.
        configs.set_default_account(AccountProvider::Claude, "personal");
        assert_eq!(configs.default_account(AccountProvider::Claude).as_deref(), Some("personal"));
        configs.set_default_account(AccountProvider::Claude, "default");
        assert_eq!(configs.default_account(AccountProvider::Claude), None);
        // La de siempre no se puede quitar ni agregar.
        assert!(!configs.remove_account(AccountProvider::Claude, "default"));
        configs.add_account(AgentAccount { id: "default".into(), ..cuenta("x", false) });
        assert!(configs.accounts_for(AccountProvider::Claude).iter().all(|a| a.id != "default"));
        assert!(configs.remove_account(AccountProvider::Claude, "trabajo"));
        assert!(!configs.remove_account(AccountProvider::Claude, "trabajo"));
    }
}
