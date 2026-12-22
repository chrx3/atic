//! El historial real de Atic, para mostrarlo: lee por páginas la base de
//! `atic-clipboard` (`history.db3`) y arma las entradas del panel.
//!
//! Aquí solo se lee. Escribe el dueño (`clipboard_owner`); sin serlo,
//! favoritos y borrados quedan en el `local.json` de la pill.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use atic_clipboard::{fold, ClipboardItem, ClipboardKind, CssColor, Query, Store};
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};
use gpui::{hsla, rgb, Hsla, SharedString};

use crate::clipboard::{matches_query, ocr_index, Content, Entry, Picture};
use crate::i18n::t;
use crate::secrets;

/// Cuánto texto se pinta en la fila; el resto solo sirve para buscar.
const PREVIEW_CHARS: usize = 240;
/// Cuántas imágenes y colores, y cuántos textos, se piden de entrada; al
/// acercarse al final se pide otro tanto. El historial no tiene tope.
pub const STRIP_PAGE: usize = 40;
pub const LIST_PAGE: usize = 120;

/// Qué se está mirando del historial.
#[derive(Clone, PartialEq)]
pub struct View {
    /// Lo buscado, ya plegado y sin espacios a los lados.
    pub query: String,
    /// Con la tira (imágenes y colores).
    pub strip: bool,
    /// Con la lista (textos).
    pub list: bool,
    pub favorites: bool,
}

impl View {
    /// Todo, sin buscar: lo que se ve al abrir.
    pub fn home() -> Self {
        Self { query: String::new(), strip: true, list: true, favorites: false }
    }
}

/// Lo que cabe en los límites pedidos: primero la tira, después los textos sin
/// fijar y al final los fijados, cada grupo del más nuevo al más viejo.
pub struct Page {
    pub entries: Vec<Entry>,
    pub more_strip: bool,
    pub more_list: bool,
}

/// Cambia cuando alguien escribe el historial (la base o, una versión anterior
/// de Atic, `history.json`).
#[derive(Clone, Copy, PartialEq)]
pub struct Stamp([Option<(SystemTime, u64)>; 3]);

