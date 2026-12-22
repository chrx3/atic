//! Lo que se entiende de lo escrito en el buscador de la lista, además de las
//! palabras: fechas («diciembre», «11 dic», «15/12», «ayer», «sábado») y, ya en
//! una reunión, a qué frase ir. Todo puro; las palabras llegan normalizadas
//! (minúsculas y sin tildes, ver `search::normalize`).

use chrono::{Datelike, Duration, NaiveDate};

use super::search::normalize;

/// Una fecha buscada.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Date {
    Month { month: u32, year: Option<i32> },
    Day { day: u32, month: u32, year: Option<i32> },
    /// Ayer, hoy o un día de la semana: uno solo.
    On(NaiveDate),
}

impl Date {
    fn matches(self, date: NaiveDate) -> bool {
        let same_year = |year: Option<i32>| year.is_none_or(|y| y == date.year());
        match self {
            Date::Month { month, year } => date.month() == month && same_year(year),
            Date::Day { day, month, year } => date.day() == day && date.month() == month && same_year(year),
            Date::On(on) => date == on,
        }
    }
}

/// Una condición de la búsqueda: una palabra o una fecha con las palabras que
/// la forman («11 de diciembre»).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Clause {
    pub words: Vec<String>,
    pub date: Option<Date>,
}

const MONTHS_ES: [&str; 12] = [
    "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre",
];
const SHORT_ES: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"];
const MONTHS_EN: [&str; 12] = [
    "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december",
];
const SHORT_EN: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
/// De lunes a domingo, sin tildes.
const DAYS_ES: [&str; 7] = ["lunes", "martes", "miercoles", "jueves", "viernes", "sabado", "domingo"];
const DAYS_EN: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];

/// El mes (1 a 12) y si está escrito entero. Las abreviaturas solas son
/// demasiado ambiguas («mar»): quien llama las acepta solo junto a un día.
fn month(word: &str, english: bool) -> Option<(u32, bool)> {
    let (full, short) = if english { (&MONTHS_EN, &SHORT_EN) } else { (&MONTHS_ES, &SHORT_ES) };
    let at = |list: &[&str; 12]| list.iter().position(|m| *m == word).map(|n| n as u32 + 1);
    if let Some(month) = at(full) {
        return Some((month, true));
    }
    let other = match word {
        "setiembre" if !english => Some((9, true)),
        "set" if !english => Some((9, false)),
        "sept" => Some((9, false)),
        _ => None,
    };
    other.or_else(|| at(short).map(|month| (month, false)))
}

fn number(word: &str) -> Option<u32> {
    (!word.is_empty() && word.len() <= 4 && word.bytes().all(|b| b.is_ascii_digit())).then(|| word.parse().ok()).flatten()
}

/// «11», y en inglés también «11th».
fn day_number(word: &str, english: bool) -> Option<u32> {
    let digits = match english {
        true => ["st", "nd", "rd", "th"].iter().find_map(|s| word.strip_suffix(s)).unwrap_or(word),
        false => word,
    };
    number(digits).filter(|d| digits.len() <= 2 && (1..=31).contains(d))
}

fn year_number(word: &str) -> Option<i32> {
    number(word).filter(|y| word.len() == 4 && (1990..=2100).contains(y)).map(|y| y as i32)
}

/// Solo días que existen (sin año se admite el 29 de febrero).
fn day(day: u32, month: u32, year: Option<i32>) -> Option<Date> {
    NaiveDate::from_ymd_opt(year.unwrap_or(2024), month, day)?;
    Some(Date::Day { day, month, year })
}

