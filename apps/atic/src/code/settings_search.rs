//! La búsqueda de la Configuración: un índice de los ajustes de todas las pestañas (pestaña,
//! sección, título, descripción y palabras clave) y una función pura que filtra por lo que
//! escribe el usuario. Los atajos salen de la tabla de `shortcuts` con la tecla de ahora, así
//! que se encuentran por descripción, grupo o tecla («ctrl k», «paleta», «mayus»).
//!
//! Se compara sin mayúsculas ni tildes, por palabras: cada palabra de la búsqueda tiene que
//! empezar alguna palabra del ajuste («config» encuentra «configuración»; «k» solo una tecla K).

use std::collections::HashMap;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight};
use gpui_m3::{Icon, ListGroup, SettingRow};

use super::shortcuts::{self, Shortcut};
use super::style::t;
use crate::i18n::{t as tr, tf};
use super::CodeView;

/// Las pestañas de la Configuración, en el orden en que se muestran.
pub const GENERAL_TAB: usize = 0;
pub const AGENTS_TAB: usize = 1;
pub const APPEARANCE_TAB: usize = 2;
pub const SHORTCUTS_TAB: usize = shortcuts::TAB;
pub const PHONE_TAB: usize = 4;
pub const TAB_TITLES: [&str; 5] = [
    "pill.code.settingsSearch.tabGeneral",
    "pill.code.settingsSearch.tabAgents",
    "pill.code.settingsSearch.tabAppearance",
    "pill.code.settingsSearch.tabShortcuts",
    "pill.code.settingsSearch.tabPhone",
];

/// El título de una pestaña en el idioma de ahora.
pub fn tab_title(tab: usize) -> &'static str {
    tr(TAB_TITLES[tab])
}

/// Un ajuste que no es un atajo.
pub struct Setting {
    pub tab: usize,
    /// Las tres, claves de texto (se muestran con `section()`, `title()` y `desc()`).
    pub section: &'static str,
    pub title: &'static str,
    pub desc: &'static str,
    /// Otras palabras con las que el usuario podría buscarlo.
    pub keywords: &'static str,
    /// Solo existe en Formal y Glass (Expressive no lo muestra).
    pub flat_only: bool,
}

impl Setting {
    pub fn section(&self) -> &'static str {
        tr(self.section)
    }
    pub fn title(&self) -> &'static str {
        tr(self.title)
    }
    pub fn desc(&self) -> &'static str {
        tr(self.desc)
    }
}

const fn setting(tab: usize, section: &'static str, title: &'static str, desc: &'static str, keywords: &'static str, flat_only: bool) -> Setting {
    Setting { tab, section, title, desc, keywords, flat_only }
}