/// `%APPDATA%\ciat\atic\data\clipboard`, o `ATIC_CLIPBOARD_DIR` para apuntar a
/// otra copia.
pub fn dir() -> Option<PathBuf> {
    if let Some(dir) = demo_dir() {
        return Some(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os("ATIC_CLIPBOARD_DIR") {
        return Some(PathBuf::from(dir));
    }
    Some(crate::paths::atic_data_dir()?.join("clipboard"))
}

pub fn stamp(dir: &Path) -> Stamp {
    let of = |name: &str| {
        let meta = std::fs::metadata(dir.join(name)).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    let db = atic_clipboard::DB_FILE;
    Stamp([of(db), of(&format!("{db}-wal")), of(atic_clipboard::HISTORY_FILE)])
}

fn open(dir: &Path) -> Option<Store> {
    Store::open(dir)
        .inspect_err(|error| tracing::warn!(%error, "portapapeles: no se pudo abrir el historial"))
        .ok()
}

/// Una página de `view`. Lee el disco y hace miniaturas: fuera del hilo de la
/// UI (salvo la primera, al crear el panel).
pub fn load(dir: &Path, view: &View, strip_limit: usize, list_limit: usize) -> Option<Page> {
    let store = open(dir)?;
    let words: Vec<String> = view.query.split_whitespace().map(str::to_string).collect();
    let mut entries = Vec::new();
    let mut read = |strip: bool, pinned: Option<bool>, limit: usize| {
        let query = Query { strip: Some(strip), pinned, words: &words, ..Query::default() };
        collect(&store, &query, &view.query, limit, &mut entries)
    };
    let favorites = view.favorites.then_some(true);
    let more_strip = view.strip && read(true, favorites, strip_limit);
    let mut more_list = false;
    if view.list {
        if !view.favorites {
            more_list = read(false, Some(false), list_limit);
        }
        // Los fijados son pocos: van todos.
        read(false, Some(true), usize::MAX);
    }
    Some(Page { entries, more_strip, more_list })
}

/// Las `count` últimas copiadas.
pub fn latest(dir: &Path, count: usize) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(store) = open(dir) {
        collect(&store, &Query::default(), "", count, &mut entries);
    }
    entries
}

/// Suma a `entries` hasta `limit` de lo que calza; `true` si quedó algo afuera.
fn collect(store: &Store, query: &Query, search: &str, limit: usize, entries: &mut Vec<Entry>) -> bool {
    let (mut found, mut more) = (0, false);
    let read = store.scan(query, |item| {
        if !search.is_empty() && !found_in(&item, search) {
            return true;
        }
        if found == limit {
            more = true;
            return false;
        }
        if let Some(entry) = entry(entries.len(), item) {
            entries.push(entry);
            found += 1;
        }
        true
    });
    if let Err(error) = read {
        tracing::warn!(%error, "portapapeles: no se pudo leer el historial");
    }
    more
}

/// ¿Calza con la búsqueda? En una imagen cuenta lo que dice. Con los secretos
/// ocultos: una clave no se encuentra por su valor.
fn found_in(item: &ClipboardItem, query: &str) -> bool {
    let mut raw = item.text.clone().unwrap_or_else(|| item.preview.clone());
    if item.kind == ClipboardKind::Image {
        if let Some(text) = ocr_key(item).and_then(|key| ocr_index::text(&key)) {
            raw.push('\n');
            raw.push_str(&text);
        }
    }
    // Ocultar es lo caro: solo en lo que ya calzó tal cual.
    matches_query(&fold(&raw), query) && matches_query(&fold(&secrets::mask(&raw).0), query)
}

/// La llave del texto de una imagen en `ocr_index`.
pub fn ocr_key(item: &ClipboardItem) -> Option<String> {
    let path = Path::new(item.image_path.as_deref()?);
    let file_name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let size = if item.fingerprint.trim().is_empty() { std::fs::metadata(path).ok()?.len() } else { 0 };
    Some(ocr_index::key(&item.fingerprint, &file_name, size))
}

/// Una entrada del panel. En las imágenes suma el texto ya leído o pide
/// leerlo en segundo plano.
fn entry(id: usize, item: ClipboardItem) -> Option<Entry> {
    // Esto corre en un hilo de fondo: extraer el ícono aquí no traba la UI.
    let source_icon = item
        .source_app
        .as_deref()
        .and_then(|path| crate::app_icon::icon_for(Path::new(path)));
    let ocr_key = match item.kind {
        ClipboardKind::Image => ocr_key(&item),
        ClipboardKind::Text => None,
    };
    let entry = match item.kind {
        ClipboardKind::Image => {
            let path = item.image_path?;
            let path = Path::new(&path);
            // Atic borra sus capturas por antigüedad pero el historial sigue
            // apuntándolas: sin archivo no hay nada que mostrar ni pegar.
            if !path.is_file() {
                return None;
            }
            let mut entry = Entry::new(
                id,
                item.id.into(),
                Content::Image(Picture::File(path.into())),
                &item.preview,
            );
            // Los datos de prueba no dejan miniaturas ni texto en los reales.
            let demo = demo_dir().is_some();
            if !demo {
                crate::clipboard::ensure_thumbnail(path);
            }
            if let Some(key) = ocr_key {
                match ocr_index::text(&key) {
                    Some(text) => entry.add_ocr_text(&text),
                    None if !demo => ocr_index::request(&key, path),
                    None => {}
                }
                entry.ocr_key = Some(key.into());
            }
            entry
        }
        ClipboardKind::Text => {
            let text = item.text.unwrap_or(item.preview);
            let content = match parse_color(&text) {
                Some(color) => Content::Color(text.trim().to_string().into(), color),
                None => Content::Text(text.clone().into()),
            };
            Entry::new(id, item.id.into(), content, &text)
        }
    };
    Some(Entry {
        created_ms: item.created_at_ms,
        pinned: item.pinned,
        source_icon,
        ..entry
    })
}

/// `PILL_CLIP_DEMO=muchos` (solo en debug): 50.000 ítems falsos, 5.000 de ellos
/// imágenes, en una carpeta temporal. No toca el historial real.
pub fn demo_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if !cfg!(debug_assertions) || std::env::var("PILL_CLIP_DEMO").as_deref() != Ok("muchos") {
            return None;
        }
        let dir = std::env::temp_dir().join("atic-clip-demo");
        seed_demo(&dir);
        Some(dir)
    })
    .as_deref()
}

fn seed_demo(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    let Some(mut store) = open(dir) else {
        return;
    };
    let now = atic_clipboard::now_ms();
    let items = (0..50_000u64).map(|n| {
        let mut body = format!("Copia de prueba número {n}: una línea como las que se copian a diario");
        if n % 37 == 0 {
            body = format!("#{:06x}", (n * 2654435761) % 0x1000000);
        }
        let mut item = ClipboardItem {
            id: format!("demo-{n}"),
            kind: ClipboardKind::Text,
            preview: body.chars().take(120).collect(),
            text: Some(body.clone()),
            image_path: None,
            created_at_ms: now - n * 11 * 60_000,
            pinned: n % 997 == 3,
            fingerprint: atic_clipboard::fingerprint_text(&body),
            source: "watcher".into(),
            source_app: None,
        };
        if n % 10 == 1 {
            let (w, h) = (160usize, 100usize);
            let color = [(n % 251) as u8, (n / 7 % 241) as u8, (n / 3 % 239) as u8, 255];
            let path = dir.join(format!("img-demo{n}.png"));
            if let Ok(png) = atic_clipboard::encode_png_rgba(&color.repeat(w * h), w, h) {
                let _ = std::fs::write(&path, png);
            }
            item.kind = ClipboardKind::Image;
            item.preview = crate::clipboard_owner::image_label(w, h);
            item.text = None;
            item.image_path = Some(path.to_string_lossy().into_owned());
            item.fingerprint = format!("demo-img{n}");
        }
        item
    });
    if let Err(error) = store.insert_all(items) {
        tracing::warn!(%error, "portapapeles: no se pudieron crear los datos de prueba");
    }
}