/// «2026-12-11», «2026-12», «15/12», «15/12/26». El orden de día y mes es el
/// del idioma; si así no existe, se prueba al revés.
fn numeric(word: &str, english: bool) -> Option<Date> {
    let slashed: Vec<&str> = word.split('/').collect();
    let dashed: Vec<&str> = word.split('-').collect();
    for parts in [&slashed, &dashed] {
        if parts[0].len() == 4 && (parts.len() == 2 || parts.len() == 3) {
            let year = year_number(parts[0])?;
            let month = number(parts[1]).filter(|m| (1..=12).contains(m))?;
            return match parts.get(2) {
                Some(d) => day(number(d)?, month, Some(year)),
                None => Some(Date::Month { month, year: Some(year) }),
            };
        }
    }
    if !(2..=3).contains(&slashed.len()) {
        return None;
    }
    let first = number(slashed[0]).filter(|_| slashed[0].len() <= 2)?;
    let second = number(slashed[1]).filter(|_| slashed[1].len() <= 2)?;
    let year = match slashed.get(2) {
        Some(y) if y.len() == 2 => Some(2000 + number(y)? as i32),
        Some(y) => Some(year_number(y)?),
        None => None,
    };
    let (d, m) = if english { (second, first) } else { (first, second) };
    day(d, m, year).or_else(|| day(m, d, year))
}

/// El año que sigue en `words[at..]` («2025», «de 2025») y cuántas palabras ocupa.
fn trailing_year(words: &[String], at: usize) -> Option<(i32, usize)> {
    let joined = words.get(at).is_some_and(|w| matches!(w.as_str(), "de" | "del" | "of"));
    let skip = usize::from(joined);
    let year = year_number(words.get(at + skip)?)?;
    Some((year, skip + 1))
}

/// La fecha que empieza en `words[0]` y cuántas palabras ocupa.
fn date_at(words: &[String], english: bool, today: NaiveDate) -> Option<(Date, usize)> {
    let first = words.first()?.as_str();
    if let Some(date) = numeric(first, english) {
        return Some((date, 1));
    }
    // «11 dic», «11 de diciembre de 2025», «11th of December».
    if let Some(d) = day_number(first, english) {
        let skip = usize::from(words.get(1).is_some_and(|w| w == "de" || w == "of"));
        let (m, _) = month(words.get(1 + skip)?, english)?;
        let used = 2 + skip;
        return match trailing_year(words, used) {
            Some((year, more)) => Some((day(d, m, Some(year))?, used + more)),
            None => Some((day(d, m, None)?, used)),
        };
    }
    // «dec 11», «December 11 2025», «diciembre», «diciembre de 2025».
    if let Some((m, full)) = month(first, english) {
        if let Some(d) = words.get(1).and_then(|w| day_number(w, english)) {
            return match trailing_year(words, 2) {
                Some((year, more)) => Some((day(d, m, Some(year))?, 2 + more)),
                None => Some((day(d, m, None)?, 2)),
            };
        }
        if let Some((year, more)) = trailing_year(words, 1) {
            return Some((Date::Month { month: m, year: Some(year) }, 1 + more));
        }
        return full.then_some((Date::Month { month: m, year: None }, 1));
    }
    let ago = match (first, english) {
        ("hoy", false) | ("today", true) => Some(0),
        ("ayer", false) | ("yesterday", true) => Some(1),
        _ => {
            // Un día de la semana es el último que pasó (hoy incluido), como
            // lo nombra la lista.
            let days = if english { &DAYS_EN } else { &DAYS_ES };
            days.iter()
                .position(|d| *d == first)
                .map(|n| i64::from((today.weekday().num_days_from_monday() + 7 - n as u32) % 7))
        }
    }?;
    Some((Date::On(today - Duration::days(ago)), 1))
}

/// Parte lo escrito en condiciones. `words`, en orden y con las repetidas.
pub(super) fn clauses(words: &[String], english: bool, today: NaiveDate) -> Vec<Clause> {
    let articles: &[&str] = if english { &["the", "on", "of", "in"] } else { &["el", "del", "de"] };
    let mut out: Vec<Clause> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let Some((date, used)) = date_at(&words[i..], english, today) else {
            out.push(Clause { words: vec![words[i].clone()], date: None });
            i += 1;
            continue;
        };
        let mut taken = words[i..i + used].to_vec();
        // El artículo de antes es parte de la fecha («el sábado», «del 11 de
        // diciembre»): no tiene que estar escrito en la reunión.
        while out.last().is_some_and(|c| c.date.is_none() && articles.contains(&c.words[0].as_str())) {
            if let Some(article) = out.pop() {
                taken.splice(0..0, article.words);
            }
        }
        out.push(Clause { words: taken, date: Some(date) });
        i += used;
    }
    out
}

