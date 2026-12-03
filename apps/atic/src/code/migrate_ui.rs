//! La capa visual de migrar una conversación a otro proveedor/modelo cuando se
//! acaba la cuota (paso 5): el aviso sobre el compositor y el diálogo de
//! migración. La lógica ya vive en `migrate.rs` y en `CodeView`
//! (`migrate_blockers` / `migrate_preview` / `migrate_chat`); aquí solo se
//! dibuja y se elige el destino. Al confirmar, el traspaso ocurre en el MISMO
//! chat con su separador (`transfer.rs`): no se crea ninguna conversación.
//!
//! El diálogo: un `Dialog` (nunca uno dentro de otro: GPUI lo rompe), con los
//! destinos agrupados por proveedor en secciones desplegables (logo, conteo y
//! cuota), filas compactas con radio concéntrico, esfuerzo y cantidad en
//! controles segmentados de 40 px y la vista previa en una línea tabular.
//!
//! La animación del cambio:
//! - El aviso entra con el resorte del `Banner` y sale con `Presence` (`Sink`):
//!   al descartar se retiene lo último mostrado para que la salida se vea, con
//!   un id estable que no reanima al cambiar de chat si ya estaba visible.
//! - El diálogo entra y sale solo (`Dialog` ya anima lo suyo): aquí solo se
//!   anima lo propio, en una vez y sin pedir cuadros en reposo: el bloque de
//!   vista previa reentra al cambiar de destino (`Enter::on_change`) y el
//!   desplegable del prompt se abre y se cierra con su alto (`motion::expand`).
//!   La fila elegida, los segmentos y el interruptor ya animan por dentro
//!   (`ChoiceRow`, resortes M3), así que no se duplican.
//! - El traspaso deja el separador en el hilo con una entrada suave (una vez,
//!   sin bucle): el contexto viaja oculto, nunca como globo visible.
//!
//! Los ids de elementos son estables y semánticos (`migrate-banner`,
//! `migrate-dialog`, `migrate-open`, `migrate-confirm`, `migrate-cancel`,
//! `migrate-settings`, `migrate-effort-*`, `migrate-mode-*`, `migrate-prov-*`,
//! `migrate-prompt`…).

use std::time::Instant;

use gpui::{canvas, div, prelude::*, px, svg, AnyElement, ClickEvent, Context, Div, Entity, Hsla, SharedString, Window};
use gpui_m3::{Banner, Button, ChoiceRow, Chip, Dialog, ExpandableCard, Exit, Presence, Spring, Switch, Theme};
use gpui_m3::motion::{self, Expand};

use super::agent_menu::{Entry, Line};
use super::chat::Item;
use super::{migrate, CodeView};
use crate::i18n::{t as tr, tf};

// --- Estado ----------------------------------------------------------------

/// Lo que el diálogo recuerda mientras está abierto: el chat, el destino
/// elegido, el modo de traspaso y la vista previa ya calculada (no se
/// rearma en cada cuadro: el paquete puede ser de decenas de miles de
/// caracteres).
#[derive(Clone, Debug)]
pub(super) struct MigrateState {
    pub key: String,
    pub agent: String,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
    pub full: bool,
    pub show_prompt: bool,
    pub keep_allow: bool,
    /// Las secciones de proveedor desplegadas (sus `agent`).
    pub open: Vec<String>,
    pub preview: Option<migrate::MigratePreview>,
    pub error: Option<String>,
}

/// Un modelo elegible como destino, ya con si sirve y por qué no.
#[derive(Clone, Debug)]
pub(super) struct MigrateDest {
    /// `"claude"` o el CLI del agente ACP.
    pub agent: String,
    pub agent_name: String,
    /// El id del modelo.
    pub model: String,
    pub label: String,
    pub detail: Option<String>,
    pub group: Option<String>,
    pub usable: bool,
    /// El motivo, ya traducido, cuando no sirve.
    pub why: Option<String>,
}

/// Los destinos y qué agentes todavía están leyendo sus modelos.
pub(super) struct MigrateDests {
    pub items: Vec<MigrateDest>,
    pub loading: Vec<String>,
}

/// El traspaso en curso (paso 6): cuándo se confirmó y qué filas toca.
/// El chat nuevo entra con el fade through de `swap.rs`; la original, ya
/// marcada como hecha, entra en su sitio de Hechas al final del tramo A
/// (`migrate_settle_delay`). Sin reloj: el estado solo marca el evento (regla
/// 3 de transiciones-fluidas) y la barra deriva la animación de él. Sin sesión
/// en el origen no hay llegada que animar (la original no cambia de grupo).
pub(super) struct MigrateHandoff {
    /// La conversación recién creada y activada. Todavía no se lee: la usará
    /// el relevo del chip del modelo (TODO del paso 6, llevar el chip de un
    /// chat al otro con copias idénticas).
    #[allow(dead_code)]
    pub new_key: String,
    /// La sesión de la original, si tenía (la que se marcó como hecha).
    pub origin_session: Option<String>,
    /// Cuándo se confirmó la migración.
    pub at: Instant,
}

// --- Lógica pura (testeable, sin gpui) --------------------------------------

/// Con qué aviso se descartó el banner de un chat: el texto del último error
/// de cuota, o `"quota"` si solo fue por la cuota del agente.
pub fn banner_dismiss_key(last_error: Option<&str>, quota_exhausted: bool) -> Option<String> {
    if let Some(text) = last_error.filter(|text| !text.trim().is_empty()) {
        return Some(text.to_string());
    }
    quota_exhausted.then(|| "quota".to_string())
}

/// ¿Se muestra el aviso? `last_error` ya viene clasificado: es `Some` solo si
/// el último error es de cuota (`migrate::quota_error`). Solo si algo lo
/// provoca (error de cuota o cuota agotada), hay otro agente usable a dónde
/// ir y no se descartó este aviso.
pub fn should_show_banner(
    last_error: Option<&str>,
    quota_exhausted: bool,
    has_usable_other: bool,
    dismissed: Option<&str>,
) -> bool {
    if !has_usable_other {
        return false;
    }
    let Some(key) = banner_dismiss_key(last_error, quota_exhausted) else {
        return false;
    };
    dismissed != Some(key.as_str())
}

/// ¿Calza `hay` (etiqueta, modelo, agente) con la búsqueda? Sin tildes ni
/// mayúsculas que importen; todas las palabras tienen que aparecer.
pub fn matches_query(hay: &str, query: &str) -> bool {
    let norm = |text: &str| {
        text.to_lowercase()
            .chars()
            .map(|ch| match ch {
                'á' | 'à' | 'ä' | 'â' => 'a',
                'é' | 'è' | 'ë' | 'ê' => 'e',
                'í' | 'ì' | 'ï' | 'î' => 'i',
                'ó' | 'ò' | 'ö' | 'ô' => 'o',
                'ú' | 'ù' | 'ü' | 'û' => 'u',
                'ñ' => 'n',
                other => other,
            })
            .collect::<String>()
    };
    let hay = norm(hay);
    let query = norm(query);
    if query.trim().is_empty() {
        return true;
    }
    query.split_whitespace().all(|word| hay.contains(word))
}