/// Espacios y saltos colapsados, como el `white-space: nowrap` de la fila.
pub fn one_line(text: &str) -> SharedString {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if out.chars().count() >= PREVIEW_CHARS {
            out.push('…');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.into()
}

/// Grupo de la lista: los separadores «Hoy», «Ayer» y «Antes».
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Day {
    Today,
    Yesterday,
    Earlier,
}

impl Day {
    pub fn label(self) -> &'static str {
        match self {
            Day::Today => t("format.dayToday"),
            Day::Yesterday => t("format.dayYesterday"),
            Day::Earlier => t("page.agents.window.older"),
        }
    }
}

fn local(created_ms: u64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(created_ms as i64).single()
}

pub fn day_of(created_ms: u64, now: DateTime<Local>) -> Day {
    match local(created_ms).map(|value| (now.date_naive() - value.date_naive()).num_days()) {
        Some(0) => Day::Today,
        Some(1) => Day::Yesterday,
        _ => Day::Earlier,
    }
}

/// La hora de la columna derecha: el grupo ya dice el día, así que hoy y ayer
/// van solo con la hora; lo anterior, con el día de la semana o la fecha.
pub fn short_when(created_ms: u64, now: DateTime<Local>) -> SharedString {
    let Some(value) = local(created_ms) else {
        return SharedString::default();
    };
    match (now.date_naive() - value.date_naive()).num_days() {
        0 | 1 => format!("{:02}:{:02}", value.hour(), value.minute()).into(),
        2..=6 => t("pill.history.weekdaysShort")
            .split(',')
            .nth(value.weekday().num_days_from_monday() as usize)
            .unwrap_or_default()
            .into(),
        _ => {
            let month = t("pill.history.monthsShort").split(',').nth(value.month0() as usize).unwrap_or_default();
            crate::i18n::tf("pill.history.dayMonth", &[("day", &value.day()), ("month", &month)]).into()
        }
    }
}

/// Un color escrito como en CSS (`parse_css_color`), para pintarlo.
pub fn parse_color(raw: &str) -> Option<Hsla> {
    Some(match atic_clipboard::parse_css_color(raw)? {
        CssColor::Rgb(value) => rgb(value).into(),
        CssColor::Hsl(h, s, l) => hsla(h, s, l, 1.),
    })
}

/// Para las entradas de prueba: imagen embebida en el binario.
pub fn embedded(bytes: &'static [u8]) -> Picture {
    Picture::Embedded(Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        bytes.to_vec(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colores_como_atic() {
        assert!(parse_color("#e85a52").is_some());
        assert!(parse_color("#abc").is_some());
        assert!(parse_color("e85a52").is_some());
        assert!(parse_color("rgb(212, 168, 75)").is_some());
        assert!(parse_color("rgb(212 168 75 / 50%)").is_some());
        assert!(parse_color("hsl(120, 50%, 40%)").is_some());
        // Sin almohadilla, solo seis dígitos: "123" es un número.
        assert!(parse_color("123").is_none());
        assert!(parse_color("rgb(300, 0, 0)").is_none());
        assert!(parse_color("Reunión el jueves").is_none());
    }

    #[test]
    fn grupos_y_horas() {
        let now = Local.with_ymd_and_hms(2026, 10, 2, 19, 0, 0).unwrap();
        let ms = |d: DateTime<Local>| d.timestamp_millis() as u64;
        let today = ms(Local.with_ymd_and_hms(2026, 10, 2, 9, 5, 0).unwrap());
        let yesterday = ms(Local.with_ymd_and_hms(2026, 10, 1, 23, 59, 0).unwrap());
        let monday = ms(Local.with_ymd_and_hms(2026, 9, 28, 8, 0, 0).unwrap());
        let old = ms(Local.with_ymd_and_hms(2026, 9, 3, 14, 30, 0).unwrap());
        assert_eq!(day_of(today, now), Day::Today);
        assert_eq!(day_of(yesterday, now), Day::Yesterday);
        assert_eq!(day_of(monday, now), Day::Earlier);
        assert_eq!(short_when(today, now), "09:05");
        assert_eq!(short_when(yesterday, now), "23:59");
        assert_eq!(short_when(monday, now), "lun");
        assert_eq!(short_when(old, now), "3 sept");
    }

    #[test]
    fn una_linea() {
        assert_eq!(one_line("  hola\n\n  mundo\t!"), "hola mundo !");
    }
}
