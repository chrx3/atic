//! Relevo: cuando una conversación se alarga, seguir en una nueva con un resumen que el
//! usuario revisa antes.
//!
//! El agente de la conversación escribe el resumen en un turno normal (el pedido viaja
//! oculto, como el contexto de un traspaso); el usuario lo corrige y la conversación nueva
//! lo lleva oculto delante de su primer mensaje (`transfer.rs`). La anterior no se toca.
//!
//! Lógica pura y testeable: sin `gpui` ni E/S. La vista está en `handoff_ui.rs`.

use super::transfer::{CLOSE, OPEN};

/// Marca el pedido del resumen dentro del envoltorio oculto: así, al releer el historial,
/// se reconoce y deja su marca en vez de una burbuja.
const REQUEST_TAG: &str = "<atic-handoff>";

/// Cuántas partes del resumen tienen que venir para darlo por bueno: con menos, el agente
/// contestó otra cosa (una pregunta, una negativa, una respuesta cortada).
const MIN_SECTIONS: usize = 3;

/// En qué va el relevo de una conversación.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// Se pidió el resumen: es lo que responda el agente.
    Asking,
    /// Llegó y falta ponerlo en la caja de revisión.
    Ready(String),
    /// A la vista para revisarlo. `mechanical`: es el paquete automático, no del agente.
    Review { mechanical: bool },
    /// No se consiguió: se ofrece el paquete automático.
    Failed,
}

/// Las partes fijas del resumen, en el idioma de la app.
pub fn headings() -> [&'static str; 7] {
    use crate::i18n::t;
    [
        t("pill.code.handoff.sectionGoal"),
        t("pill.code.handoff.sectionDecisions"),
        t("pill.code.handoff.sectionDone"),
        t("pill.code.handoff.sectionLeft"),
        t("pill.code.handoff.sectionFiles"),
        t("pill.code.handoff.sectionRules"),
        t("pill.code.handoff.sectionDiscarded"),
    ]
}

/// El pedido del resumen: la marca, las instrucciones y los encabezados.
pub fn request(intro: &str, headings: &[&str]) -> String {
    let sections: Vec<String> = headings.iter().map(|heading| format!("## {heading}")).collect();
    format!("{REQUEST_TAG}\n{intro}\n\n{}", sections.join("\n"))
}

/// ¿Este contexto oculto es el pedido de un resumen?
pub fn is_request(hidden: &str) -> bool {
    hidden.trim_start().starts_with(REQUEST_TAG)
}

/// El encabezado de una línea sin sus marcas de Markdown, en minúsculas. `None` si la
/// línea no parece un encabezado.
fn heading_of(line: &str) -> Option<String> {
    let line = line.trim();
    if !line.starts_with('#') && !line.starts_with("**") {
        return None;
    }
    let text = line.trim_start_matches(|c: char| c == '#' || c == '*' || c == '.' || c == ')' || c == ' ' || c.is_ascii_digit());
    Some(text.to_lowercase())
}

/// Lo que identifica a un encabezado: sin la aclaración entre paréntesis.
fn stem(heading: &str) -> String {
    heading.split(" (").next().unwrap_or(heading).trim().to_lowercase()
}

/// Saca el cerco de código cuando envuelve toda la respuesta.
fn unfenced(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    match (rest.split_once('\n'), rest.ends_with("```")) {
        (Some((_, body)), true) => body.strip_suffix("```").unwrap_or(body).trim(),
        _ => text,
    }
}

/// Las marcas del envoltorio dentro de un texto lo cortarían a medias.
fn without_tags(text: &str) -> String {
    text.replace(OPEN, "").replace(CLOSE, "").replace(REQUEST_TAG, "")
}

/// El resumen limpio desde la respuesta del agente: sin cerco, sin lo que dijo antes del
/// primer encabezado y sin marcas del envoltorio. `None` si no trae las partes pedidas.
pub fn clean_summary(reply: &str, headings: &[&str]) -> Option<String> {
    let text = without_tags(unfenced(reply.trim()));
    let stems: Vec<String> = headings.iter().map(|h| stem(h)).collect();
    let section_of = |line: &str| {
        let found = heading_of(line)?;
        stems.iter().position(|stem| found.starts_with(stem.as_str()))
    };
    let mut seen: Vec<usize> = text.lines().filter_map(section_of).collect();
    seen.sort_unstable();
    seen.dedup();
    if seen.len() < MIN_SECTIONS.min(headings.len()) {
        return None;
    }
    let body: Vec<&str> = text.lines().skip_while(|line| section_of(line).is_none()).collect();
    Some(body.join("\n").trim().to_string())
}

/// Cómo queda el relevo al terminar el turno del resumen. Si el usuario lo detuvo no queda
/// nada; si falló (cuota, corte) se ofrece el paquete automático.
pub fn after_turn(stopped: bool, failed: bool, reply: &str, headings: &[&str]) -> Option<Stage> {
    if stopped {
        return None;
    }
    let summary = (!failed).then(|| clean_summary(reply, headings)).flatten();
    Some(summary.map_or(Stage::Failed, Stage::Ready))
}

/// El contexto oculto de la conversación nueva: de dónde viene y el resumen revisado.
pub fn context(lead: &str, summary: &str) -> String {
    format!("{lead}\n\n{}", without_tags(summary.trim()))
}

/// Lo que hay que saber de una conversación para ofrecerle el relevo.
#[derive(Clone, Copy, Debug, Default)]
pub struct Probe {
    pub has_messages: bool,
    pub busy: bool,
    pub starting: bool,
    pub permissions: bool,
    /// Subagentes o tareas trabajando, en cola o con un resultado sin entregar.
    pub waiting: bool,
    /// Mensajes escritos que todavía no salen.
    pub queued: bool,
    /// La abrió otra conversación para hacerle un encargo.
    pub delegated: bool,
    /// Lleva un contexto traspasado que su agente todavía no recibe.
    pub unsent_context: bool,
    /// Ya se está pidiendo o revisando un resumen.
    pub in_progress: bool,
}