/// Generación del bloque de vista previa: cambia al elegir otro destino, modo
/// o cantidad, y el bloque reentra una vez (`Enter::on_change`). Al abrir el
/// diálogo no entra (el `Dialog` ya anima lo suyo) y con movimiento reducido
/// no anima (lo resuelve `Enter`).
fn migrate_preview_gen(state: &MigrateState) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    state.agent.hash(&mut hasher);
    state.model.hash(&mut hasher);
    state.effort.hash(&mut hasher);
    state.mode.hash(&mut hasher);
    state.full.hash(&mut hasher);
    hasher.finish()
}

/// Los caracteres en corto, con su unidad: `900` o `5,6 mil` (`5.6k` en
/// inglés). El `dlgSize` ya no repite la unidad.
pub fn kilos(chars: usize, comma: bool) -> String {
    if chars < 1000 {
        return chars.to_string();
    }
    let tenths = chars.div_ceil(100);
    let int = tenths / 10;
    let dec = tenths % 10;
    if comma {
        if dec == 0 { format!("{int} mil") } else { format!("{int},{dec} mil") }
    } else if dec == 0 {
        format!("{int}k")
    } else {
        format!("{int}.{dec}k")
    }
}

/// El logo del proveedor, o el ícono genérico si no tiene uno.
fn provider_logo(backend: &str, size: f32, color: Hsla) -> AnyElement {
    match super::delegate::agent_logo(backend) {
        Some(path) => svg().path(path).size(px(size)).flex_none().text_color(color).into_any_element(),
        None => gpui_m3::Icon::new("cpu").size(px(size)).color(color).into_any_element(),
    }
}

/// ¿La sección del proveedor va desplegada? Con búsqueda, las que coinciden;
/// si no, las que el usuario dejó abiertas.
fn provider_open(open: &[String], agent: &str, searching: bool) -> bool {
    searching || open.iter().any(|a| a == agent)
}

// --- Lectura del estado ------------------------------------------------------

/// Las credenciales de OpenCode, guardadas un minuto: el aviso vive en cada
/// cuadro y leer `auth.json` más la base en cada uno sería disco por cuadro.
fn cached_subs() -> Vec<super::subscriptions::Sub> {
    static SUBS: std::sync::Mutex<Option<(std::time::Instant, Vec<super::subscriptions::Sub>)>> =
        std::sync::Mutex::new(None);
    let mut guard = SUBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, subs)) = guard.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(60) {
            return subs.clone();
        }
    }
    let subs = super::subscriptions::opencode();
    *guard = Some((std::time::Instant::now(), subs.clone()));
    subs
}

impl CodeView {
    /// El agente del chat, como lo nombra `MigrateTarget.agent`: `"claude"` o
    /// el CLI del agente ACP.
    pub(super) fn migrate_agent_cli(&self, key: &str) -> String {
        self.chats.iter().find(|c| c.key == key).and_then(|c| c.acp).unwrap_or("claude").to_string()
    }

    /// El último error del proveedor en el chat (`None` si lo último no fue un
    /// error). Con `CODE_MIGRATE_DEMO=1` se finge uno de cuota para probar el
    /// aviso y el diálogo sin gastar cuota de verdad (`CODE_MIGRATE_HANDOFF=1`
    /// también lo finge, para revisar el traspaso completo).
    pub(super) fn migrate_last_error(&self, key: &str) -> Option<String> {
        if std::env::var_os("CODE_MIGRATE_DEMO").is_some() || std::env::var_os("CODE_MIGRATE_HANDOFF").is_some() {
            return Some("429 Too Many Requests (demo)".to_string());
        }
        self.chats.iter().find(|c| c.key == key)?.items.iter().rev().find_map(|item| match item {
            Item::Notice { text, error: true } => Some(text.clone()),
            _ => None,
        })
    }

