//! El orden de la lista de Reuniones, sus grupos y lo demás que se decide sin
//! dibujar: qué título se muestra, qué estado vale la pena decir y cuánto hay
//! que bajar para ver una fila.

use std::cmp::Reverse;

use atic_core::{Recording, RecordingStatus};
use chrono::{Local, NaiveDate};

use super::pipeline::is_factory_title;
use super::search::normalize;

/// Cómo se ordena la lista (`Config::meetings_sort`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum SortBy {
    /// Lo agregado hace poco arriba: lo recién importado queda primero.
    #[default]
    Added,
    Date,
    Name,
    Duration,
}

impl SortBy {
    pub const ALL: [SortBy; 4] = [SortBy::Added, SortBy::Date, SortBy::Name, SortBy::Duration];

    /// Lo guardado en la configuración; si no se conoce, el de siempre.
    pub fn from_config(value: &str) -> Self {
        Self::ALL.into_iter().find(|by| by.as_config() == value).unwrap_or_default()
    }

    pub fn as_config(self) -> &'static str {
        match self {
            SortBy::Added => "added",
            SortBy::Date => "date",
            SortBy::Name => "name",
            SortBy::Duration => "duration",
        }
    }
}

/// Los tramos de duración, de mayor a menor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Length {
    Over60,
    From30,
    From5,
    Under5,
}

impl Length {
    fn of(secs: i64) -> Self {
        match secs {
            s if s > 3600 => Length::Over60,
            s if s >= 1800 => Length::From30,
            s if s >= 300 => Length::From5,
            _ => Length::Under5,
        }
    }
}

/// Lo que dice un encabezado de la lista.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Group {
    Day(NaiveDate),
    /// Una letra de la A a la Z, o «#».
    Initial(char),
    Length(Length),
}

/// Lo que va en la lista, en orden: encabezados y filas (índice en `items`).
/// Son hijos directos del scroll (ver [`scroll_child`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Slot {
    Head(Group),
    Row(usize),
}

/// El título para ordenar por nombre, sin tildes, mayúsculas ni signos al
/// comienzo; los que no parten con una letra van al final, juntos bajo «#».
fn name_key(shown: &str) -> (bool, String) {
    let folded = normalize(shown);
    let key = folded.trim_start_matches(|c: char| !c.is_alphanumeric());
    (!key.starts_with(|c: char| c.is_ascii_alphabetic()), key.to_string())
}

fn initial(shown: &str) -> char {
    match name_key(shown) {
        (false, key) => key.chars().next().map_or('#', |c| c.to_ascii_uppercase()),
        _ => '#',
    }
}

/// Los índices de `items` en el orden que se ve. Con empates se respeta el
/// orden en que vienen (por fecha, lo más nuevo primero). `shown`: el título
/// como sale en la lista.
pub(super) fn arrange(items: &[Recording], by: SortBy, shown: impl Fn(&str) -> String) -> Vec<usize> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    match by {
        SortBy::Added => order.sort_by_key(|&ix| Reverse(items[ix].added())),
        SortBy::Date => order.sort_by_key(|&ix| Reverse(items[ix].started_at)),
        SortBy::Name => order.sort_by_cached_key(|&ix| name_key(&shown(&items[ix].title))),
        SortBy::Duration => order.sort_by_key(|&ix| Reverse(items[ix].duration_secs)),
    }
    order
}

fn group_of(rec: &Recording, by: SortBy, shown: &impl Fn(&str) -> String) -> Group {
    match by {
        SortBy::Added => Group::Day(rec.added().with_timezone(&Local).date_naive()),
        SortBy::Date => Group::Day(rec.started_at.with_timezone(&Local).date_naive()),
        SortBy::Name => Group::Initial(initial(&shown(&rec.title))),
        SortBy::Duration => Group::Length(Length::of(rec.duration_secs)),
    }
}

/// Las filas `rows` (ya ordenadas) con un encabezado cada vez que cambia el grupo.
pub(super) fn slots(items: &[Recording], rows: &[usize], by: SortBy, shown: impl Fn(&str) -> String) -> Vec<Slot> {
    let mut slots = Vec::with_capacity(rows.len() + 8);
    let mut current = None;
    for &ix in rows {
        let Some(rec) = items.get(ix) else { continue };
        let group = group_of(rec, by, &shown);
        if current != Some(group) {
            current = Some(group);
            slots.push(Slot::Head(group));
        }
        slots.push(Slot::Row(ix));
    }
    slots
}

/// El hijo del scroll que le toca a `slot`: con el indicador de la elegida
/// (Expressive), que va primero en el scroll, todos se corren en uno.
pub(super) fn scroll_child(slot: usize, indicator: bool) -> usize {
    slot + usize::from(indicator)
}