/// Las palabras que todavía tienen que estar escritas en la reunión: las que no
/// son de una fecha que calce con alguna de las suyas (`dates`). Una fecha que
/// no calza se sigue buscando como texto.
pub(super) fn pending(asked: &[Clause], dates: &[NaiveDate]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for clause in asked {
        if clause.date.is_some_and(|date| dates.iter().any(|d| date.matches(*d))) {
            continue;
        }
        for word in &clause.words {
            if !out.contains(word) {
                out.push(word.clone());
            }
        }
    }
    out
}

/// Palabras que no dicen a dónde ir.
const FILLER: [&str; 23] = [
    "a", "al", "con", "de", "del", "el", "en", "la", "las", "los", "o", "por", "que", "un", "una", "y", "an", "and", "in",
    "of", "on", "the", "to",
];

/// A qué ir dentro de `texts`: la primera frase de `phrases` que esté entera;
/// si ninguna, la palabra que salga primero. Devuelve el pedazo como está
/// escrito (en minúsculas), para buscarlo con sus tildes y eñes.
pub(super) fn aim(texts: &[&str], phrases: &[String], words: &[String]) -> Option<String> {
    let folded: Vec<String> = texts.iter().map(|t| normalize(t)).collect();
    let first = |needle: &str| folded.iter().enumerate().find_map(|(n, t)| t.find(needle).map(|at| (n, at)));
    // `normalize` cambia letra por letra: se cuenta en letras, no en bytes.
    let piece = |(n, at): (usize, usize), needle: &str| -> String {
        let start = folded[n][..at].chars().count();
        texts[n].chars().skip(start).take(needle.chars().count()).collect::<String>().to_lowercase()
    };
    for phrase in phrases.iter().filter(|p| !p.is_empty()) {
        if let Some(found) = first(phrase) {
            return Some(piece(found, phrase));
        }
    }
    let telling = words.iter().any(|w| !FILLER.contains(&w.as_str()));
    words
        .iter()
        .filter(|w| !w.is_empty() && !(telling && FILLER.contains(&w.as_str())))
        .filter_map(|w| first(w).map(|found| (found, w)))
        .min_by_key(|(found, _)| *found)
        .map(|(found, w)| piece(found, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn words(text: &str) -> Vec<String> {
        normalize(text).split_whitespace().map(str::to_string).collect()
    }

    /// Martes 22 de diciembre de 2026.
    fn today() -> NaiveDate {
        date(2026, 12, 22)
    }

    fn only_date(text: &str, english: bool) -> Option<Date> {
        let out = clauses(&words(text), english, today());
        match out.as_slice() {
            [Clause { date: Some(date), .. }] => Some(*date),
            _ => None,
        }
    }

    #[test]
    fn meses_y_dias_en_espanol() {
        let december = |day| Some(Date::Day { day, month: 12, year: None });
        assert_eq!(only_date("diciembre", false), Some(Date::Month { month: 12, year: None }));
        assert_eq!(only_date("Diciembre de 2025", false), Some(Date::Month { month: 12, year: Some(2025) }));
        assert_eq!(only_date("11 dic", false), december(11));
        assert_eq!(only_date("11 de diciembre", false), december(11));
        assert_eq!(only_date("el 11 de diciembre", false), december(11));
        assert_eq!(only_date("11 de diciembre de 2025", false), Some(Date::Day { day: 11, month: 12, year: Some(2025) }));
        assert_eq!(only_date("15/12", false), december(15));
        assert_eq!(only_date("15/12/26", false), Some(Date::Day { day: 15, month: 12, year: Some(2026) }));
        assert_eq!(only_date("2026-12-11", false), Some(Date::Day { day: 11, month: 12, year: Some(2026) }));
        assert_eq!(only_date("5/3", false), Some(Date::Day { day: 5, month: 3, year: None }));
    }

    #[test]
    fn dias_relativos_y_de_la_semana() {
        assert_eq!(only_date("hoy", false), Some(Date::On(today())));
        assert_eq!(only_date("ayer", false), Some(Date::On(date(2026, 12, 21))));
        assert_eq!(only_date("sábado", false), Some(Date::On(date(2026, 12, 19))));
        assert_eq!(only_date("el miércoles", false), Some(Date::On(date(2026, 12, 16))));
        // El de hoy es hoy, no el de la semana pasada.
        assert_eq!(only_date("martes", false), Some(Date::On(today())));
    }

    #[test]
    fn en_ingles_segun_el_idioma() {
        let eleventh = Some(Date::Day { day: 11, month: 12, year: None });
        assert_eq!(only_date("dec 11", true), eleventh);
        assert_eq!(only_date("December 11th", true), eleventh);
        assert_eq!(only_date("11th of December", true), eleventh);
        assert_eq!(only_date("12/11", true), eleventh);
        assert_eq!(only_date("12/11", false), Some(Date::Day { day: 12, month: 11, year: None }));
        // Sin mes 15, solo puede ser día/mes.
        assert_eq!(only_date("15/12", true), Some(Date::Day { day: 15, month: 12, year: None }));
        assert_eq!(only_date("yesterday", true), Some(Date::On(date(2026, 12, 21))));
        assert_eq!(only_date("saturday", true), Some(Date::On(date(2026, 12, 19))));
        assert_eq!(only_date("diciembre", true), None);
        assert_eq!(only_date("december", false), None);
    }

    #[test]
    fn lo_que_no_es_fecha_queda_como_palabra() {
        for text in ["mar", "dic", "11", "2026", "q4", "31/2", "99/99", "presupuesto", "1-2-3"] {
            assert_eq!(only_date(text, false), None, "{text}");
        }
        let out = clauses(&words("presupuesto de marzo"), false, today());
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].words, ["de", "marzo"]);
    }

    #[test]
    fn la_fecha_se_combina_con_palabras() {
        let asked = clauses(&words("diciembre presupuesto"), false, today());
        assert_eq!(pending(&asked, &[date(2026, 12, 3)]), ["presupuesto"]);
        // Fuera de diciembre, «diciembre» tiene que estar escrito.
        assert_eq!(pending(&asked, &[date(2026, 11, 3)]), ["diciembre", "presupuesto"]);
        // Vale cualquiera de las dos fechas: la del audio o la de agregada.
        assert_eq!(pending(&asked, &[date(2026, 11, 3), date(2026, 12, 1)]), ["presupuesto"]);
    }

    #[test]
    fn va_a_la_frase_entera_si_esta() {
        let texts = ["Partamos con el cierre.", "La caja: el cierre de caja es mañana."];
        let phrases = ["cierre de caja".to_string()];
        assert_eq!(aim(&texts, &phrases, &words("cierre de caja")).as_deref(), Some("cierre de caja"));
    }

    #[test]
    fn sin_la_frase_va_a_la_palabra_que_salga_primero() {
        let texts = ["De todo un poco.", "Vimos la Reunión del AÑO con el precio."];
        let phrases = ["precio de reunion".to_string()];
        // «de» no dice nada: se salta.
        assert_eq!(aim(&texts, &phrases, &words("precio de reunion")).as_deref(), Some("reunión"));
        assert_eq!(aim(&texts, &["ano".to_string()], &words("ano")).as_deref(), Some("año"));
        assert_eq!(aim(&texts, &["nada".to_string()], &words("nada")), None);
        // Solo relleno: se busca igual.
        assert_eq!(aim(&texts, &["de".to_string()], &words("de")).as_deref(), Some("de"));
    }
}