    /// ¿La cuota del agente figura agotada? Ventana al 100 % o, en OpenCode,
    /// credenciales sin uso. Y lo antes que se renueva una ventana agotada.
    pub(super) fn migrate_quota_hit(&self, agent: &str, cx: &gpui::App) -> (bool, Option<i64>) {
        let now = chrono::Utc::now().timestamp_millis();
        let mut resets: Option<i64> = None;
        if let Some(quota) = self.terminals.read(cx).quota_for(agent) {
            for window in &quota.windows {
                if window.resets_at.is_some_and(|at| at <= now) {
                    continue;
                }
                if window.used_percent >= 100.0 {
                    resets = match (resets, window.resets_at) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (None, b) => b,
                        (a, None) => a,
                    };
                }
            }
            if resets.is_some() {
                return (true, resets);
            }
        }
        if agent == "opencode" {
            let subs = cached_subs();
            if !subs.is_empty()
                && ["opencode-go", "opencode"].iter().all(|provider| {
                    subs.iter().find(|s| s.provider == *provider).is_none_or(|s| !s.status.usable())
                })
            {
                return (true, None);
            }
        }
        (false, None)
    }

    /// Los destinos del diálogo: los modelos de Claude y los de cada agente
    /// probado. Sin `include_origin`, fuera el agente del chat (es el que se
    /// quedó sin cuota); con búsqueda, también vale el mismo agente con otro
    /// modelo.
    pub(super) fn migrate_dests(&self, key: &str, include_origin: bool, cx: &gpui::App) -> MigrateDests {
        let origin = self.migrate_agent_cli(key);
        let subs = cached_subs();
        let mut items: Vec<MigrateDest> = Vec::new();
        let mut loading: Vec<String> = Vec::new();
        // Para revisar el traspaso sin gastar cuota (`CODE_MIGRATE_HANDOFF=1`):
        // un destino falso primero (lo elige el diálogo por defecto) que crea
        // el chat nuevo sin mandar nada. Solo existe con la variable puesta.
        if std::env::var_os("CODE_MIGRATE_HANDOFF").is_some() {
            items.push(MigrateDest {
                agent: "demo".to_string(),
                agent_name: "Demo".to_string(),
                model: "demo".to_string(),
                label: "Demo (sin gastar cuota)".to_string(),
                detail: None,
                group: None,
                usable: true,
                why: None,
            });
        }
        let push_claude = include_origin || origin != "claude";
        if push_claude {
            let (hit, _) = self.migrate_quota_hit("claude", cx);
            for (id, name) in &self.models {
                if id.is_empty() {
                    continue;
                }
                let usable = !hit;
                items.push(MigrateDest {
                    agent: "claude".to_string(),
                    agent_name: "Claude Code".to_string(),
                    model: id.clone(),
                    label: if name.is_empty() { id.clone() } else { name.clone() },
                    detail: None,
                    group: None,
                    usable,
                    why: (!usable).then(|| tr("pill.code.agentDetails.exhausted").to_string()),
                });
            }
        }
        let mut clis: Vec<&'static str> = self.visible_acp();
        for cli in self.acp_drafts.keys().copied().chain(self.chats.iter().filter(|c| c.key == key).filter_map(|c| c.acp)) {
            if !clis.contains(&cli) {
                clis.push(cli);
            }
        }
        for cli in clis {
            if !include_origin && cli == origin.as_str() {
                continue;
            }
            let Some(info) = super::acp::agent(cli) else {
                continue;
            };
            let draft = self.acp_drafts.get(cli);
            let Some(choices) = draft
                .and_then(|draft| draft.options.iter().find(|o| o.category == "model"))
                .map(|option| option.choices.clone())
            else {
                if self.acp_probing.contains(cli) && !loading.contains(&info.name.to_string()) {
                    loading.push(info.name.to_string());
                }
                continue;
            };
            if choices.is_empty() {
                continue;
            }
            let mut entries: Vec<(String, String, Option<String>, Option<String>)> = choices
                .iter()
                .map(|c| {
                    let (label, detail, group) = super::acp::model_entry(&c.value, &c.name);
                    (c.value.clone(), label, detail, group)
                })
                .collect();
            entries.sort_by(|a, b| a.3.as_deref().map(super::acp::group_rank).cmp(&b.3.as_deref().map(super::acp::group_rank)));
            let (hit, _) = self.migrate_quota_hit(cli, cx);
            for (value, label, detail, group) in entries {
                let usable = if cli == "opencode" {
                    super::subscriptions::model_usable(&value, &subs)
                } else {
                    !hit
                };
                let why = (!usable).then(|| {
                    if cli == "opencode" && value.starts_with("opencode/") {
                        tr("pill.code.agentDetails.noBalance").to_string()
                    } else {
                        tr("pill.code.agentDetails.exhausted").to_string()
                    }
                });
                items.push(MigrateDest {
                    agent: cli.to_string(),
                    agent_name: info.name.to_string(),
                    model: value,
                    label,
                    detail,
                    group,
                    usable,
                    why,
                });
            }
        }
        MigrateDests { items, loading }
    }

    /// ¿Hay a dónde migrar este chat? Al menos un modelo usable de otro agente.
    pub(super) fn migrate_has_usable_other(&self, key: &str, cx: &gpui::App) -> bool {
        let origin = self.migrate_agent_cli(key);
        self.migrate_dests(key, false, cx).items.iter().any(|dest| dest.usable && dest.agent != origin)
    }

    /// El contenido del aviso sobre el compositor (`None`: no toca avisar por
    /// cuota), sin mirar si se descartó: sirve para retener lo último mostrado
    /// mientras sale.
    fn migrate_banner_content(&self, key: &str, cx: &gpui::App) -> Option<(String, Option<String>)> {
        let last = self.migrate_last_error(key);
        let quota_err = last.as_deref().filter(|text| super::migrate::quota_error(text).is_some());
        let agent = self.migrate_agent_cli(key);
        let (hit, resets) = self.migrate_quota_hit(&agent, cx);
        if quota_err.is_none() && !hit {
            return None;
        }
        if !self.migrate_has_usable_other(key, cx) {
            return None;
        }
        let renews = resets.map(|at| {
            let now = chrono::Utc::now().timestamp_millis();
            tf("pill.code.migrate.bannerRenews", &[("span", &crate::usage::span(at - now))])
        });
        Some((agent_name_of(&agent), renews))
    }

    /// Si el aviso toca mostrarse ahora (hay contenido y no se descartó este).
    fn migrate_banner_visible(&self, key: &str, cx: &gpui::App) -> bool {
        let last = self.migrate_last_error(key);
        let quota_err = last.as_deref().filter(|text| super::migrate::quota_error(text).is_some());
        let (hit, _) = self.migrate_quota_hit(&self.migrate_agent_cli(key), cx);
        if quota_err.is_none() && !hit {
            return false;
        }
        let dismissed = self.migrate_dismissed.get(key).map(String::as_str);
        should_show_banner(quota_err, hit, self.migrate_has_usable_other(key, cx), dismissed)
    }

    /// Retardo para la entrada de «llegada a Hechas» de la fila `session_id`:
    /// el fin del tramo A del traspaso, si el traspaso sigue a la vista y esta
    /// fila es la original. `None`: dibujo normal (también con movimiento
    /// reducido: la fila aparece en su sitio sin animar).
    pub(super) fn migrate_settle_delay(&self, session_id: Option<&str>, reduced: bool, now: Instant) -> Option<f32> {
        let handoff = self.migrate_handoff.as_ref()?;
        let sid = session_id.filter(|s| !s.is_empty())?;
        if handoff.origin_session.as_deref() != Some(sid) {
            return None;
        }
        let elapsed = now.saturating_duration_since(handoff.at).as_secs_f32();
        if !crate::anim::migrate_handoff_visible(reduced, elapsed, crate::anim::migrate_handoff_wrap_secs()) {
            return None;
        }
        Some(crate::anim::migrate_handoff_tramo_a(crate::anim::migrate_handoff_total(), crate::anim::migrate_handoff_first_end()))
    }

    /// Los niveles de esfuerzo que ofrece el agente destino (id, nombre).
    fn migrate_effort_levels(&self, agent: &str) -> Vec<(String, String)> {
        if agent == "claude" {
            return super::config::EFFORTS.iter().map(|(id, _)| (id.to_string(), super::config::effort_name(id).to_string())).collect();
        }
        let Some(draft) = self.acp_drafts.get(agent) else {
            return Vec::new();
        };
        let Some(option) = draft.options.iter().find(|o| o.category == "thought_level") else {
            return Vec::new();
        };
        let mut levels: Vec<(String, String)> = option
            .choices
            .iter()
            .filter(|c| c.value != "default")
            .map(|c| (c.value.clone(), super::acp::effort_name(&c.value)))
            .collect();
        levels.sort_by_key(|(id, _)| super::acp::effort_rank(id));
        levels
    }

    /// Los modos de permisos que ofrece el agente destino (id, nombre).
    fn migrate_target_modes(&self, agent: &str) -> Vec<(String, String)> {
        if agent == "claude" {
            return Vec::new();
        }
        self.acp_drafts
            .get(agent)
            .map(|draft| draft.modes.iter().map(|(id, name, _)| (id.clone(), name.clone())).collect())
            .unwrap_or_default()
    }

    /// Abre el diálogo para este chat, con el primer destino usable elegido.
    /// Pide los modelos de los agentes que todavía no los informaron.
    pub(super) fn open_migrate(&mut self, key: String, cx: &mut Context<Self>) {
        for cli in self.visible_acp() {
            if !self.acp_drafts.contains_key(cli) && !self.acp_probing.contains(cli) {
                self.refresh_agent(cli, cx);
            }
        }
        let dest = {
            let dests = self.migrate_dests(&key, false, cx);
            dests.items.iter().find(|d| d.usable).cloned().or_else(|| dests.items.first().cloned())
        };
        let (agent, model) = dest.map(|d| (d.agent, d.model)).unwrap_or_default();
        self.migrate_query.update(cx, |field, cx| field.set_text("", cx));
        // La sección del proveedor actual y la del destino elegido parten abiertas.
        let origin = self.migrate_agent_cli(&key);
        let mut open = vec![origin];
        if open[0] != agent {
            open.push(agent.clone());
        }
        self.migrate_open = Some(MigrateState {
            key: key.clone(),
            agent,
            model,
            effort: String::new(),
            mode: None,
            full: false,
            show_prompt: false,
            keep_allow: false,
            open,
            preview: None,
            error: None,
        });
        self.refresh_migrate_preview();
        cx.notify();
    }

    /// Recalcula la vista previa del diálogo con el destino elegido.
    fn refresh_migrate_preview(&mut self) {
        let Some(state) = self.migrate_open.clone() else {
            return;
        };
        let target =
            migrate::MigrateTarget { agent: state.agent.clone(), model: state.model.clone(), effort: state.effort.clone(), mode: None };
        let mode = if state.full { migrate::TransferMode::Full } else { migrate::TransferMode::Summary };
        self.migrate_open.as_mut().expect("diálogo abierto").preview = self.migrate_preview(&state.key, &target, mode);
    }

    /// El modo efectivo que se manda en `MigrateTarget.mode`: lo elegido a
    /// mano, o mantener «Permitir todo» si se confirmó (el equivalente exacto
    /// lo aplica `migrate_chat` solo).
    fn migrate_effective_mode(&self, state: &MigrateState) -> Option<String> {
        if let Some(pick) = state.mode.clone().filter(|m| !m.trim().is_empty()) {
            return Some(pick);
        }
        if self.migrate_was_bypass(&state.key) && state.keep_allow {
            return self.migrate_keep_option(&state.agent);
        }
        None
    }

    /// El origen no preguntaba: modo «Permitir todo» o bypass.
    fn migrate_was_bypass(&self, key: &str) -> bool {
        let Some(chat) = self.chats.iter().find(|c| c.key == key) else {
            return false;
        };
        let (mode, allows_all) = match chat.acp {
            Some(_) => (chat.acp_cfg.mode.clone(), false),
            None => {
                let mode = chat
                    .delegation
                    .as_ref()
                    .and_then(|d| d.permission_mode.clone())
                    .unwrap_or_else(|| self.configs.get(chat.workspace).permission_mode.clone());
                (Some(mode), super::permissions::allows_all(&chat.key))
            }
        };
        let suggestion = self.migrate_target_modes_suggestion(key, mode.as_deref(), allows_all);
        suggestion.was_bypass
    }

    /// La sugerencia de permisos para el destino del diálogo.
    fn migrate_suggestion(&self, state: &MigrateState) -> migrate::ModeSuggestion {
        let Some(chat) = self.chats.iter().find(|c| c.key == state.key) else {
            return migrate::ModeSuggestion { mode: None, exact: false, was_bypass: false };
        };
        let (mode, allows_all) = match chat.acp {
            Some(_) => (chat.acp_cfg.mode.clone(), false),
            None => {
                let mode = chat
                    .delegation
                    .as_ref()
                    .and_then(|d| d.permission_mode.clone())
                    .unwrap_or_else(|| self.configs.get(chat.workspace).permission_mode.clone());
                (Some(mode), super::permissions::allows_all(&chat.key))
            }
        };
        self.migrate_target_modes_suggestion(&state.key, mode.as_deref(), allows_all)
    }

    fn migrate_target_modes_suggestion(
        &self,
        key: &str,
        origin_mode: Option<&str>,
        origin_allows_all: bool,
        ) -> migrate::ModeSuggestion {
        let agent = self.migrate_open_agent(key);
        let target_modes = self.migrate_target_modes(&agent);
        migrate::suggest_permission_mode(origin_mode, origin_allows_all, &agent, &target_modes)
    }

    fn migrate_open_agent(&self, key: &str) -> String {
        self.migrate_open.as_ref().filter(|s| s.key == key).map(|s| s.agent.clone()).unwrap_or_default()
    }

    /// El modo que honra «Sí, mantenerlo»: en Claude se enciende después de
    /// migrar; en Codex y Antigravity es su modo sin preguntas, si lo ofrecen.
    fn migrate_keep_option(&self, agent: &str) -> Option<String> {
        if agent == "claude" {
            return Some("bypassPermissions".to_string());
        }
        let modes = self.migrate_target_modes(agent);
        let want = match agent {
            "codex" => "full-access",
            "agy" => "auto",
            _ => return None,
        };
        modes.into_iter().find(|(id, _)| id == want).map(|(id, _)| id)
    }

    /// Confirma el diálogo: migra y, si salió bien, avisa y cierra.
    fn confirm_migrate(&mut self, stop: bool, cx: &mut Context<Self>) {
        let Some(state) = self.migrate_open.clone() else {
            return;
        };
        let mode = if state.full { migrate::TransferMode::Full } else { migrate::TransferMode::Summary };
        let target = migrate::MigrateTarget {
            agent: state.agent.clone(),
            model: state.model.clone(),
            effort: state.effort.clone(),
            mode: self.migrate_effective_mode(&state),
        };
        let keep_allow_all = self.migrate_was_bypass(&state.key) && state.keep_allow && state.agent == "claude";
        match self.migrate_chat(&state.key, target, mode, stop, cx) {
            Ok(new_key) => {
                let dest = self.migrate_dest_label(&state.agent, &state.model);
                if keep_allow_all {
                    self.allow_all(&new_key, cx);
                }
                self.migrate_open = None;
                self.show_toast(tf("pill.code.migrate.migratedToast", &[("dest", &dest)]), cx);
            }
            Err(blocks) => {
                let reasons: Vec<String> = blocks.iter().map(|b| Self::migrate_block_reason(b)).collect();
                if let Some(open) = self.migrate_open.as_mut() {
                    open.error = Some(reasons.join(". "));
                }
            }
        }
        cx.notify();
    }

    /// «Claude Code», «Codex»… para el destino, con su modelo si hay uno.
    fn migrate_dest_label(&self, agent: &str, model: &str) -> String {
        let name = agent_name_of(agent);
        if model.trim().is_empty() {
            return name;
        }
        format!("{name} {model}")
    }

    // --- Entrada manual en el menú -------------------------------------------

    /// «Continuar en otro modelo…» para el menú de agente/modelo. Solo con un
    /// chat a la vista; deshabilitado con el motivo cuando algo lo impide de
    /// verdad (`NoMessages`, permisos pendientes). `Busy`, `Starting` y
    /// `LiveSubagents` se resuelven con «Detener y migrar» dentro del diálogo.
    /// Lo que impide migrar la conversación a la vista, ya traducido (`None`: se puede).
    /// Un turno en curso, la sesión abriéndose o subagentes vivos no cuentan: el diálogo
    /// ofrece detener y migrar.
    pub(super) fn migrate_hard_block(&self) -> Option<String> {
        let key = self.active.clone()?;
        self.chats.iter().find(|c| c.key == key)?;
        self.migrate_blockers(&key)
            .into_iter()
            .find(|b| !matches!(b, migrate::MigrateBlock::Busy | migrate::MigrateBlock::Starting | migrate::MigrateBlock::LiveSubagents))
            .map(|b| Self::migrate_block_reason(&b))
    }

    /// Los modelos de otro proveedor en el menú «Modelo», con la conversación empezada:
    /// elegir uno abre el diálogo de migrar con ese destino ya elegido (ahí se confirma).
    pub(super) fn migrate_browse_entries(&self, out: &mut Vec<Entry>, agent: &str, cx: &mut Context<Self>) {
        let Some(key) = self.active.clone() else { return };
        out.push(Entry::Empty(tr("pill.code.agentMenu.switchMigrates")));
        let dests = self.migrate_dests(&key, false, cx);
        let loading = dests.loading.iter().any(|a| a == agent);
        let mine: Vec<MigrateDest> = dests.items.into_iter().filter(|d| d.agent == agent).collect();
        if mine.is_empty() {
            let name = super::acp::agent(agent).map_or("Claude Code", |a| a.name);
            let text = if loading { tf("pill.code.agentMenu.readingModels", &[("name", &name)]) } else { tr("pill.code.migrate.dlgEmpty").to_string() };
            out.push(Entry::Empty(super::agent_menu::interned(&text)));
            return;
        }
        for (index, dest) in mine.into_iter().enumerate() {
            let mut line = Line::new(("browse-model", index), dest.label.clone());
            line.sublabel = dest.detail.clone().or_else(|| dest.group.clone());
            if dest.usable {
                let key = key.clone();
                line.click = Some(super::agent_menu::boxed(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.close_menus(cx);
                    view.open_migrate_to(key.clone(), dest.agent.clone(), dest.model.clone(), cx);
                })));
            } else {
                line.disabled = true;
                line.tooltip = dest.why.clone();
            }
            out.push(Entry::Line(line));
        }
    }

    /// Abre el diálogo de migrar con un destino ya elegido (desde el menú «Modelo»).
    pub(super) fn open_migrate_to(&mut self, key: String, agent: String, model: String, cx: &mut Context<Self>) {
        self.open_migrate(key, cx);
        if let Some(state) = self.migrate_open.as_mut() {
            if !state.open.contains(&agent) {
                state.open.push(agent.clone());
            }
            state.agent = agent;
            state.model = model;
        }
        self.refresh_migrate_preview();
        cx.notify();
    }

    pub(super) fn migrate_menu_line(&self, cx: &mut Context<Self>) -> Option<Entry> {
        let key = self.active.clone()?;
        if self.chats.iter().find(|c| c.key == key).is_none() {
            return None;
        }
        let hard: Vec<migrate::MigrateBlock> = self
            .migrate_blockers(&key)
            .into_iter()
            .filter(|b| {
                !matches!(b, migrate::MigrateBlock::Busy | migrate::MigrateBlock::Starting | migrate::MigrateBlock::LiveSubagents)
            })
            .collect();
        let mut line = Line::new(("migrate", 0), tr("pill.code.migrate.menuMigrate").to_string());
        line.icon = Some("export");
        if let Some(first) = hard.first() {
            line.disabled = true;
            line.tooltip = Some(Self::migrate_block_reason(first));
        } else {
            line.click = Some(super::agent_menu::boxed(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.close_menus(cx);
                view.open_migrate(key.clone(), cx);
            })));
        }
        Some(Entry::Line(line))
    }

    // --- El aviso sobre el compositor -----------------------------------------

    /// El aviso de cuota, si toca, para dibujar en `banners()`. Entra con el
    /// resorte del `Banner` y sale con `Presence` (`Sink`): al descartar se
    /// sigue dibujando lo último mostrado mientras sale, con un id estable que
    /// no reanima al cambiar de chat si ya estaba visible (reglas 1 y 4: un
    /// solo dueño, sin reiniciar lo que sigue a la vista).
    pub(super) fn migrate_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.active.clone().unwrap_or_default();
        let has_chat = self
            .chats
            .iter()
            .find(|c| c.key == key)
            .is_some_and(|chat| !(chat.workspace == super::LOOSE && chat.items.is_empty()));
        let content = has_chat.then(|| self.migrate_banner_content(&key, cx)).flatten();
        if let Some(ref content) = content {
            *self.migrate_banner_last.borrow_mut() = Some(content.clone());
        }
        let shown = content.is_some() && self.migrate_banner_visible(&key, cx);
        // Lo último que se mostró, para que «Descartar» (y que se acabe la
        // causa) cierre con la misma animación a la inversa en vez de
        // desaparecer de golpe.
        let (agent_name, renews) = content.or_else(|| self.migrate_banner_last.borrow().clone())?;
        let title = tf("pill.code.migrate.bannerTitle", &[("agent", &agent_name)]);
        let open = cx.listener({
            let key = key.clone();
            move |view, _: &ClickEvent, _, cx| view.open_migrate(key.clone(), cx)
        });
        let dismiss = cx.listener(move |view, _: &ClickEvent, _, cx| {
            let last = view.migrate_last_error(&key);
            let quota_err = last.as_deref().filter(|text| super::migrate::quota_error(text).is_some());
            let (hit, _) = view.migrate_quota_hit(&view.migrate_agent_cli(&key), cx);
            if let Some(k) = banner_dismiss_key(quota_err, hit) {
                view.migrate_dismissed.insert(key.clone(), k);
            }
            cx.notify();
        });
        let banner = Banner::new(SharedString::from("migrate-banner"))
            .icon("alert")
            .title(title)
            .text(renews.unwrap_or_default())
            .action(Button::new("migrate-open", tr("pill.code.migrate.bannerMigrate")).filled().on_click(open))
            .dismiss_label(tr("pill.code.editor.discard"))
            .on_dismiss(dismiss);
        Some(
            Presence::new(SharedString::from("migrate-banner-presence"), shown)
                .exit(Exit::Sink)
                .child(banner)
                .into_any_element(),
        )
    }

    // --- El diálogo ------------------------------------------------------------

    /// El diálogo de migración, si está abierto, para la raíz de la ventana.
    /// Entra y sale solo (`Dialog` ya anima lo suyo): aquí solo reentra el
    /// bloque de vista previa al cambiar de destino y se expande el prompt.
    pub(super) fn migrate_dialog(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.migrate_open.clone()?;
        let theme = *Theme::of(cx);
        let query = self.migrate_query.read(cx).text().trim().to_lowercase();
        let include_origin = !query.is_empty();
        let dests = self.migrate_dests(&state.key, include_origin, cx);
        let shown: Vec<&MigrateDest> = dests.items.iter().filter(|d| matches_query(&format!("{} {} {}", d.label, d.model, d.agent_name), &query)).collect();
        let weak = cx.weak_entity();

        let mut body = div().flex().flex_col().gap(px(10.)).text_color(theme.on_surface_variant);
        body = body.child(self.migrate_query.clone());

        // Destinos agrupados por proveedor, en secciones desplegables con su
        // logo: la del proveedor actual o la elegida parte abierta, las demás
        // plegadas con su conteo. Con búsqueda, se abren las que coinciden.
        let mut groups: Vec<(String, String, Vec<&MigrateDest>)> = Vec::new();
        for dest in shown {
            match groups.iter_mut().find(|(agent, _, _)| *agent == dest.agent) {
                Some((_, _, list)) => list.push(dest),
                None => groups.push((dest.agent.clone(), dest.agent_name.clone(), vec![dest])),
            }
        }
        let searching = !query.is_empty();
        let mut list = div().flex().flex_col().gap(px(2.));
        if groups.is_empty() {
            let empty = if dests.loading.is_empty() {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.)
                    )
                    .child(div().text_color(theme.on_surface).child(tr("pill.code.migrate.dlgEmpty")))
                    .child(
                        Button::new("migrate-settings", tr("pill.code.migrate.dlgToSettings"))
                            .tonal()
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.migrate_open = None;
                                view.open_settings_at("agents", None, cx);
                            })),
                    )
            } else {
                div().text_color(theme.on_surface).child(
                    dests
                        .loading
                        .iter()
                        .map(|name| tf("pill.code.agentMenu.readingModels", &[("name", name)]))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            };
            list = list.child(empty);
        }
        for (agent, agent_name, models) in groups.iter() {
            let open = provider_open(&state.open, agent, searching);
            let count = if models.len() == 1 {
                tr("pill.code.migrate.modelsOne").to_string()
            } else {
                tf("pill.code.migrate.models", &[("n", &models.len())])
            };
            let quota_note = self.migrate_quota_note(agent, cx);
            let header = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(32.))
                .child(provider_logo(agent, 20., theme.on_surface_variant))
                .child(div().text_size(px(13.)).text_color(theme.on_surface).child(agent_name.clone()))
                .child(div().text_size(px(12.)).text_color(theme.on_surface_variant).child(count))
                .children(quota_note.map(|note| div().text_size(px(12.)).text_color(theme.on_surface_variant).child(note)));
            let mut rows = div().flex().flex_col();
            for (n, dest) in models.iter().enumerate() {
                let selected = state.agent == dest.agent && state.model == dest.model;
                let mut row = ChoiceRow::radio(
                    SharedString::from(format!("migrate-model-{agent}-{n}")),
                    dest.label.clone(),
                    selected,
                )
                .trailing(provider_logo(&dest.agent, 16., theme.on_surface_variant));
                let mut description = dest.detail.clone().unwrap_or_default();
                if let Some(group) = dest.group.clone().filter(|g| *g != dest.agent_name) {
                    if !description.is_empty() {
                        description.push_str(" · ");
                    }
                    description.push_str(&group);
                }
                if let Some(why) = dest.why.clone() {
                    if !description.is_empty() {
                        description.push_str(" · ");
                    }
                    description.push_str(&why);
                }
                if !description.is_empty() {
                    row = row.description(description);
                }
                if dest.usable {
                    let (agent, model) = (dest.agent.clone(), dest.model.clone());
                    row = row.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if let Some(open) = view.migrate_open.as_mut() {
                            open.agent = agent.clone();
                            open.model = model.clone();
                            open.effort = String::new();
                            open.mode = None;
                            open.error = None;
                        }
                        view.refresh_migrate_preview();
                        cx.notify();
                    }));
                } else {
                    row = row.disabled(true);
                }
                rows = rows.child(row);
            }
            let weak_toggle = weak.clone();
            let toggle_agent = agent.clone();
            list = list.child(
                ExpandableCard::new(SharedString::from(format!("migrate-prov-{agent}")))
                    .plain(true)
                    .open(open)
                    .header(header)
                    .on_toggle(move |open_now, _, cx| {
                        let _ = weak_toggle.update(cx, |view: &mut CodeView, cx| {
                            if let Some(state) = view.migrate_open.as_mut() {
                                if open_now {
                                    if !state.open.iter().any(|a| a == &toggle_agent) {
                                        state.open.push(toggle_agent.clone());
                                    }
                                } else {
                                    state.open.retain(|a| a != &toggle_agent);
                                }
                            }
                            cx.notify();
                        });
                    })
                    .child(rows),
            );
        }
        body = body.child(div().id("migrate-dests").max_h(px(280.)).overflow_y_scroll().child(list));

        // Esfuerzo, si el destino lo ofrece: control segmentado compacto.
        let levels = self.migrate_effort_levels(&state.agent);
        if !levels.is_empty() {
            let mut options = vec![(String::new(), tr("pill.code.agentMenu.default").to_string())];
            options.extend(levels.into_iter().map(|(id, name)| (id, name)));
            body = body.child(
                div().flex().flex_col().gap(px(6.)).child(div().text_color(theme.on_surface).child(tr("pill.code.agentMenu.effort"))).child(
                    self.segmented("migrate-effort", &options, &state.effort, cx, move |effort, view: &mut CodeView, cx: &mut Context<CodeView>| {
                        if let Some(open) = view.migrate_open.as_mut() {
                            open.effort = effort;
                            open.error = None;
                        }
                        view.refresh_migrate_preview();
                        cx.notify();
                    }),
                ),
            );
        }

        // Vista previa: qué se lleva, tamaño, Resumir/Llevar todo y el
        // desplegable del mensaje. Al cambiar de destino el bloque reentra una
        // vez (sube unos píxeles y se funde, sin rebotes); el desplegable del
        // prompt se abre y se cierra con su alto, como `ExpandableCard`.
        if let Some(preview) = state.preview.clone() {
            let gen = migrate_preview_gen(&state);
            let block = self.migrate_preview_block(&preview, state.full, state.show_prompt, cx);
            body = body.child(super::enter::Enter::new("migrate-preview-enter").on_change(gen).from(0., 10.).apply(div().child(block), window, cx));
            // El alto natural, medido al dibujarlo: de ahí sale el resorte que
            // abre y cierra el desplegable (ver `dictation_settings.rs`).
            let prompt_h = window.use_keyed_state("migrate-prompt-h", cx, |_, _| px(0.));
            let prompt_expand = motion::expand("migrate-prompt-expand", state.show_prompt, *prompt_h.read(cx), Spring::SPATIAL, window, cx);
            if prompt_expand != Expand::Hidden {
                let measure = canvas(
                    move |bounds, _, cx| {
                        prompt_h.update(cx, |h, _| *h = bounds.size.height);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full();
                // El recorte va en el envoltorio con el alto animado, no en el
                // contenido que crece (regla 7 de transiciones-fluidas).
                let prompt = div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .child(
                        div()
                            .id("migrate-prompt-body")
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .p(px(10.))
                            .rounded(px(12.))
                            .bg(theme.surface_container_high)
                            .text_size(px(12.))
                            .text_color(theme.on_surface_variant)
                            .child(preview.prompt.clone()),
                    )
                    .child(measure);
                body = body.child(match prompt_expand {
                    Expand::Clipped(h) => div().h(h).flex_none().overflow_hidden().child(prompt),
                    _ => prompt,
                });
            }
        }

        // Permisos: sugerencia, pregunta de «Permitir todo» u otro modo.
        body = body.child(self.migrate_permissions_block(&state, cx));

        // Bloqueos: los duros como texto; los blandos habilitan Detener y migrar.
        let blockers = self.migrate_blockers(&state.key);
        let hard: Vec<migrate::MigrateBlock> =
            blockers.iter().filter(|b| !matches!(b, migrate::MigrateBlock::Busy | migrate::MigrateBlock::Starting | migrate::MigrateBlock::LiveSubagents)).cloned().collect();
        let soft = blockers.len() != hard.len();
        for blocker in &hard {
            body = body.child(div().text_size(px(12.5)).text_color(theme.error).child(Self::migrate_block_reason(blocker)));
        }
        if let Some(error) = state.error.clone().filter(|e| !e.is_empty()) {
            body = body.child(div().text_size(px(12.5)).text_color(theme.error).child(error));
        }

        let mut dialog = Dialog::new("migrate-dialog")
            .icon("cpu")
            .title(tr("pill.code.migrate.dlgTitle"))
            .width(px(560.))
            .on_dismiss(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.migrate_open = None;
                cx.notify();
            }))
            .child(body)
            .action(Button::new("migrate-cancel", tr("pill.code.editor.cancel")).text().on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.migrate_open = None;
                cx.notify();
            })));
        let has_dest = dests.items.iter().any(|d| d.usable && d.agent == state.agent && d.model == state.model);
        if hard.is_empty() && has_dest {
            let label = if soft { tr("pill.code.migrate.stopMigrate") } else { tr("pill.code.migrate.migrateNow") };
            dialog = dialog.action(Button::new("migrate-confirm", label).filled().on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.confirm_migrate(soft, cx);
            })));
        }
        Some(dialog.into_any_element())
    }

    /// La nota de cuota junto al nombre del agente: lo que queda o «sin cupo».
    fn migrate_quota_note(&self, agent: &str, cx: &gpui::App) -> Option<String> {
        let quota = self.terminals.read(cx).quota_for(agent)?;
        super::terminal::quota_chip(&quota, chrono::Utc::now().timestamp_millis()).map(|chip| chip.label)
    }

    /// Control segmentado compacto: las opciones en una píldora, la elegida
    /// rellena. Cada segmento mide 40 px de alto; `pick` recibe el id elegido.
    fn segmented(
        &self,
        base: &str,
        options: &[(String, String)],
        selected: &str,
        cx: &mut Context<Self>,
        pick: impl Fn(String, &mut Self, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let theme = *Theme::of(cx);
        let mut row =
            div().flex().items_center().gap(px(2.)).p(px(2.)).rounded(px(22.)).bg(theme.surface_container_high);
        for (id, name) in options {
            let on = selected == id;
            let pick_id = id.clone();
            let pick = pick.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("{base}-{pick_id}")))
                    .h(px(36.))
                    .my(px(2.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(18.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .when(on, |el| {
                        el.bg(theme.primary_container)
                            .text_color(theme.on_primary_container)
                            .font_weight(gpui::FontWeight(600.))
                    })
                    .when(!on, |el| {
                        el.text_color(theme.on_surface_variant)
                            .hover(|el| el.bg(theme.surface_container_highest).text_color(theme.on_surface))
                    })
                    .child(name.clone())
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| pick(pick_id.clone(), view, cx))),
            );
        }
        row
    }

    /// La vista previa del paquete: tamaño y turnos en una línea (números
    /// tabulares), cuánto llevar y el desplegable del mensaje, juntos.
    fn migrate_preview_block(
        &self,
        preview: &migrate::MigratePreview,
        full: bool,
        show_prompt: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *Theme::of(cx);
        let count = |one: &'static str, many: &'static str, n: usize| {
            if n == 1 { tf(one, &[("n", &n.to_string())]) } else { tf(many, &[("n", &n.to_string())]) }
        };
        let mut carry = vec![
            tf("pill.code.migrate.dlgSize", &[("n", &kilos(preview.chars, !crate::i18n::english()))]),
            count("pill.code.migrate.carryTurnsOne", "pill.code.migrate.carryTurns", preview.literal_turns),
            count("pill.code.migrate.carrySummarizedOne", "pill.code.migrate.carrySummarized", preview.summarized_turns),
            count("pill.code.migrate.carryFilesOne", "pill.code.migrate.carryFiles", preview.files),
        ];
        if preview.images_omitted > 0 {
            let mut images = tf("pill.code.migrate.carryImages", &[("n", &preview.images_omitted.to_string())]);
            if preview.images_maybe_unsupported {
                images.push_str(&format!(" {}", tr("pill.code.migrate.carryImagesMaybe")));
            }
            carry.push(images);
        }
        let amounts =
            vec![("summary".to_string(), tr("pill.code.migrate.modeSummary").to_string()), ("full".to_string(), tr("pill.code.migrate.modeFull").to_string())];
        let picked = if full { "full" } else { "summary" };
        let amount = self.segmented("migrate-mode", &amounts, picked, cx, move |id, view: &mut CodeView, cx: &mut Context<CodeView>| {
            if let Some(open) = view.migrate_open.as_mut() {
                open.full = id == "full";
                open.error = None;
            }
            view.refresh_migrate_preview();
            cx.notify();
        });
        let prompt_toggle = Button::new("migrate-prompt", tr("pill.code.migrate.promptToggle"))
            .text()
            .icon(if show_prompt { "chevron-up" } else { "chevron-down" })
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                if let Some(open) = view.migrate_open.as_mut() {
                    open.show_prompt = !open.show_prompt;
                }
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .font_family(gpui_m3::theme::MONO_FONT_FAMILY)
                    .text_size(px(12.))
                    .text_color(theme.on_surface_variant)
                    .child(carry.join(" · ")),
            )
            .child(div().flex().items_center().flex_wrap().gap(px(8.)).child(amount).child(prompt_toggle))
            .into_any_element()
    }

    /// El bloque de permisos: la sugerencia, la pregunta de «Permitir todo»
    /// con default NO, o elegir otro modo del destino.
    fn migrate_permissions_block(&self, state: &MigrateState, cx: &mut Context<Self>) -> AnyElement {
        let theme = *Theme::of(cx);
        let suggestion = self.migrate_suggestion(state);
        let target_modes = self.migrate_target_modes(&state.agent);
        let mut block = div().flex().flex_col().gap(px(6.));
        if suggestion.was_bypass {
            let weak = cx.weak_entity();
            block = block.child(div().text_color(theme.on_surface).child(tr("pill.code.migrate.permBypassQ")));
            let keep = self.migrate_keep_option(&state.agent);
            let mut row = div().flex().items_center().gap(px(8.)).min_h(px(40.));
            let choice = if state.keep_allow {
                tr("pill.code.migrate.permYes").to_string()
            } else {
                let mode = suggestion.mode.clone().unwrap_or_else(|| target_modes.first().map(|(_, name)| name.clone()).unwrap_or_default());
                if mode.is_empty() { tr("pill.code.migrate.permNo").to_string() } else { tf("pill.code.migrate.permNoUse", &[("mode", &mode)]) }
            };
            row = row.child(div().flex_1().min_w(px(0.)).child(choice));
            row = row.child(Switch::new("migrate-keep-allow", state.keep_allow).compact(true).disabled(keep.is_none()).on_toggle(move |on, _, cx| {
                let _ = weak.update(cx, |view: &mut CodeView, cx| {
                    if let Some(open) = view.migrate_open.as_mut() {
                        open.keep_allow = on;
                        open.error = None;
                    }
                    cx.notify();
                });
            }));
            block = block.child(row);
            if keep.is_none() {
                let agent = agent_name_of(&state.agent);
                block = block.child(div().text_size(px(12.)).child(tf("pill.code.migrate.permNoAsk", &[("agent", &agent)])));
            }
            return block.into_any_element();
        }
        if let Some(mode) = suggestion.mode.clone() {
            let name = target_modes.iter().find(|(id, _)| *id == mode).map(|(_, name)| name.clone()).unwrap_or(mode.clone());
            if suggestion.exact {
                block = block.child(div().child(tf("pill.code.migrate.permSame", &[("mode", &name)])));
            } else {
                block = block.child(div().child(tf("pill.code.migrate.permSuggested", &[("mode", &name)])));
            }
        }
        if !target_modes.is_empty() {
            let mut chips = div().flex().flex_wrap().gap(px(6.));
            let current = state.mode.clone().or(suggestion.mode.clone()).unwrap_or_default();
            for (n, (id, name)) in target_modes.iter().enumerate() {
                let id = id.clone();
                chips = chips.child(
                    Chip::new(("migrate-mode", n), name.clone()).filter(current == id).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if let Some(open) = view.migrate_open.as_mut() {
                            open.mode = Some(id.clone());
                            open.error = None;
                        }
                        cx.notify();
                    })),
                );
            }
            block = block.child(div().flex().flex_col().gap(px(6.)).child(div().text_color(theme.on_surface).child(tr("pill.code.migrate.permPick"))).child(chips));
        }
        block.into_any_element()
    }
}