/// Cuánto hay que haber bajado para que una fila se vea entera y no quede bajo
/// el encabezado fijo. `top` y `bottom`: la fila dentro del contenido; `view`: el
/// alto a la vista; `scroll`: lo bajado ahora; `cover`: lo que tapa el encabezado.
/// Si ya se ve, no se mueve; a menos de `snap` del comienzo, vuelve arriba.
pub(super) fn reveal_scroll(top: f32, bottom: f32, view: f32, scroll: f32, cover: f32, snap: f32) -> f32 {
    if top - scroll < cover {
        let target = (top - cover).max(0.);
        if target <= snap {
            0.
        } else {
            target
        }
    } else if bottom - scroll > view {
        bottom - view
    } else {
        scroll
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TitleKind {
    /// El que pone Atic al grabar: «Grabación 2026-10-04 18:42».
    Factory,
    /// El nombre de archivo de un audio de WhatsApp.
    WhatsApp,
    Own,
}

/// Qué clase de título es. Solo cambia cómo se muestra en la lista: lo guardado,
/// renombrar, exportar y buscar usan el verdadero.
pub(super) fn title_kind(title: &str) -> TitleKind {
    if is_factory_title(title) {
        TitleKind::Factory
    } else if is_whatsapp(title) {
        TitleKind::WhatsApp
    } else {
        TitleKind::Own
    }
}

fn is_whatsapp(title: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    // «WhatsApp Audio 2026-…» (escritorio), «PTT-20261211-WA0001» (nota de voz)
    // y «AUD-20261211-WA0001» (Android).
    let dated = ["WhatsApp Audio ", "WhatsApp Ptt ", "PTT-"]
        .iter()
        .any(|prefix| title.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(digit)));
    let android = title.starts_with("AUD-") && title.contains("-WA") && title[4..].starts_with(digit);
    // «584123208987_s_whatsapp_net-A5…»: el número o el grupo y el dominio.
    let rest = title.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-');
    let jid = rest.len() < title.len()
        && ["_s_whatsapp_net", "_g_us", "_lid-", "@s.whatsapp.net", "@g.us", "@lid"]
            .iter()
            .any(|domain| rest.starts_with(domain));
    dated || android || jid
}

/// Lo excepcional de una reunión; transcrita o resumida no se dice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Flag {
    NotTranscribed,
    Queued,
    Transcribing,
    Summarizing,
    Silent,
    Error,
}