/// Los ajustes de las pestañas «Agentes», «General», «Apariencia» y «Teléfono».
pub const SETTINGS: [Setting; 43] = [
    setting(AGENTS_TAB, "pill.code.settingsSearch.claudeCode", "pill.code.settingsSearch.checkUpdate", "pill.code.settingsSearch.checkUpdateDesc", "actualizar update nueva version check latest", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.install", "pill.code.settingsSearch.installedVersion", "pill.code.settingsSearch.installedVersionDesc", "claude code numero number", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.install", "pill.code.settingsSearch.latestVersion", "pill.code.settingsSearch.latestVersionDesc", "actualizacion release newest", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.install", "pill.code.settingsSearch.executable", "pill.code.settingsSearch.executableDesc", "ruta path binario carpeta location folder binary", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.account", "pill.code.settingsSearch.signedIn", "pill.code.settingsSearch.signedInDesc", "correo email login usuario mail sign in account", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.account", "pill.code.settingsSearch.plan", "pill.code.settingsSearch.planDesc", "max pro team enterprise gratis suscripcion free subscription", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.account", "pill.code.settingsSearch.organization", "pill.code.settingsSearch.organizationDesc", "empresa equipo company team org", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsSearch.model", "pill.code.settingsSearch.modelDesc", "opus sonnet haiku model", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsSearch.permissions", "pill.code.settingsSearch.permissionsDesc", "modo aprobar plan automatico mode approve auto ask", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsSearch.effort", "pill.code.settingsSearch.effortDesc", "effort bajo medio alto low medium high", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsSearch.reasoning", "pill.code.settingsSearch.reasoningDesc", "thinking pensar think reasoning", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsSearch.codeMode", "pill.code.settingsSearch.codeModeDesc", "code mode modo codigo código script repl experimental", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.agentMenu.fastMode", "pill.code.actions.descFastMode", "rapido modo corto directo fast mode short direct", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.agentMenu.switchOnFlag", "pill.code.actions.descSwitchOnFlag", "cambiar modelo marcar mensaje flag flagged switch model", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.projectDefaults", "pill.code.settingsM3.chipRemote", "pill.code.usage.rcOffTip", "remote control remoto movil app seguir follow", false),
    setting(GENERAL_TAB, "pill.code.settingsSearch.conversations", "pill.code.settingsSearch.scope", "pill.code.settingsSearch.scopeAllDesc", "alcance todos proyecto proyectos global scope all projects", false),
    setting(GENERAL_TAB, "pill.code.settingsSearch.conversations", "pill.code.settingsSearch.compactIdle", "pill.code.settingsSearch.compactIdleDesc", "compactar compact inactiva inactivas idle cache ahorrar uso usage save beta", false),
    setting(GENERAL_TAB, "pill.code.settingsSearch.conversations", "pill.code.settingsSearch.autoCompact", "pill.code.settingsSearch.autoCompactDesc", "autocompactar compactar contexto limite umbral tokens lleno auto compact context threshold limit", false),
    setting(GENERAL_TAB, "pill.code.settingsSearch.conversations", "pill.code.settingsSearch.followUp", "pill.code.settingsSearch.followUpDesc", "dirigir steer encolar cola queue enviar mensaje turno mientras responde follow up", false),
    setting(APPEARANCE_TAB, "pill.code.settingsSearch.colorMode", "pill.code.settingsSearch.colorMode", "pill.code.settingsSearch.colorModeDesc", "tema claro oscuro dark light sistema theme system", false),
    setting(APPEARANCE_TAB, "pill.code.config.font", "pill.code.config.font", "pill.code.settingsSearch.fontDesc", "letra tipografia fuente chat font typeface", false),
    setting(APPEARANCE_TAB, "pill.code.settingsSearch.chatWidth", "pill.code.settingsSearch.chatWidth", "pill.code.settingsSearch.chatWidthDesc", "ancho completo centrado columna lectura estrecho width full centered column reading narrow", false),
    setting(APPEARANCE_TAB, "pill.code.settingsSearch.accent", "pill.code.settingsSearch.accent", "pill.code.settingsSearch.accentDesc", "color paleta tono espacio palette hue space", false),
    setting(APPEARANCE_TAB, "pill.code.settingsM3.statusChips", "pill.code.settingsM3.statusChips", "pill.code.settingsM3.statusChipsDesc", "fila caja texto chips estado agentes uso rama duracion row box status chips", false),
    setting(AGENTS_TAB, "pill.code.settingsFlat.permissions", "pill.code.settingsM3.bypassByDefault", "pill.code.settingsM3.bypassByDefaultDesc", "bypass permisos sin preguntar autonomo auto default todos agentes permissions skip ask", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.agents", "pill.code.settingsSearch.chatAgents", "pill.code.settingsSearch.chatAgentsDesc", "opencode cursor grok codex antigravity acp ocultar mostrar hide show", false),
    setting(AGENTS_TAB, "pill.code.settingsSearch.agents", "pill.code.settingsSearch.installAgents", "pill.code.settingsSearch.installAgentsDesc", "instalar actualizar update upgrade version cli install", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.notifyTitle", "pill.code.settingsM3.notifyRow", "pill.code.settingsM3.notifyRowDesc", "aviso avisos notificacion sonido terminar termino notification sound done alert", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.chatTitle", "pill.code.settingsM3.sendWith", "pill.code.settingsM3.sendWithDesc", "enviar enter ctrl linea nueva send newline", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.chatTitle", "pill.code.settingsM3.hideOkTools", "pill.code.settingsM3.hideOkToolsDesc", "herramientas esconder ocultar comandos tools hide calls", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.windowTitle", "pill.code.settingsM3.splitPick", "pill.code.settingsM3.splitPickDesc", "vista dividida dividir paneles panel reemplazar enfocado solo grupo split view pane panes replace focused alone group", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.windowTitle", "pill.code.settingsM3.sidebarList", "pill.code.settingsM3.sidebarListDesc", "barra lateral lista carpetas proyectos sidebar list folders", false),
    setting(GENERAL_TAB, "pill.code.settingsM3.windowTitle", "pill.code.settingsM3.statusLine", "pill.code.settingsM3.statusLineDesc", "linea estado status line", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.delegationTitle", "pill.code.settingsM3.orchestratorDecides", "pill.code.settingsM3.orchestratorDecidesDesc", "orquestador decide pregunta permiso subagente orchestrator decides ask permission subagent", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.delegationTitle", "pill.code.settingsM3.subagentLimit", "pill.code.settingsM3.subagentLimitDesc", "limite concurrencia cola subagentes a la vez limit concurrency queue", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.delegationTitle", "pill.code.quota.batchTitle", "pill.code.quota.batchDesc", "tope tanda cuota limite subagentes preguntar batch limit quota ask", false),
    setting(AGENTS_TAB, "pill.code.checks.settingsTitle", "pill.code.checks.gateTitle", "pill.code.checks.gateDesc", "comprobar comprobaciones tests pruebas lint build compilar compuerta verificar checks verify gate", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.chatTitle", "pill.code.settingsM3.modelPrefs.mode", "pill.code.settingsM3.modelPrefs.modeDesc", "subagente subagentes subagent delegado delegate delegacion orquestador orchestrator modelo model modelos", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.delegationTitle", "pill.code.modelSpend.title", "pill.code.modelSpend.desc", "gasto gastar cuota saldo pago gratis permiso modelo modelos cost quota spend paid free", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.delegationTitle", "pill.code.review.autoTitle", "pill.code.review.autoDesc", "revision revisor independiente integrar subagentes review reviewer check merge", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.modelPrefs.title", "pill.code.settingsM3.modelPrefs.byRole", "pill.code.settingsM3.modelPrefs.byRoleDesc", "subagente subagentes tarea tareas rol roles implementation research review design test general", false),
    setting(AGENTS_TAB, "pill.code.settingsM3.modelPrefs.title", "pill.code.settingsM3.modelPrefs.singleRow", "pill.code.settingsM3.modelPrefs.singleDesc", "subagente subagentes unico solo single todo modelo model", false),
    setting(PHONE_TAB, "pill.code.settingsM3.tabPhone", "pill.code.settingsM3.tabPhone", "pill.code.settingsM3.phoneDesc", "telefono celular movil android vincular dispositivo phone mobile pair device", false),
];

/// Un resultado.
#[derive(Clone)]
pub enum Target {
    Setting(&'static Setting),
    /// El atajo con la tecla que vale ahora.
    Shortcut(&'static Shortcut, String),
}

/// Los resultados de una pestaña (o de un grupo de atajos).
pub struct Section {
    pub tab: usize,
    pub title: String,
    pub hits: Vec<Target>,
}

/// Minúsculas y sin tildes: «Mayús» → «mayus».
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// Las palabras de un texto: letras y números, sin tildes ni mayúsculas (`ctrl-k` → `ctrl`, `k`).
pub fn words(text: &str) -> Vec<String> {
    fold(text).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Cada palabra de la búsqueda empieza alguna palabra del texto. Una búsqueda sin palabras no
/// encuentra nada.
pub fn matches(query: &[String], haystack: &[String]) -> bool {
    !query.is_empty() && query.iter().all(|q| haystack.iter().any(|w| w.starts_with(q.as_str())))
}

fn setting_words(item: &Setting) -> Vec<String> {
    words(&format!("{} {} {} {}", item.section(), item.title(), item.desc(), item.keywords))
}

fn shortcut_words(row: &Shortcut, key: &str) -> Vec<String> {
    // La tecla de ahora, la de fábrica y cómo se lee en español («Mayús», «Esc»).
    // En macOS las teclas se muestran como ⌘⌥⇧⌃: también se buscan por su nombre.
    let names = if cfg!(target_os = "macos") {
        let words = |k: &str| k.replace("win-", "cmd comando command ").replace("alt-", "opcion option ").replace("shift-", "mayus shift ").replace("ctrl-", "control ctrl ");
        format!("{} {}", words(key), words(row.key))
    } else {
        String::new()
    };
    let text = format!(
        "{} {} {} atajo tecla shortcut hotkey {} {} {} {} {names}",
        row.desc(),
        row.group,
        shortcuts::group_label(row.group),
        key,
        row.key,
        shortcuts::label(key),
        shortcuts::label(row.key)
    );
    words(&text)
}

/// Los resultados de `query` en todas las pestañas, agrupados por pestaña (y los atajos por
/// grupo). `expressive` oculta lo que solo existe en Formal y Glass.
pub fn search(query: &str, saved: &HashMap<String, String>, expressive: bool) -> Vec<Section> {
    let query = words(query);
    if query.is_empty() {
        return Vec::new();
    }
    let mut sections: Vec<Section> = Vec::new();
    let mut push = |tab: usize, title: String, hit: Target| match sections.iter_mut().find(|s| s.tab == tab && s.title == title) {
        Some(section) => section.hits.push(hit),
        None => sections.push(Section { tab, title, hits: vec![hit] }),
    };
    for item in SETTINGS.iter().filter(|item| !(expressive && item.flat_only)) {
        if matches(&query, &setting_words(item)) {
            push(item.tab, tab_title(item.tab).to_string(), Target::Setting(item));
        }
    }
    for group in shortcuts::GROUPS {
        for (row, key) in shortcuts::effective(saved).into_iter().filter(|(row, _)| row.group == group) {
            if matches(&query, &shortcut_words(row, &key)) {
                push(SHORTCUTS_TAB, format!("{} · {}", tab_title(SHORTCUTS_TAB), shortcuts::group_label(group)), Target::Shortcut(row, key));
            }
        }
    }
    sections.sort_by_key(|s| s.tab);
    sections
}

impl CodeView {
    /// Lo que escribió el usuario en el buscador de la Configuración.
    pub(super) fn settings_query(&self, cx: &gpui::App) -> String {
        self.settings_search.read(cx).text().trim().to_string()
    }

    /// Vuelve a la pestaña de antes: borra la búsqueda (y la de modelos).
    pub(super) fn clear_settings_search(&mut self, cx: &mut Context<Self>) {
        self.settings_search.update(cx, |field, cx| field.set_text("", cx));
        self.model_pref_filter.update(cx, |field, cx| field.set_text("", cx));
        self.settings_scroll.set_offset(gpui::point(px(0.), px(0.)));
    }

    /// Los resultados de la búsqueda, en lugar de la pestaña: cada coincidencia con su
    /// control (los atajos se pueden cambiar aquí mismo; el resto lleva a su pestaña).
    pub(super) fn settings_results(&self, query: &str, expressive: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = t();
        let sections = search(query, &self.configs.shortcuts, expressive);
        let mut page = div().flex().flex_col().gap(px(14.));
        if let Some(notice) = self.shortcut_notice(cx) {
            page = page.child(notice);
        }
        if sections.is_empty() {
            return page
                .child(
                    div()
                        .py(px(28.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(Icon::new("search").size(px(28.)).color(t.faint))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(tf("pill.code.settingsSearch.noMatch", &[("query", &query)])))
                        .child(div().text_size(px(12.5)).text_color(t.muted).child(tr("pill.code.settingsSearch.noMatchHint"))),
                )
                .into_any_element();
        }
        for section in sections {
            let mut group = ListGroup::new().title(section.title.clone());
            for hit in section.hits {
                group = match hit {
                    Target::Shortcut(row, key) => group.custom_row(self.shortcut_row(row, &key, cx)),
                    Target::Setting(item) => {
                        let tab = item.tab;
                        let title = item.title();
                        group.custom_row(
                            SettingRow::new(gpui::SharedString::from(format!("result-{tab}-{}-{title}", item.section)), title)
                                .description(format!("{} · {}", item.section(), item.desc()))
                                .control(Icon::new("chevron-right").size(px(18.)).color(t.faint))
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    view.settings_tab = tab;
                                    view.clear_settings_search(cx);
                                    cx.notify();
                                })),
                        )
                    }
                };
            }
            page = page.child(group);
        }
        page.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> HashMap<String, String> {
        HashMap::new()
    }

    fn ids(sections: &[Section]) -> Vec<String> {
        sections
            .iter()
            .flat_map(|s| s.hits.iter())
            .map(|hit| match hit {
                Target::Setting(item) => item.title().to_string(),
                Target::Shortcut(row, _) => row.id.to_string(),
            })
            .collect()
    }

    #[test]
    fn folds_case_and_accents() {
        assert_eq!(fold("Mayús CONFIGURACIÓN ñandú"), "mayus configuracion nandu");
        assert_eq!(words("Ctrl+Mayús-K"), ["ctrl", "mayus", "k"]);
        assert!(words("  ,. ").is_empty());
    }

    #[test]
    fn every_query_word_must_start_a_word() {
        let hay = words("Abrir la paleta de comandos Ctrl K");
        assert!(matches(&words("PALETA"), &hay));
        assert!(matches(&words("ctrl k"), &hay));
        assert!(matches(&words("coman pal"), &hay));
        assert!(!matches(&words("ctrl j"), &hay));
        // Empezar, no contener: «eta» no es una palabra que empiece así.
        assert!(!matches(&words("eta"), &hay));
        assert!(!matches(&[], &hay));
    }

    #[test]
    fn an_empty_query_finds_nothing() {
        assert!(search("", &none(), false).is_empty());
        assert!(search("  ¿? ", &none(), false).is_empty());
    }

    #[test]
    fn finds_shortcuts_by_key_description_and_group() {
        let by_key = search(if cfg!(target_os = "macos") { "cmd k" } else { "ctrl k" }, &none(), false);
        assert_eq!(ids(&by_key), ["palette"]);
        assert_eq!(by_key[0].tab, SHORTCUTS_TAB);
        assert_eq!(by_key[0].title, "Atajos · General");
        assert!(ids(&search("paleta", &none(), false)).contains(&"palette_alt".to_string()));
        // Sin tildes ni mayúsculas, y por el grupo.
        assert!(ids(&search("CONVERSACION", &none(), false)).contains(&"rewind".to_string()));
        // La tecla se lee como se muestra: «Mayús» (en macOS, «⇧»).
        assert_eq!(ids(&search("mayus enter", &none(), false)), ["newline"]);
    }

    #[test]
    fn shortcuts_follow_the_saved_key() {
        let map: HashMap<String, String> = [("palette".to_string(), "alt-shift-p".to_string())].into();
        let found = search("alt shift p", &map, false);
        assert_eq!(ids(&found), ["palette"]);
        match &found[0].hits[0] {
            Target::Shortcut(_, key) => assert_eq!(key, "alt-shift-p"),
            _ => panic!("debía ser un atajo"),
        }
        // La de fábrica sigue encontrándolo, pero ya no queda «ctrl k» como tecla de otro.
        assert!(ids(&search("ctrl k", &map, false)).contains(&"palette".to_string()));
    }

    #[test]
    fn finds_settings_in_every_tab_grouped_by_tab() {
        let found = search("color", &none(), false);
        let tabs: Vec<usize> = found.iter().map(|s| s.tab).collect();
        assert_eq!(tabs, [APPEARANCE_TAB]);
        assert_eq!(ids(&found), ["Modo de color", "Color de acento"]);
        let versions = search("version", &none(), false);
        assert_eq!(versions[0].tab, AGENTS_TAB);
        assert_eq!(versions[0].title, "Agentes");
        assert!(ids(&versions).contains(&"Versión instalada".to_string()));
        // Una búsqueda que toca varias pestañas sale en el orden de las pestañas.
        let mixed = search("tema", &none(), false);
        assert_eq!(mixed.iter().map(|s| s.tab).collect::<Vec<_>>(), [APPEARANCE_TAB]);
        let wide = search("abrir", &none(), false);
        assert!(wide.iter().any(|s| s.tab == SHORTCUTS_TAB));
        assert!(wide.windows(2).all(|pair| pair[0].tab <= pair[1].tab));
        let both = search("claude", &none(), false);
        assert!(both.iter().any(|s| s.tab == AGENTS_TAB));
        assert!(both.windows(2).all(|pair| pair[0].tab <= pair[1].tab));
    }

    #[test]
    fn expressive_finds_the_project_defaults_too() {
        // Los valores del proyecto ya no son solo de Formal y Glass: Expressive los tiene en Claude.
        assert_eq!(ids(&search("razonamiento", &none(), true)), ["Razonamiento"]);
        assert_eq!(search("razonamiento", &none(), true)[0].tab, AGENTS_TAB);
        // Lo nuevo de General y Teléfono también se encuentra.
        assert!(search("notificacion", &none(), true).iter().any(|s| s.tab == GENERAL_TAB));
        assert!(search("celular", &none(), true).iter().any(|s| s.tab == PHONE_TAB));
    }

    #[test]
    fn index_points_at_real_tabs() {
        for item in SETTINGS.iter() {
            assert!(item.tab < TAB_TITLES.len(), "pestaña inexistente: {}", item.title());
        }
        assert_eq!(tab_title(SHORTCUTS_TAB), "Atajos");
    }

    #[test]
    fn model_prefs_search_points_at_agents() {
        // Las entradas de modelos y delegación de subagentes viven en Agentes: «subagentes»
        // también toca la fila de General que los nombra, pero la mayoría está en Agentes.
        let found = search("subagentes", &none(), true);
        assert!(!found.is_empty());
        let agents = found.iter().find(|s| s.tab == AGENTS_TAB).expect("la pestaña Agentes");
        assert!(agents.hits.len() >= 5);
        // El modo se encuentra por «orquestador», junto a la fila del orquestador.
        let mode = search("orquestador", &none(), true);
        assert_eq!(mode.iter().map(|s| s.hits.len()).sum::<usize>(), 2);
        assert!(mode.iter().all(|s| s.tab == AGENTS_TAB));
    }
}