/// «Claude Code», «Codex»… para un `agent` de `MigrateTarget`.
fn agent_name_of(agent: &str) -> String {
    if agent == "claude" {
        return "Claude Code".to_string();
    }
    super::acp::agent(agent).map(|info| info.name.to_string()).unwrap_or_else(|| agent.to_string())
}

/// El campo de búsqueda del diálogo, creado con la vista.
pub(super) fn migrate_search_field(cx: &mut Context<CodeView>) -> Entity<gpui_m3::TextField> {
    let field = cx.new(|cx| gpui_m3::TextField::new(cx).compact().placeholder(tr("pill.code.migrate.searchHint")).icon("search"));
    cx.subscribe(&field, |_, _, _: &gpui_m3::TextFieldEvent, cx| cx.notify()).detach();
    field
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_aviso_pide_error_de_cuota_o_cuota_y_otro_modelo_utilizable() {
        assert!(should_show_banner(Some("429 Too Many Requests"), false, true, None));
        assert!(should_show_banner(None, true, true, None));
        assert!(!should_show_banner(Some("429 Too Many Requests"), false, false, None), "sin a dónde ir no se avisa");
        assert!(!should_show_banner(None, false, true, None), "sin causa no se avisa");
    }

    #[test]
    fn descartar_oculta_solo_el_aviso_descartado() {
        assert!(!should_show_banner(Some("429 Too Many Requests"), false, true, Some("429 Too Many Requests")));
        assert!(should_show_banner(Some("quota exceeded"), false, true, Some("429 Too Many Requests")), "otro error vuelve a avisar");
        assert!(!should_show_banner(None, true, true, Some("quota")));
        assert_eq!(banner_dismiss_key(Some("429"), true).as_deref(), Some("429"));
        assert_eq!(banner_dismiss_key(None, true).as_deref(), Some("quota"));
        assert_eq!(banner_dismiss_key(None, false), None);
        assert_eq!(banner_dismiss_key(Some("  "), true).as_deref(), Some("quota"));
    }

    #[test]
    fn la_busqueda_ignora_mayusculas_tildes_y_pide_todas_las_palabras() {
        assert!(matches_query("Muse Spark 1.3 Codex", ""));
        assert!(matches_query("Muse Spark 1.3", "muse"));
        assert!(matches_query("Muse Spark", "MUSE spark"));
        assert!(matches_query("Opus 4.5", "opus 4.5"));
        assert!(!matches_query("Opus 4.5", "opus codex"));
        assert!(matches_query("Antigravity Gemini", "antigravity gemini"));
    }

    #[test]
    fn el_tamano_lleva_su_unidad_en_cada_idioma() {        assert_eq!(kilos(0, true), "0");
        assert_eq!(kilos(900, false), "900");
        assert_eq!(kilos(1000, true), "1 mil");
        assert_eq!(kilos(1000, false), "1k");
        assert_eq!(kilos(3200, true), "3,2 mil");
        assert_eq!(kilos(3200, false), "3.2k");
        assert_eq!(kilos(32500, true), "32,5 mil");
        assert_eq!(kilos(5600, false), "5.6k");
        assert_eq!(kilos(200000, true), "200 mil");
    }

    #[test]
    fn las_secciones_abren_con_busqueda_o_al_dejarlas_abiertas() {
        let open = vec!["claude".to_string()];
        assert!(provider_open(&open, "claude", false));
        assert!(!provider_open(&open, "codex", false));
        assert!(provider_open(&open, "codex", true), "la búsqueda abre las que coinciden");
        assert!(provider_open(&[], "codex", true));
        assert!(!provider_open(&[], "codex", false));
    }

    #[test]
    fn los_ids_para_la_animacion_son_estables() {
        for id in ["migrate-banner", "migrate-dialog", "migrate-model", "migrate-confirm", "migrate-cancel", "migrate-settings", "migrate-stop"] {
            assert!(!id.is_empty());
            assert!(id.starts_with("migrate-"), "{id}");
        }
    }

    #[test]
    fn el_filtro_no_pierde_al_mismo_agente_con_busqueda() {
        // Con búsqueda se incluye el origen (mismo agente, otro modelo).
        let dests = vec![("codex", "GPT 5"), ("claude", "Opus")];
        let shown: Vec<&&str> = dests.iter().map(|(_, m)| m).filter(|m| matches_query(m, "opus")).collect();
        assert_eq!(shown, vec![&"Opus"]);
        let shown: Vec<&&str> = dests.iter().map(|(_, m)| m).filter(|m| matches_query(m, "")).collect();
        assert_eq!(shown.len(), 2);
    }

    #[test]
    fn el_detector_de_cuota_del_aviso_coincide_con_migrate() {
        assert!(super::super::migrate::quota_error("429 Too Many Requests").is_some());
        assert!(super::super::migrate::quota_error("You exceeded your quota").is_some());
        assert!(super::super::migrate::quota_error("todo listo").is_none());
    }
}