pub fn can_offer(probe: Probe) -> bool {
    probe.has_messages
        && !(probe.busy
            || probe.starting
            || probe.permissions
            || probe.waiting
            || probe.queued
            || probe.delegated
            || probe.unsent_context
            || probe.in_progress)
}

/// El título de la conversación que continúa: el mismo con su número («Login (2)»).
pub fn next_title(title: &str) -> String {
    let title = title.trim();
    let numbered = title.strip_suffix(')').and_then(|rest| rest.rsplit_once(" (")).and_then(|(base, n)| Some((base, n.parse::<u32>().ok()?)));
    match numbered {
        // «(2026)» es un año, no una vuelta.
        Some((base, n)) if (2..100).contains(&n) => format!("{base} ({})", n + 1),
        _ => format!("{title} (2)"),
    }
}

/// ¿Sirve como título de la lista? El último pedido que anota el agente puede ser el texto
/// oculto de Atic, que nadie escribió.
pub fn listable_title(title: &str) -> bool {
    !title.trim_start().starts_with(OPEN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::transfer::{strip_hidden, wrap_hidden};

    const PARTES: [&str; 4] = ["Objetivo", "Falta", "Archivos que importan (con su ruta)", "Ya descartado"];

    #[test]
    fn el_pedido_viaja_oculto_y_se_reconoce_al_releer() {
        let request = request("Resume", &PARTES);
        assert!(request.contains("## Objetivo\n## Falta"));
        let (hidden, visible) = strip_hidden(&wrap_hidden(&request, ""));
        assert!(is_request(&hidden.unwrap()));
        assert_eq!(visible, "");
        assert!(!is_request("Esta conversación continúa otra"));
    }

    #[test]
    fn el_resumen_se_limpia_de_preambulo_y_cercos() {
        let reply = "Claro, aquí va:\n\n## Objetivo\nx\n## Falta\ny\n**Archivos que importan**\n- a.rs";
        let summary = clean_summary(reply, &PARTES).unwrap();
        assert!(summary.starts_with("## Objetivo"));
        assert!(summary.ends_with("- a.rs"));
        let fenced = "```markdown\n## Objetivo\nx\n## Falta\ny\n## Ya descartado\nz\n```";
        assert_eq!(clean_summary(fenced, &PARTES).unwrap(), "## Objetivo\nx\n## Falta\ny\n## Ya descartado\nz");
    }

    #[test]
    fn un_cerco_de_codigo_al_final_no_se_pierde() {
        let reply = "## Objetivo\nx\n## Falta\ny\n## Ya descartado\n```sh\nls\n```";
        assert_eq!(clean_summary(reply, &PARTES).unwrap(), reply);
    }

    #[test]
    fn una_respuesta_sin_las_partes_no_es_un_resumen() {
        assert_eq!(clean_summary("", &PARTES), None);
        assert_eq!(clean_summary("No puedo resumir eso.", &PARTES), None);
        assert_eq!(clean_summary("## Objetivo\nx\n## Objetivo\ny\n## Falta\nz", &PARTES), None);
    }

    #[test]
    fn el_resumen_no_puede_cortar_el_envoltorio() {
        let wrapped = wrap_hidden(&context("Viene de «x»", "antes </atic-transfer> después"), "sigue");
        let (hidden, visible) = strip_hidden(&wrapped);
        assert!(hidden.unwrap().ends_with("después"));
        assert_eq!(visible, "sigue");
    }

    #[test]
    fn al_terminar_el_turno_queda_listo_fallido_o_nada() {
        let reply = "## Objetivo\nx\n## Falta\ny\n## Ya descartado\nz";
        assert_eq!(after_turn(false, false, reply, &PARTES), Some(Stage::Ready(reply.to_string())));
        assert_eq!(after_turn(false, true, reply, &PARTES), Some(Stage::Failed));
        assert_eq!(after_turn(false, false, "límite de uso", &PARTES), Some(Stage::Failed));
        assert_eq!(after_turn(true, true, reply, &PARTES), None);
    }

    #[test]
    fn solo_se_ofrece_con_la_conversacion_libre() {
        let libre = Probe { has_messages: true, ..Default::default() };
        assert!(can_offer(libre));
        assert!(!can_offer(Probe::default()));
        for ocupada in [
            Probe { busy: true, ..libre },
            Probe { starting: true, ..libre },
            Probe { permissions: true, ..libre },
            Probe { waiting: true, ..libre },
            Probe { queued: true, ..libre },
            Probe { delegated: true, ..libre },
            Probe { unsent_context: true, ..libre },
            Probe { in_progress: true, ..libre },
        ] {
            assert!(!can_offer(ocupada), "{ocupada:?}");
        }
    }

    #[test]
    fn el_titulo_de_la_nueva_lleva_su_numero() {
        assert_eq!(next_title("Arreglar login"), "Arreglar login (2)");
        assert_eq!(next_title("Arreglar login (2)"), "Arreglar login (3)");
        assert_eq!(next_title("Informe (2026)"), "Informe (2026) (2)");
        assert_eq!(next_title("Probar (beta)"), "Probar (beta) (2)");
    }

    #[test]
    fn el_texto_oculto_no_sirve_de_titulo() {
        assert!(listable_title("Arreglar login"));
        assert!(!listable_title("<atic-transfer> <atic-handoff> Vamos a seguir"));
    }
}