/// `queued`: espera su turno para transcribirse. `silent`: transcrita, pero nadie habló.
pub(super) fn flag(status: RecordingStatus, queued: bool, silent: bool) -> Option<Flag> {
    if queued && status != RecordingStatus::Transcribing {
        return Some(Flag::Queued);
    }
    match status {
        RecordingStatus::Recorded => Some(Flag::NotTranscribed),
        RecordingStatus::Transcribing => Some(Flag::Transcribing),
        RecordingStatus::Summarizing => Some(Flag::Summarizing),
        RecordingStatus::Error => Some(Flag::Error),
        RecordingStatus::Transcribed if silent => Some(Flag::Silent),
        RecordingStatus::Transcribed | RecordingStatus::Summarized => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    /// Al mediodía local, para que el día no dependa de la zona horaria.
    fn at(day: u32) -> chrono::DateTime<Utc> {
        Local.with_ymd_and_hms(2026, 12, day, 12, 0, 0).unwrap().with_timezone(&Utc)
    }

    fn rec(title: &str, started: u32, added: u32, secs: i64) -> Recording {
        let mut rec = Recording::new(at(started));
        rec.title = title.into();
        rec.added_at = Some(at(added));
        rec.duration_secs = secs;
        rec
    }

    /// Como vienen de la base: por fecha, lo más nuevo primero.
    fn list() -> Vec<Recording> {
        vec![
            rec("Zeta", 20, 20, 60),
            rec("árbol", 15, 15, 4000),
            rec("Ñandú", 10, 10, 2000),
            rec("Audio viejo recién importado", 1, 22, 400),
        ]
    }

    fn same(title: &str) -> String {
        title.to_string()
    }

    fn titles(items: &[Recording], by: SortBy) -> Vec<&str> {
        arrange(items, by, same).into_iter().map(|ix| items[ix].title.as_str()).collect()
    }

    #[test]
    fn lo_recien_importado_queda_arriba_por_agregadas() {
        let items = list();
        assert_eq!(titles(&items, SortBy::Added), ["Audio viejo recién importado", "Zeta", "árbol", "Ñandú"]);
        assert_eq!(titles(&items, SortBy::Date), ["Zeta", "árbol", "Ñandú", "Audio viejo recién importado"]);
    }

    #[test]
    fn por_nombre_sin_tildes_ni_mayusculas_y_por_duracion_de_mayor_a_menor() {
        let items = list();
        assert_eq!(titles(&items, SortBy::Name), ["árbol", "Audio viejo recién importado", "Ñandú", "Zeta"]);
        assert_eq!(titles(&items, SortBy::Duration), ["árbol", "Ñandú", "Audio viejo recién importado", "Zeta"]);
    }

    #[test]
    fn los_empates_conservan_el_orden_en_que_vienen() {
        let items = vec![rec("Igual", 20, 20, 60), rec("igual", 19, 19, 60), rec("IGUAL", 18, 18, 60)];
        for by in SortBy::ALL {
            assert_eq!(arrange(&items, by, same), [0, 1, 2], "{by:?}");
        }
    }

    #[test]
    fn se_ordena_por_el_titulo_que_se_ve() {
        let items = vec![rec("Banco", 20, 20, 60), rec("584_s_whatsapp_net-A5", 19, 19, 60)];
        let shown = |t: &str| if title_kind(t) == TitleKind::WhatsApp { "Audio de WhatsApp".into() } else { t.to_string() };
        assert_eq!(arrange(&items, SortBy::Name, shown), [1, 0]);
    }

    #[test]
    fn un_encabezado_por_grupo() {
        let items = list();
        let rows = arrange(&items, SortBy::Name, same);
        let slots_by_name = slots(&items, &rows, SortBy::Name, same);
        assert_eq!(
            slots_by_name,
            [
                Slot::Head(Group::Initial('A')),
                Slot::Row(1),
                Slot::Row(3),
                Slot::Head(Group::Initial('N')),
                Slot::Row(2),
                Slot::Head(Group::Initial('Z')),
                Slot::Row(0),
            ]
        );
        let rows = arrange(&items, SortBy::Added, same);
        let first = slots(&items, &rows, SortBy::Added, same)[0];
        assert_eq!(first, Slot::Head(Group::Day(NaiveDate::from_ymd_opt(2026, 12, 22).unwrap())));
    }

    #[test]
    fn lo_que_no_parte_con_letra_va_al_final_bajo_el_gato() {
        let items = vec![rec("2025 cierre", 20, 20, 1), rec("¿Qué precio?", 19, 19, 1), rec("...", 18, 18, 1), rec("Acta", 17, 17, 1)];
        let order = arrange(&items, SortBy::Name, same);
        assert_eq!(order, [3, 1, 2, 0]);
        assert_eq!(initial("¿Qué precio?"), 'Q');
        assert_eq!(initial("2025 cierre"), '#');
        assert_eq!(initial("..."), '#');
    }

    #[test]
    fn los_tramos_de_duracion() {
        assert_eq!(Length::of(3601), Length::Over60);
        assert_eq!(Length::of(3600), Length::From30);
        assert_eq!(Length::of(1800), Length::From30);
        assert_eq!(Length::of(1799), Length::From5);
        assert_eq!(Length::of(300), Length::From5);
        assert_eq!(Length::of(299), Length::Under5);
    }

    #[test]
    fn el_indicador_corre_los_hijos_del_scroll() {
        assert_eq!(scroll_child(0, false), 0);
        assert_eq!(scroll_child(0, true), 1);
        assert_eq!(scroll_child(7, true), 8);
    }

    #[test]
    fn la_fila_queda_a_la_vista_y_bajo_el_encabezado_fijo() {
        let reveal = |top: f32, scroll: f32| reveal_scroll(top, top + 58., 400., scroll, 34., 8.);
        // Ya se ve: no se mueve.
        assert_eq!(reveal(200., 100.), 100.);
        // Bajo el encabezado fijo (a la vista, pero tapada): se sube hasta destaparla.
        assert_eq!(reveal(210., 200.), 176.);
        // Más arriba de lo que se ve.
        assert_eq!(reveal(100., 300.), 66.);
        // Bajo el borde: queda contra el de abajo.
        assert_eq!(reveal(500., 0.), 158.);
        // La primera de la lista vuelve al comienzo.
        assert_eq!(reveal(36., 90.), 0.);
    }

    #[test]
    fn titulos_de_fabrica_y_de_whatsapp() {
        for title in ["Grabación 2026-12-22 11:59", "Recording 2026-12-22 11:59"] {
            assert_eq!(title_kind(title), TitleKind::Factory, "{title}");
        }
        for title in [
            "584123208987_s_whatsapp_net-A5F3C2",
            "56912345678-1600000000_g_us-3EB0",
            "WhatsApp Audio 2026-12-11 at 14.42.10",
            "PTT-20261211-WA0001",
            "AUD-20261211-WA0002",
        ] {
            assert_eq!(title_kind(title), TitleKind::WhatsApp, "{title}");
        }
        for title in ["Grabación de la obra", "PTT-equipo", "WhatsApp Audio del jefe", "2026_lidera", "AUD-ñandú", "Acta"] {
            assert_eq!(title_kind(title), TitleKind::Own, "{title}");
        }
    }

    #[test]
    fn el_estado_sale_solo_si_es_excepcional() {
        use RecordingStatus::*;
        assert_eq!(flag(Transcribed, false, false), None);
        assert_eq!(flag(Summarized, false, false), None);
        assert_eq!(flag(Transcribed, false, true), Some(Flag::Silent));
        assert_eq!(flag(Recorded, false, false), Some(Flag::NotTranscribed));
        assert_eq!(flag(Recorded, true, false), Some(Flag::Queued));
        assert_eq!(flag(Transcribing, true, false), Some(Flag::Transcribing));
        assert_eq!(flag(Summarizing, false, false), Some(Flag::Summarizing));
        assert_eq!(flag(Error, false, false), Some(Flag::Error));
    }
}
