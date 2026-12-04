//! Letras sincronizadas del tema que suena, igual que Atic para Android
//! (`Lyrics.kt`): LRCLIB (lrclib.net), LyricsPlus (JSON con sílabas),
//! BetterLyrics (TTML de Apple Music) y NetEase Cloud Music (music.163.com,
//! con su letra por palabra, el yrc).
//!
//! Ni Windows ni las apps entregan la letra. Los cuatro servicios son
//! abiertos, sin cuenta ni clave. Se piden a la vez; gana la primera, en ese
//! orden, que traiga tiempos por palabra (la ola) y, si ninguna los trae, la
//! primera por línea. Solo viajan título, artista, disco y duración. Se apaga
//! junto con las carátulas en línea: `PILL_MEDIA_ONLINE=0`.

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Un verso: desde qué segundo suena y qué dice (vacío entre estrofas).
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub at: f32,
    pub text: String,
    /// Cuándo se canta cada palabra (LRC extendido `<mm:ss.xx>`, yrc de
    /// NetEase, sílabas de LyricsPlus o del TTML). Vacío en el LRC común: ahí
    /// no hay ola y el verso se pinta entero al llegar su tiempo.
    pub words: Vec<Word>,
}

/// Una palabra con tiempo: cuándo se empieza a cantar, en segundos de la
/// canción.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub start: f32,
    pub text: String,
}

pub type Lines = Arc<Vec<Line>>;

/// Cuánto puede diferir la duración de la versión encontrada: más allá suele
/// ser otra versión (en vivo, remix, «slowed») y la letra no calzaría.
const MAX_DURATION_OFF: f32 = 3.0;
/// Plazo de cada pedido a LyricsPlus y BetterLyrics, en segundos: si el
/// servicio está caído no se espera de más.
const PUBLIC_TIMEOUT: u32 = 6;
/// Plazo de toda la búsqueda: lo que no respondió a tiempo cuenta como falla
/// y no se recuerda.
const SEARCH_DEADLINE: Duration = Duration::from_secs(15);
/// Una sílaba que dura más que esto no es canto: los tiempos de ese verso no
/// sirven.
const MAX_SYLLABLE: f32 = 30.0;
/// Holgura entre el inicio del verso y el de sus palabras (y el final del
/// verso y la última).
const WORD_SLACK: f32 = 1.0;
/// Una letra que empieza más allá del largo del tema (más esto) es de otra
/// versión.
const MAX_OVERRUN: f32 = 5.0;

/// La letra de la pista que suena, cuando llega.
#[derive(Clone, Default)]
pub struct Slot {
    /// De qué pista es (título y artista).
    pub key: String,
    pub lines: Option<Lines>,
}

/// Lo que se le pide al hilo de letras.
pub struct Ask {
    pub key: String,
    pub title: String,
    pub artist: String,
    /// El disco que informa el reproductor (vacío si no dice): cada edición
    /// de un tema tiene sus tiempos.
    pub album: String,
    pub duration: Option<f32>,
}

/// El hilo de letras: busca una por pista, guarda lo encontrado (también lo
/// que no está, para no repreguntar) y deja en `slot` la de la última pedida.
pub fn spawn(slot: Arc<Mutex<Slot>>, on_ready: impl Fn() + Send + 'static) -> mpsc::Sender<Ask> {
    let (tx, rx) = mpsc::channel::<Ask>();
    let _ = std::thread::Builder::new().name("letras".into()).spawn(move || {
        let mut cache: HashMap<String, Option<Lines>> = HashMap::new();
        while let Ok(mut ask) = rx.recv() {
            // Si se pasaron varias pistas seguidas, solo importa la última.
            while let Ok(newer) = rx.try_recv() {
                ask = newer;
            }
            if let Ok(mut s) = slot.lock() {
                *s = Slot { key: ask.key.clone(), lines: None };
            }
            let lines = match cache.get(&ask.key) {
                Some(hit) => hit.clone(),
                None => match fetch(&ask.title, &ask.artist, &ask.album, ask.duration) {
                    Ok(found) => {
                        let found = found.map(Arc::new);
                        if std::env::var_os("PILL_DEBUG").is_some() {
                            let n = found.as_ref().map_or(0, |l| l.len());
                            let timed = found.as_ref().is_some_and(|l| l.iter().any(has_word_timing));
                            eprintln!("[medios] letra «{}»: {n} versos, por palabra: {timed}", ask.title);
                        }
                        if cache.len() > 256 {
                            cache.clear();
                        }
                        cache.insert(ask.key.clone(), found.clone());
                        found
                    }
                    // Sin red o un servicio caído y los otros sin la letra: no
                    // se recuerda, para volver a preguntar la próxima vez.
                    Err(ProviderDown) => None,
                },
            };
            if let Ok(mut s) = slot.lock() {
                if s.key == ask.key {
                    s.lines = lines;
                }
            }
            on_ready();
        }
    });
    tx
}

/// Un proveedor no respondió (sin red, caído, fuera de plazo o con una
/// respuesta ilegible).
#[derive(Debug, PartialEq)]
struct ProviderDown;

/// `Ok(None)`: el proveedor respondió y no la tiene.
type Lookup = Result<Option<Vec<Line>>, ProviderDown>;

type Provider = Box<dyn FnOnce() -> Lookup + Send>;

/// Si el verso trae ola: cada palabra cantada tiene su tiempo real (una por
/// palabra del texto). Sin ellos —letra por línea, una traducción pegada que
/// botó los tiempos o una cuenta que no calza— se pinta entero.
pub fn has_word_timing(line: &Line) -> bool {
    !line.text.trim().is_empty() && !line.words.is_empty() && line.words.len() == line.text.split_whitespace().count()
}

/// Pide a todas las fuentes a la vez y elige con [`choose`], en el orden de
/// la lista. En cuanto una trae tiempos por palabra no se espera a las que
/// siguen (sus hilos terminan solos, con el plazo de su pedido).
fn fetch(title: &str, artist: &str, album: &str, duration: Option<f32>) -> Lookup {
    let clean = super::itunes::clean_title(title);
    let mut tries = vec![(title.to_string(), artist.to_string())];
    if let Some((left, right)) = title.split_once(" - ") {
        tries.push((right.to_string(), left.to_string()));
    }
    if !clean.is_empty() && clean != title.to_lowercase() {
        tries.push((clean, artist.to_string()));
    }
    let tries = Arc::new(tries);
    let album = Arc::new(album.to_string());
    let source = |run: fn(&[(String, String)], Option<f32>, &str) -> Lookup| -> Provider {
        let (tries, album) = (tries.clone(), album.clone());
        Box::new(move || run(&tries, duration, &album))
    };
    let found = search_all(
        vec![source(from_lrclib), source(from_lyrics_plus), source(from_better_lyrics), source(from_netease)],
        SEARCH_DEADLINE,
    )?;
    Ok(found.map(|lines| without_title_line(without_han_notes(lines), title, artist)).filter(|lines| !lines.is_empty()))
}

/// Corre cada fuente en su hilo y revisa los resultados en orden, hasta la
/// primera con tiempos por palabra o hasta `deadline`.
fn search_all(providers: Vec<Provider>, deadline: Duration) -> Lookup {
    let (tx, rx) = mpsc::channel::<(usize, Lookup)>();
    let count = providers.len();
    for (index, provider) in providers.into_iter().enumerate() {
        let tx = tx.clone();
        let _ = std::thread::Builder::new().name("letras-fuente".into()).spawn(move || {
            let _ = tx.send((index, provider()));
        });
    }
    drop(tx);
    let until = Instant::now() + deadline;
    let mut arrived: Vec<Option<Lookup>> = (0..count).map(|_| None).collect();
    let mut seen = Vec::with_capacity(count);
    for index in 0..count {
        while arrived[index].is_none() {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok((at, result)) => arrived[at] = Some(result),
                // Fuera de plazo (o el hilo no partió): cuenta como caída.
                Err(_) => break,
            }
        }
        let result = arrived[index].take().unwrap_or(Err(ProviderDown));
        let timed = matches!(&result, Ok(Some(lines)) if lines.iter().any(has_word_timing));
        seen.push(result);
        if timed {
            break;
        }
    }
    choose(seen)
}

/// Gana la primera con tiempos por palabra; si ninguna, la primera por
/// línea. Si no hubo letra y alguna no respondió, es `Err`: «no la tiene» no
/// es lo mismo que «no pude preguntar».
fn choose(results: Vec<Lookup>) -> Lookup {
    let mut down = false;
    let mut by_line = None;
    for result in results {
        match result {
            Ok(Some(lines)) if !lines.is_empty() => {
                if lines.iter().any(has_word_timing) {
                    return Ok(Some(lines));
                }
                by_line.get_or_insert(lines);
            }
            Ok(_) => {}
            Err(ProviderDown) => down = true,
        }
    }
    match by_line {
        Some(lines) => Ok(Some(lines)),
        None if down => Err(ProviderDown),
        None => Ok(None),
    }
}

/// LRCLIB, con el título tal cual y, si no, sin los agregados de YouTube
/// («(Official Video)», «ft. …»).
fn from_lrclib(tries: &[(String, String)], duration: Option<f32>, album: &str) -> Lookup {
    let mut down = false;
    for (t, a) in tries {
        let url = format!(
            "https://lrclib.net/api/search?track_name={}&artist_name={}",
            super::itunes::encode(t),
            super::itunes::encode(a)
        );
        let Some(body) = super::itunes::fetch(&url) else {
            down = true;
            continue;
        };
        let Some(hits) = serde_json::from_slice::<serde_json::Value>(&body).ok() else {
            down = true;
            continue;
        };
        let Some(lrc) = hits.as_array().and_then(|hits| pick(hits, duration, album)) else { continue };
        let lines = without_translation(parse(&lrc));
        if !lines.is_empty() {
            return Ok(Some(lines));
        }
    }
    if down { Err(ProviderDown) } else { Ok(None) }
}

/// Un servicio que contesta con un código cuando no tiene el tema: 404 (no
/// está) y 401/403 (BetterLyrics pide clave solo para lo que no tiene en
/// caché) son «sin letra»; otro error es una falla.
fn fetch_or_missing(url: &str) -> Result<Option<Vec<u8>>, ProviderDown> {
    match super::itunes::fetch_status(url, PUBLIC_TIMEOUT) {
        Some((200..=299, body)) => Ok(Some(body)),
        Some((401 | 403 | 404, _)) => Ok(None),
        _ => Err(ProviderDown),
    }
}

/// LyricsPlus (binimum): reúne Apple, Musixmatch y otros, con sílabas por
/// verso.
fn from_lyrics_plus(tries: &[(String, String)], duration: Option<f32>, album: &str) -> Lookup {
    let mut down = false;
    for (t, a) in tries {
        let mut url = format!(
            "https://lyricsplus.binimum.org/v2/lyrics/get?title={}&artist={}",
            super::itunes::encode(t),
            super::itunes::encode(a)
        );
        if !album.trim().is_empty() {
            url += &format!("&album={}", super::itunes::encode(album));
        }
        if let Some(d) = duration {
            url += &format!("&duration={}", d.round() as i64);
        }
        match fetch_or_missing(&url) {
            Ok(Some(body)) => {
                let lines = parse_lyrics_plus(&body, duration);
                if !lines.is_empty() {
                    return Ok(Some(lines));
                }
            }
            Ok(None) => {}
            Err(ProviderDown) => down = true,
        }
    }
    if down { Err(ProviderDown) } else { Ok(None) }
}

/// BetterLyrics: el TTML de Apple Music dentro de un JSON `{"ttml": "…"}`.
fn from_better_lyrics(tries: &[(String, String)], duration: Option<f32>, album: &str) -> Lookup {
    let mut down = false;
    for (t, a) in tries {
        let mut url = format!(
            "https://lyrics-api.boidu.dev/getLyrics?s={}&a={}",
            super::itunes::encode(t),
            super::itunes::encode(a)
        );
        if !album.trim().is_empty() {
            url += &format!("&al={}", super::itunes::encode(album));
        }
        if let Some(d) = duration {
            url += &format!("&d={}", d.round() as i64);
        }
        match fetch_or_missing(&url) {
            Ok(Some(body)) => {
                let ttml = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("ttml").and_then(|t| t.as_str()).map(str::to_string))
                    .unwrap_or_default();
                if ttml.trim().is_empty() {
                    continue;
                }
                let lines = parse_ttml(&ttml, duration);
                if !lines.is_empty() {
                    return Ok(Some(lines));
                }
            }
            Ok(None) => {}
            Err(ProviderDown) => down = true,
        }
    }
    if down { Err(ProviderDown) } else { Ok(None) }
}

/// Cuántas letras de NetEase se piden como mucho por tema.
const NETEASE_TRIES: usize = 3;

/// NetEase: se busca «tema artista», se eligen los que calzan y se pide la
/// letra con tiempos por palabra (yrc) de cada uno. La primera con tiempos
/// reales gana: un mismo tema tiene varias versiones y no todas traen yrc.
/// Sin yrc en ninguna, la mejor por línea.
fn from_netease(tries: &[(String, String)], duration: Option<f32>, album: &str) -> Lookup {
    let mut down = false;
    for (t, a) in tries {
        // Sin «(Official Video)» y compañía, que confunden la búsqueda.
        let url = format!(
            "https://music.163.com/api/search/get?type=1&limit=10&s={}",
            super::itunes::encode(&format!("{} {a}", super::itunes::clean_title(t)))
        );
        let Some(body) = super::itunes::fetch(&url) else {
            down = true;
            continue;
        };
        let Some(found) = serde_json::from_slice::<serde_json::Value>(&body).ok() else {
            down = true;
            continue;
        };
        let Some(songs) = found.pointer("/result/songs").and_then(|s| s.as_array()) else { continue };
        let mut plain: Vec<Line> = Vec::new();
        for id in netease_matches(songs, t, a, duration, album).into_iter().take(NETEASE_TRIES) {
            let url = format!("https://music.163.com/api/song/lyric/v1?id={id}&lv=1&yv=1");
            let Some(body) = super::itunes::fetch(&url) else {
                down = true;
                continue;
            };
            let Ok(lyric) = serde_json::from_slice::<serde_json::Value>(&body) else {
                down = true;
                continue;
            };
            let text = |at: &str| lyric.pointer(at).and_then(|l| l.as_str()).unwrap_or_default().to_string();
            let sung = netease_clean(parse_yrc(&text("/yrc/lyric")));
            if sung.iter().any(|l| !l.words.is_empty() && !l.text.trim().is_empty()) {
                return Ok(Some(sung));
            }
            if plain.is_empty() {
                // El `lrc` del v1 trae las mismas líneas de antes mezcladas
                // con créditos en JSON (`{"t":…}`): el parser las ignora.
                let lines = without_translation(netease_clean(parse(&text("/lrc/lyric"))));
                if lines.iter().any(|l| !l.text.trim().is_empty()) {
                    plain = lines;
                }
            }
        }
        if !plain.is_empty() {
            return Ok(Some(plain));
        }
    }
    if down { Err(ProviderDown) } else { Ok(None) }
}

/// ¿Es el mismo disco? Sin «(2011 Remaster)» ni «[Deluxe]», mayúsculas ni
/// tildes.
fn same_album(found: &str, ours: &str) -> bool {
    let a = super::itunes::clean_title(found);
    let b = super::itunes::clean_title(ours);
    !a.is_empty() && !b.is_empty() && (a == b || a.starts_with(&format!("{b} ")) || b.starts_with(&format!("{a} ")))
}

/// Los ids de NetEase cuyo título limpio es el nuestro y que comparten un
/// artista, dentro del margen de duración. Primero los del mismo disco que
/// suena (cada grabación tiene sus tiempos), después el nombre idéntico al
/// nuestro, después el que no trae agregados (una «(Versión Portugués)» puede
/// durar casi lo mismo) y, a igual nombre, la duración más cercana.
fn netease_matches(songs: &[serde_json::Value], title: &str, artist: &str, duration: Option<f32>, album: &str) -> Vec<u64> {
    let want = super::itunes::clean_title(title);
    let ours = super::itunes::clean_title(artist);
    if want.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, u8, f32, u64)> = Vec::new();
    for song in songs {
        let name = song.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        if super::itunes::clean_title(name) != want {
            continue;
        }
        let same_artist = song.get("artists").and_then(|a| a.as_array()).is_some_and(|artists| {
            artists.iter().any(|artist| {
                let theirs = super::itunes::clean_title(artist.get("name").and_then(|n| n.as_str()).unwrap_or_default());
                !theirs.is_empty() && (ours.contains(&theirs) || theirs.contains(&ours))
            })
        });
        if !same_artist {
            continue;
        }
        let got = song.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) as f32 / 1000.0;
        let off = match duration {
            Some(want) if got > 0.0 => (want - got).abs(),
            _ => 0.0,
        };
        let rank = if name.to_lowercase() == title.trim().to_lowercase() {
            0
        } else if name.contains('(') || name.contains('[') || name.contains(" - ") {
            2
        } else {
            1
        };
        let disc = song.pointer("/album/name").and_then(|n| n.as_str()).unwrap_or_default();
        let disc = if same_album(disc, album) { 0 } else { 1 };
        if let Some(id) = song.get("id").and_then(|i| i.as_u64()).filter(|_| off <= MAX_DURATION_OFF) {
            hits.push((disc, rank, off, id));
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2)));
    hits.into_iter().map(|(_, _, _, id)| id).collect()
}

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

/// NetEase pone los créditos como versos («作词 : …», «作曲 : …») y a veces
/// rótulos sueltos («[Verso 1: …]»); «纯音乐» es instrumental, sin letra.
fn netease_clean(lines: Vec<Line>) -> Vec<Line> {
    if lines.iter().any(|l| l.text.starts_with("纯音乐")) {
        return Vec::new();
    }
    let credit = |text: &str| {
        let han = text.chars().take_while(|&c| is_han(c)).count();
        (1..=6).contains(&han)
            && text.chars().skip(han).find(|c| !c.is_whitespace()).is_some_and(|c| c == ':' || c == '：')
    };
    lines
        .into_iter()
        .filter(|l| !credit(&l.text) && !(l.text.starts_with('[') && l.text.ends_with(']')))
        .collect()
}

/// Las fuentes chinas (NetEase, QQ Music vía LyricsPlus) anotan en chino
/// entre paréntesis el nombre del artista («The Smiths (史密斯乐团)»): no se
/// canta. Se quitan esos paréntesis de una letra que no es en chino (la
/// mayoría de sus versos sin caracteres chinos). Un verso que cambia pierde
/// sus tiempos por palabra, que eran del texto con la nota.
fn without_han_notes(lines: Vec<Line>) -> Vec<Line> {
    let sung = lines.iter().filter(|l| !l.text.trim().is_empty()).count();
    let chinese = lines.iter().filter(|l| l.text.chars().any(is_han)).count();
    if sung == 0 || chinese * 2 >= sung {
        return lines;
    }
    lines
        .into_iter()
        .map(|line| {
            let text = strip_han_parens(&line.text);
            if text == line.text {
                line
            } else {
                Line { at: line.at, text, words: Vec::new() }
            }
        })
        .collect()
}

/// El texto sin los `(…)` o `（…）` que traen chino y ninguna letra latina.
fn strip_han_parens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(['(', '（']) {
        let after = &rest[open..];
        let open_len = after.chars().next().map_or(1, char::len_utf8);
        let Some(close) = after[open_len..].find([')', '）']) else { break };
        let inside = &after[open_len..open_len + close];
        let close_len = after[open_len + close..].chars().next().map_or(1, char::len_utf8);
        let end = open + open_len + close + close_len;
        if inside.chars().any(is_han) && !inside.chars().any(|c| c.is_ascii_alphabetic()) {
            out.push_str(&rest[..open]);
        } else {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Hay letras que traen de verso el nombre del tema, «Tema - Artista» (así
/// parten las de NetEase y QQ Music, a veces con el artista en chino: «Heaven Knows
/// I'm Miserable Now - The Smiths (史密斯乐团)»). No se canta: se quita. Vale
/// si un lado es el título y el otro el artista, o si es el título y está
/// entre los dos primeros versos (el artista puede venir traducido).
pub fn without_title_line(lines: Vec<Line>, title: &str, artist: &str) -> Vec<Line> {
    let clean = super::itunes::clean_title;
    let want = clean(title);
    let ours = clean(artist);
    if want.is_empty() {
        return lines;
    }
    let overlaps = |a: &str, b: &str| !a.is_empty() && !b.is_empty() && (a.contains(b) || b.contains(a));
    let mut sung = 0;
    lines
        .into_iter()
        .filter(|line| {
            if line.text.trim().is_empty() {
                return true;
            }
            sung += 1;
            let Some((left, right)) = line.text.split_once(" - ") else { return true };
            let (left, right) = (clean(left), clean(right));
            let named = (left == want && (overlaps(&right, &ours) || sung <= 2)) || (right == want && overlaps(&left, &ours));
            !named
        })
        .collect()
}

/// La versión con letra sincronizada del mismo disco que suena, si hay; si
/// no, la de duración más parecida. Un mismo tema sale en varios discos
/// (original, remaster, recopilación) y en cada uno la voz entra en otro
/// segundo: con la de otro disco la letra iba corrida.
fn pick(hits: &[serde_json::Value], duration: Option<f32>, album: &str) -> Option<String> {
    hits.iter()
        .filter_map(|hit| {
            let lrc = hit.get("syncedLyrics")?.as_str()?.trim();
            if lrc.is_empty() {
                return None;
            }
            let got = hit.get("duration").and_then(|d| d.as_f64()).map(|d| d as f32);
            let off = match (duration, got) {
                (Some(want), Some(got)) => (want - got).abs(),
                _ => 0.0,
            };
            let found = hit.get("albumName").and_then(|a| a.as_str()).unwrap_or_default();
            let disc = if same_album(found, album) { 0 } else { 1 };
            (off <= MAX_DURATION_OFF).then(|| (disc, off, lrc.to_string()))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, lrc)| lrc)
}

/// LRC: una o más marcas `[mm:ss.xx]` por verso. Las etiquetas de cabecera
/// (`[ar:…]`) no son marcas y se ignoran; `[offset:+500]` adelanta la letra
/// 500 ms. Las marcas por palabra del LRC extendido (`<mm:ss.xx>`) se guardan
/// como tiempos por palabra y el texto queda limpio para pintarlo.
pub fn parse(lrc: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for raw in lrc.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(body) = rest.strip_prefix('[') {
            let Some(close) = body.find(']') else { break };
            let Some(at) = stamp(&body[..close]) else { break };
            stamps.push(at);
            rest = body[close + 1..].trim_start();
        }
        let text = without_word_stamps(rest);
        lines.extend(stamps.into_iter().map(|at| Line { at, text: text.clone(), words: word_starts(rest, at) }));
    }
    let offset = lrc.lines().find_map(offset_tag).unwrap_or(0.0);
    if offset != 0.0 {
        for line in &mut lines {
            line.at = (line.at - offset).max(0.0);
            for word in &mut line.words {
                word.start = (word.start - offset).max(0.0);
            }
        }
    }
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    lines
}

/// `[offset:+500]` en segundos (positivo: la letra va antes).
fn offset_tag(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    let body = raw.strip_prefix('[')?;
    let (tag, rest) = body.split_once(':')?;
    if !tag.trim().eq_ignore_ascii_case("offset") {
        return None;
    }
    let ms: i64 = rest.split(']').next()?.trim().trim_start_matches('+').parse().ok()?;
    Some(ms as f32 / 1000.0)
}

/// El yrc de NetEase (`lyric/v1` con `yv=1`): cada verso trae cuándo se canta
/// cada palabra, `[verso,largo](palabra,pedazo,0)palabra…`, en ms. Las líneas
/// JSON de créditos (`{"t":…}`) no son versos y se ignoran.
///
/// El texto se arma pegando los pedazos: si se cortó una palabra en dos
/// («how» + «to») se pone el espacio que falta; la puntuación pegada («love»
/// + «,») y el chino o japonés, que no usan espacios, quedan tal cual. Cada
/// palabra cantada queda con el inicio de su primer pedazo.
pub fn parse_yrc(yrc: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for raw in yrc.lines() {
        let raw = raw.trim();
        let Some(head) = raw.strip_prefix('[') else { continue };
        let Some((head, tail)) = head.split_once(']') else { continue };
        let Some((at, _)) = head.split_once(',') else { continue };
        let Ok(at) = at.trim().parse::<u64>() else { continue };
        // Cada letra del texto con el inicio de su pedazo.
        let mut text = String::new();
        let mut when: Vec<f32> = Vec::new();
        for (word_at, piece) in yrc_pieces(tail) {
            if let (Some(before), Some(after)) = (text.chars().last(), piece.chars().next()) {
                if missing_space(before, after) {
                    text.push(' ');
                    when.push(word_at);
                }
            }
            for c in piece.chars() {
                text.push(c);
                when.push(word_at);
            }
        }
        let chars: Vec<char> = text.chars().collect();
        let mut words = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < chars.len() && !chars[j].is_whitespace() {
                j += 1;
            }
            words.push(Word { start: when[i], text: chars[i..j].iter().collect() });
            i = j;
        }
        out.push(Line { at: at as f32 / 1000.0, text, words });
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// Los pedazos de un verso del yrc: `(inicio,largo,0)texto`, con el inicio en
/// segundos.
fn yrc_pieces(tail: &str) -> Vec<(f32, &str)> {
    let mut marks: Vec<(usize, usize, f32)> = Vec::new();
    let mut from = 0;
    while let Some(open) = tail[from..].find('(').map(|o| from + o) {
        let Some(close) = tail[open..].find(')').map(|c| open + c) else { break };
        let parts: Vec<&str> = tail[open + 1..close].split(',').collect();
        match (parts.len(), parts.first().and_then(|p| p.parse::<u64>().ok())) {
            (3, Some(start)) if parts[1..].iter().all(|p| p.parse::<u64>().is_ok()) => {
                marks.push((open, close + 1, start as f32 / 1000.0));
            }
            // Un paréntesis del texto («(oh») no es marca: se sigue desde él.
            _ => {
                from = open + 1;
                continue;
            }
        }
        from = close + 1;
    }
    marks
        .iter()
        .enumerate()
        .map(|(i, &(_, end, start))| {
            let next = marks.get(i + 1).map_or(tail.len(), |m| m.0);
            (start, &tail[end..next])
        })
        .collect()
}

/// Si juntar dos pedazos del yrc pegaría dos letras o dígitos ASCII: es una
/// palabra cortada en dos y falta un espacio entremedio. Lo demás
/// (puntuación, tildes, chino) se pega tal cual viene.
fn missing_space(before: char, after: char) -> bool {
    before.is_ascii_alphanumeric() && after.is_ascii_alphanumeric()
}

/// Hay letras subidas con la traducción en el mismo verso: «original^
/// traducción» (NUEVAYoL en LRCLIB) o con «;». Si así viene la mayoría de
/// los versos, queda el original; un «;» de puntuación en algunos versos no
/// alcanza para tocarla. Igual que `Lyrics.withoutTranslation` del celular.
pub fn without_translation(lines: Vec<Line>) -> Vec<Line> {
    let sung = lines.iter().filter(|l| !l.text.trim().is_empty()).count();
    if sung == 0 {
        return lines;
    }
    for sep in ['^', ';'] {
        let split = |text: &str| {
            let (original, translation) = text.split_once(sep)?;
            let (original, translation) = (original.trim(), translation.trim());
            (!original.is_empty() && !translation.is_empty()).then(|| original.to_string())
        };
        if lines.iter().filter(|l| split(&l.text).is_some()).count() * 2 > sung {
            return lines
                .into_iter()
                .map(|l| {
                    let text = split(&l.text).unwrap_or(l.text.clone());
                    // Los tiempos por palabra son del texto tal cual viene:
                    // si se le sacó la traducción, ya no calzan.
                    let words = if text == l.text { l.words } else { Vec::new() };
                    Line { text, at: l.at, words }
                })
                .collect();
        }
    }
    lines
}

/// Un pedazo de palabra con su ataque y duración, en segundos, como lo traen
/// LyricsPlus y el TTML.
#[derive(Clone, Debug, PartialEq)]
struct Syllable {
    start: f32,
    duration: f32,
    text: String,
}

/// LyricsPlus v2: `lyrics[{time, duration, text, syllabus[{time, duration,
/// text}]}]`, todo en ms. Las sílabas de fondo (`isBackground`) se saltan: se
/// cantan encima de la voz principal y romperían el orden de los tiempos.
fn parse_lyrics_plus(body: &[u8], duration: Option<f32>) -> Vec<Line> {
    let Ok(found) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    let Some(entries) = found.get("lyrics").and_then(|l| l.as_array()) else { return Vec::new() };
    let ms = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_f64()).map(|v| v as f32 / 1000.0);
    let mut out = Vec::new();
    for entry in entries {
        let Some(at) = ms(entry.get("time")).filter(|at| *at >= 0.0) else { continue };
        let end = ms(entry.get("duration")).filter(|d| *d > 0.0).map(|d| at + d);
        let plain = entry.get("text").and_then(|t| t.as_str()).unwrap_or_default();
        let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        let syllables: Vec<Syllable> = entry
            .get("syllabus")
            .and_then(|s| s.as_array())
            .map(|parts| {
                parts
                    .iter()
                    .filter(|part| !part.get("isBackground").and_then(|b| b.as_bool()).unwrap_or(false))
                    .filter_map(|part| {
                        let start = ms(part.get("time")).filter(|s| *s >= 0.0)?;
                        Some(Syllable {
                            start,
                            duration: ms(part.get("duration")).unwrap_or(0.0),
                            text: part.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let timed = (!syllables.is_empty()).then(|| line_from_syllables(at, end, &syllables));
        out.push(match timed {
            Some(line) if !line.text.trim().is_empty() => line,
            _ => Line { at, text: plain, words: Vec::new() },
        });
    }
    accept_remote(out, duration)
}

/// BetterLyrics: TTML de Apple Music. Cada `<p begin end>` es un verso; sus
/// `<span begin end>` son las palabras o sílabas (los espacios entre `span`
/// marcan dónde termina una palabra). Un `<p>` sin `span` es un verso por
/// línea. Se saltan los `span` de fondo (`x-bg`), traducción y romanización.
fn parse_ttml(ttml: &str, duration: Option<f32>) -> Vec<Line> {
    let Some(root) = xml::parse(ttml) else { return Vec::new() };
    let mut paragraphs = Vec::new();
    root.find_all("p", &mut paragraphs);
    let mut out = Vec::new();
    for p in paragraphs {
        let mut syllables = Vec::new();
        let mut loose = String::new();
        collect_ttml(p, &mut syllables, &mut loose);
        let Some(at) = ttml_time(p.attr("begin")).or_else(|| syllables.first().map(|s| s.start)) else { continue };
        let end = ttml_time(p.attr("end"));
        let timed = (!syllables.is_empty()).then(|| line_from_syllables(at, end, &syllables));
        out.push(match timed {
            Some(line) if !line.text.trim().is_empty() => line,
            _ => Line { at, text: loose.split_whitespace().collect::<Vec<_>>().join(" "), words: Vec::new() },
        });
    }
    out.retain(|l| !l.text.trim().is_empty());
    accept_remote(out, duration)
}

const TTML_SKIPPED_ROLES: [&str; 3] = ["x-bg", "x-translation", "x-roman"];

fn collect_ttml(parent: &xml::Element, syllables: &mut Vec<Syllable>, loose: &mut String) {
    for child in &parent.children {
        match child {
            xml::Node::Element(el) if el.local_name() == "span" => {
                let role = el.attr("ttm:role").or_else(|| el.attr("role")).unwrap_or_default();
                if TTML_SKIPPED_ROLES.contains(&role) {
                    continue;
                }
                match ttml_time(el.attr("begin")) {
                    Some(start) => {
                        let duration = ttml_time(el.attr("end")).map_or(0.0, |end| (end - start).max(0.0));
                        syllables.push(Syllable { start, duration, text: el.text() });
                    }
                    None => collect_ttml(el, syllables, loose),
                }
            }
            xml::Node::Element(el) if el.local_name() == "br" => add_ttml_text(" ", syllables, loose),
            xml::Node::Element(_) => {}
            xml::Node::Text(text) => add_ttml_text(text, syllables, loose),
        }
    }
}

/// Un espacio entre dos `span` cierra la palabra: queda pegado a la sílaba
/// anterior.
fn add_ttml_text(text: &str, syllables: &mut [Syllable], loose: &mut String) {
    match syllables.last_mut() {
        None => loose.push_str(text),
        Some(last) => {
            if text.starts_with(char::is_whitespace) && !last.text.ends_with(char::is_whitespace) {
                last.text.push(' ');
            }
        }
    }
}

/// Un tiempo de TTML en segundos: `mm:ss.fff`, `hh:mm:ss.fff`, `ss.fff` o con
/// unidad (`1.5s`, `500ms`). `None` si no se entiende o es negativo.
fn ttml_time(raw: Option<&str>) -> Option<f32> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    let number = |s: &str| s.parse::<f64>().ok();
    let seconds = if let Some(ms) = value.strip_suffix("ms") {
        number(ms)? / 1000.0
    } else if let Some(h) = value.strip_suffix('h') {
        number(h)? * 3600.0
    } else if let Some(m) = value.strip_suffix('m') {
        number(m)? * 60.0
    } else if let Some(s) = value.strip_suffix('s') {
        number(s)?
    } else if value.contains(':') {
        let parts: Vec<&str> = value.split(':').collect();
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        parts.iter().try_fold(0.0, |acc, part| Some(acc * 60.0 + number(part)?))?
    } else {
        number(value)?
    };
    (seconds.is_finite() && seconds >= 0.0).then_some(seconds as f32)
}

/// Un verso a partir de sus sílabas. Una sílaba sin espacio al final sigue en
/// la palabra de la siguiente («emp» + «ty»); cada palabra queda con el
/// ataque de su primera sílaba, como pide la ola (una por palabra del texto).
/// Si los tiempos no son creíbles —desordenados, fuera del verso, una sílaba
/// eterna, todos iguales— el verso queda sin tiempos por palabra.
fn line_from_syllables(line_at: f32, line_end: Option<f32>, syllables: &[Syllable]) -> Line {
    let mut words: Vec<(f32, String)> = Vec::new();
    let mut continues_word = false;
    for s in syllables {
        if s.text.trim().is_empty() {
            continues_word = false;
            continue;
        }
        let piece = s.text.trim();
        match words.last_mut() {
            Some(last) if continues_word && !s.text.starts_with(char::is_whitespace) => last.1.push_str(piece),
            _ => words.push((s.start, piece.to_string())),
        }
        continues_word = !s.text.ends_with(char::is_whitespace);
    }
    let text = words.iter().map(|(_, w)| w.as_str()).collect::<Vec<_>>().join(" ");
    let starts: Vec<f32> = words.iter().map(|(at, _)| *at).collect();
    let coherent = !words.is_empty()
        && words.iter().all(|(_, w)| !w.contains(char::is_whitespace))
        && syllables.iter().all(|s| (0.0..=MAX_SYLLABLE).contains(&s.duration))
        && starts.windows(2).all(|pair| pair[0] <= pair[1])
        && starts[0] >= line_at - WORD_SLACK
        && line_end.is_none_or(|end| starts[starts.len() - 1] <= end + WORD_SLACK)
        && (words.len() == 1 || starts[0] != starts[starts.len() - 1]);
    if !coherent {
        return Line { at: line_at, text, words: Vec::new() };
    }
    let words = words.into_iter().map(|(at, text)| Word { start: at.max(line_at), text }).collect();
    Line { at: line_at, text, words }
}

/// Lo último que se mira de una letra de un servicio público: ordenada; sin
/// letra si no quedó ningún verso cantado, si todos caen en el mismo segundo
/// (sin sincronizar) o si empieza más allá del largo del tema (otra versión).
/// Si menos de la mitad de los versos trae tiempos por palabra creíbles, no
/// se usa ninguno: la ola a medias es peor que la línea.
fn accept_remote(mut lines: Vec<Line>, duration: Option<f32>) -> Vec<Line> {
    lines.sort_by(|a, b| a.at.total_cmp(&b.at));
    let sung: Vec<&Line> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    let Some(last) = sung.last() else { return Vec::new() };
    if sung.len() > 1 && sung.iter().all(|l| l.at == sung[0].at) {
        return Vec::new();
    }
    if duration.is_some_and(|d| last.at > d + MAX_OVERRUN) {
        return Vec::new();
    }
    let timed = sung.iter().filter(|l| has_word_timing(l)).count();
    if timed * 2 < sung.len() {
        for line in &mut lines {
            line.words.clear();
        }
    }
    lines
}

/// Lo justo de XML para leer el TTML de BetterLyrics: elementos, atributos,
/// texto y las entidades comunes. Sin DTD ni entidades externas.
mod xml {
    pub enum Node {
        Element(Element),
        Text(String),
    }

    pub struct Element {
        pub name: String,
        pub attrs: Vec<(String, String)>,
        pub children: Vec<Node>,
    }

    impl Element {
        /// El nombre sin el prefijo del espacio de nombres (`tt:p` → `p`).
        pub fn local_name(&self) -> &str {
            self.name.rsplit(':').next().unwrap_or(&self.name)
        }

        pub fn attr(&self, name: &str) -> Option<&str> {
            self.attrs.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
        }

        /// Todo el texto de adentro, en orden.
        pub fn text(&self) -> String {
            let mut out = String::new();
            for child in &self.children {
                match child {
                    Node::Text(text) => out.push_str(text),
                    Node::Element(el) => out.push_str(&el.text()),
                }
            }
            out
        }

        /// Los elementos que se llaman `name` (sin prefijo), en orden de
        /// documento, sin entrar en los que ya calzaron.
        pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
            for child in &self.children {
                if let Node::Element(el) = child {
                    if el.local_name() == name {
                        out.push(el);
                    } else {
                        el.find_all(name, out);
                    }
                }
            }
        }
    }

    /// El documento bajo un elemento raíz sin nombre. `None` si está mal
    /// cerrado.
    pub fn parse(source: &str) -> Option<Element> {
        let mut stack = vec![Element { name: String::new(), attrs: Vec::new(), children: Vec::new() }];
        let mut rest = source;
        while !rest.is_empty() {
            let Some(open) = rest.find('<') else {
                push_text(&mut stack, rest);
                break;
            };
            push_text(&mut stack, &rest[..open]);
            rest = &rest[open..];
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                let end = body.find("]]>")?;
                stack.last_mut()?.children.push(Node::Text(body[..end].to_string()));
                rest = &body[end + 3..];
            } else if let Some(body) = rest.strip_prefix("<!--") {
                rest = &body[body.find("-->")? + 3..];
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                rest = &rest[rest.find('>')? + 1..];
            } else if let Some(body) = rest.strip_prefix("</") {
                let end = body.find('>')?;
                let done = stack.pop()?;
                if done.name != body[..end].trim() || stack.is_empty() {
                    return None;
                }
                stack.last_mut()?.children.push(Node::Element(done));
                rest = &body[end + 1..];
            } else {
                let end = tag_end(rest)?;
                let inner = &rest[1..end];
                let (inner, closed) = match inner.strip_suffix('/') {
                    Some(inner) => (inner, true),
                    None => (inner, false),
                };
                let element = start_tag(inner)?;
                if closed {
                    stack.last_mut()?.children.push(Node::Element(element));
                } else {
                    stack.push(element);
                }
                rest = &rest[end + 1..];
            }
        }
        (stack.len() == 1).then(|| stack.pop()).flatten()
    }

    /// Dónde cierra la etiqueta que parte en `<`, sin cortar en un `>` dentro
    /// de un valor entre comillas.
    fn tag_end(tag: &str) -> Option<usize> {
        let mut quote = None;
        for (i, c) in tag.char_indices() {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), _) if c == q => quote = None,
                (None, '>') => return Some(i),
                _ => {}
            }
        }
        None
    }

    fn start_tag(inner: &str) -> Option<Element> {
        let inner = inner.trim();
        let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
        let name = inner[..name_end].to_string();
        if name.is_empty() {
            return None;
        }
        let mut attrs = Vec::new();
        let mut rest = inner[name_end..].trim_start();
        while !rest.is_empty() {
            let eq = rest.find('=')?;
            let key = rest[..eq].trim().to_string();
            let value = rest[eq + 1..].trim_start();
            let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let close = value[1..].find(quote)? + 1;
            attrs.push((key, decode(&value[1..close])));
            rest = value[close + 1..].trim_start();
        }
        Some(Element { name, attrs, children: Vec::new() })
    }

    fn push_text(stack: &mut [Element], text: &str) {
        if let (Some(top), false) = (stack.last_mut(), text.is_empty()) {
            top.children.push(Node::Text(decode(text)));
        }
    }

    fn decode(text: &str) -> String {
        if !text.contains('&') {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            rest = &rest[amp..];
            let Some(semi) = rest.find(';').filter(|s| *s <= 10) else {
                out.push('&');
                rest = &rest[1..];
                continue;
            };
            let entity = &rest[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                    .and_then(char::from_u32),
            };
            match decoded {
                Some(c) => {
                    out.push(c);
                    rest = &rest[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }
}

fn without_word_stamps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        match after.find('>') {
            Some(close) if stamp(&after[..close]).is_some() => {
                out.push_str(&rest[..open]);
                // La marca separa palabras aunque venga pegada a ellas.
                out.push(' ');
                rest = &after[close + 1..];
            }
            _ => {
                out.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cuándo se canta cada palabra de una línea del LRC extendido
/// (`<mm:ss.xx>palabra`), en segundos. Las etiquetas de un verso repetido
/// (`[t1][t2]palabras`) son de su primera marca; las demás copias las llevan
/// corridas a su propio inicio. Los tiempos anteriores al inicio de la línea
/// (una etiqueta que el autor pensó relativa, o una suelta) se cantan con
/// ella en vez de irse a negativo.
fn word_starts(text: &str, line_at: f32) -> Vec<Word> {
    // Los pedazos de la línea: el texto antes de la primera etiqueta (casi
    // siempre vacío, se canta con la línea) y un pedazo por etiqueta.
    let mut pieces: Vec<(Option<f32>, &str)> = Vec::new();
    let mut rest = text;
    let mut head = Some(0);
    while let Some(start) = rest.find('<') {
        let Some(close) = rest[start..].find('>') else {
            break;
        };
        let close = start + close;
        if stamp(&rest[start + 1..close]).is_none() {
            // No es un tiempo (`<3` en «a <3 b»): texto plano, se sigue
            // buscando pasado él.
            rest = &rest[close + 1..];
            continue;
        }
        if let Some(from) = head.take() {
            pieces.push((None, &text[from..text.len() - rest.len() + start]));
        }
        let at = stamp(&rest[start + 1..close]).unwrap_or(0.0);
        let after = close + 1;
        let tail = rest[after..].find('<').map(|next| after + next).unwrap_or(rest.len());
        pieces.push((Some(at), &rest[after..tail]));
        rest = &rest[tail..];
        head = None;
    }
    if pieces.is_empty() {
        return Vec::new(); // LRC común: sin etiquetas por palabra.
    }
    let min_tag = pieces.iter().filter_map(|(at, _)| *at).fold(f32::INFINITY, f32::min);
    let max_tag = pieces.iter().filter_map(|(at, _)| *at).fold(f32::NEG_INFINITY, f32::max);
    let shift_by = if line_at > max_tag { line_at - min_tag } else { 0.0 };
    let mut words = Vec::new();
    for (at, piece) in pieces {
        let at = match at {
            Some(at) if shift_by > 0.0 => at + shift_by,
            Some(at) => at.max(line_at),
            // El texto antes de la primera etiqueta se canta con la línea.
            None => line_at,
        };
        for word in piece.split_whitespace() {
            words.push(Word { start: at, text: word.to_string() });
        }
    }
    words
}

fn stamp(tag: &str) -> Option<f32> {
    let (min, sec) = tag.split_once(':')?;
    let min: f32 = min.parse().ok()?;
    let sec: f32 = sec.replacen(':', ".", 1).parse().ok()?;
    (min.is_finite() && sec.is_finite()).then_some(min * 60.0 + sec)
}

/// El verso que suena en `position` (segundos), o `None` antes del primero.
pub fn index(lines: &[Line], position: f32) -> Option<usize> {
    lines.partition_point(|l| l.at <= position).checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: Vec<Line>) -> Vec<String> {
        lines.into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn lee_lrc_con_marcas_repetidas_y_cabeceras() {
        let lines = parse("[ar:Alguien]\n[00:12.50]Hola\n[00:05.00][01:00.00]Coro\n[00:20.00]\n");
        let at: Vec<f32> = lines.iter().map(|l| l.at).collect();
        assert_eq!(at, vec![5.0, 12.5, 20.0, 60.0]);
        assert_eq!(lines[0].text, "Coro");
        assert_eq!(lines[2].text, "");
    }

    #[test]
    fn el_offset_del_lrc_adelanta_la_letra() {
        let lines = parse("[offset:+500]\n[00:10.00]<00:10.00>Hola <00:10.50>mundo\n[00:00.20]Antes");
        assert_eq!(lines[0].at, 0.0);
        assert!((lines[1].at - 9.5).abs() < 1e-4);
        assert!((lines[1].words[1].start - 10.0).abs() < 1e-4);
        let atras = parse("[offset:-1000]\n[00:10.00]Hola");
        assert!((atras[0].at - 11.0).abs() < 1e-4);
    }

    #[test]
    fn quita_las_marcas_por_palabra_del_lrc_extendido() {
        let lines = parse("[00:12.94]<00:12.94> Aí <00:13.19> que <00:13.42> ela <00:13.83> se\n[00:15.30]<00:15.30> vai, <00:15.68> é");
        assert_eq!(lines[0].text, "Aí que ela se");
        assert_eq!(lines[1].text, "vai, é");
        assert!(has_word_timing(&lines[0]));
        assert_eq!(parse("[00:01.00]a <b> c")[0].text, "a <b> c");
        assert!(parse("[00:01.00]a <b> c")[0].words.is_empty());
        // Pegadas a las palabras igual las separan.
        assert_eq!(parse("[00:01.00]<00:01.00>uno<00:01.50>dos")[0].text, "uno dos");
    }

    #[test]
    fn el_lrc_extendido_guarda_cuando_empieza_cada_palabra() {
        let lines = parse("[00:12.00]<00:12.00>Hola <00:12.50>mundo");
        assert_eq!(lines.len(), 1);
        let words = &lines[0].words;
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].text, "Hola");
        assert_eq!(words[0].start, 12.0);
        assert_eq!(words[1].text, "mundo");
        assert_eq!(words[1].start, 12.5);
        // Una línea común entre medio no trae tiempos por palabra.
        let lines = parse("[00:12.00]<00:12.00>Hola <00:12.50>mundo\n[00:15.00]otra línea");
        assert!(lines[1].words.is_empty());
        assert!(!has_word_timing(&lines[1]));
    }

    #[test]
    fn las_etiquetas_anteriores_a_la_linea_cantan_con_ella() {
        // Una etiqueta que el autor pensó relativa a la línea: no se va a
        // negativo.
        let lines = parse("[00:12.00]<00:11.00>Hola <00:12.50>mundo");
        assert_eq!(lines[0].words[0].start, 12.0);
        assert_eq!(lines[0].words[1].start, 12.5);
    }

    #[test]
    fn un_verso_repetido_corre_los_tiempos_a_cada_inicio() {
        let lines = parse("[00:12.00][00:20.00]<00:12.00>Hola <00:12.50>mundo");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].words[1].start, 12.5);
        assert_eq!(lines[1].at, 20.0);
        assert_eq!(lines[1].words[0].start, 20.0);
        assert_eq!(lines[1].words[1].start, 20.5);
    }

    #[test]
    fn el_verso_que_suena() {
        let lines = parse("[00:05.00]uno\n[00:10.00]dos");
        assert_eq!(index(&lines, 1.0), None);
        assert_eq!(index(&lines, 5.0), Some(0));
        assert_eq!(index(&lines, 9.9), Some(0));
        assert_eq!(index(&lines, 30.0), Some(1));
    }

    #[test]
    fn una_letra_con_traduccion_en_cada_verso_queda_en_el_original() {
        // Así viene NUEVAYoL en LRCLIB: original^traducción.
        let caret = parse("[00:00.12] ¡NUEVAYoL!^NEW YORK!\n[00:20.75] Si te quieres divertir^If you want to have fun");
        assert_eq!(text(without_translation(caret)), ["¡NUEVAYoL!", "Si te quieres divertir"]);

        let semicolon = parse("[00:01.00]Hola mi amor; Hello my love\n[00:02.00]Te extraño; I miss you\n[00:03.00]");
        assert_eq!(text(without_translation(semicolon)), ["Hola mi amor", "Te extraño", ""]);

        // Un «;» de puntuación en un verso no la toca.
        let normal = parse("[00:01.00]Por la mañana, café; por la tarde, ron\n[00:02.00]Otra\n[00:03.00]Más");
        assert_eq!(without_translation(normal.clone()), normal);
    }

    #[test]
    fn elige_la_version_de_duracion_mas_cercana() {
        let hits = serde_json::json!([
            { "duration": 200.0, "syncedLyrics": "[00:01.00]lejos" },
            { "duration": 181.0, "syncedLyrics": "[00:01.00]cerca" },
            { "duration": 180.0, "syncedLyrics": null },
            { "duration": 180.0, "syncedLyrics": "  " }
        ]);
        assert_eq!(pick(hits.as_array().unwrap(), Some(180.4), "").as_deref(), Some("[00:01.00]cerca"));
        assert_eq!(pick(hits.as_array().unwrap(), Some(240.0), ""), None);
    }

    #[test]
    fn prefiere_la_version_del_disco_que_suena() {
        let hits = serde_json::json!([
            { "duration": 180.0, "albumName": "Grandes éxitos", "syncedLyrics": "[00:01.00]recopilacion" },
            { "duration": 181.5, "albumName": "Hatful of Hollow", "syncedLyrics": "[00:01.00]disco" }
        ]);
        let hits = hits.as_array().unwrap();
        assert_eq!(pick(hits, Some(180.0), "Hatful of Hollow (2011 Remaster)").as_deref(), Some("[00:01.00]disco"));
        // Sin disco, la duración manda.
        assert_eq!(pick(hits, Some(180.0), "").as_deref(), Some("[00:01.00]recopilacion"));
        assert!(same_album("Hatful of Hollow [Deluxe]", "hatful of hollow"));
        assert!(!same_album("", "algo"));
    }

    fn line(text: &str) -> Vec<Line> {
        vec![Line { at: 1.0, text: text.into(), words: Vec::new() }]
    }

    fn timed(text: &str) -> Vec<Line> {
        let words = text.split_whitespace().enumerate().map(|(i, w)| Word { start: 1.0 + i as f32, text: w.into() }).collect();
        vec![Line { at: 1.0, text: text.into(), words }]
    }

    #[test]
    fn gana_la_primera_con_tiempos_por_palabra() {
        assert_eq!(choose(vec![Ok(Some(line("a"))), Ok(Some(timed("b c")))]), Ok(Some(timed("b c"))));
        // Sin tiempos por palabra en ninguna: la primera por línea.
        assert_eq!(choose(vec![Ok(None), Ok(Some(line("b"))), Ok(Some(line("c")))]), Ok(Some(line("b"))));
        assert_eq!(choose(vec![Err(ProviderDown), Ok(Some(line("b")))]), Ok(Some(line("b"))));
    }

    #[test]
    fn sin_letra_en_ninguno_es_un_no_hay_solo_si_todos_respondieron() {
        assert_eq!(choose(vec![Ok(None), Ok(None)]), Ok(None));
        // Uno caído y el otro sin la letra: no se sabe, así que no se recuerda.
        assert_eq!(choose(vec![Err(ProviderDown), Ok(None)]), Err(ProviderDown));
        assert_eq!(choose(vec![Ok(None), Err(ProviderDown)]), Err(ProviderDown));
    }

    #[test]
    fn la_busqueda_no_espera_a_las_siguientes_si_ya_hay_tiempos() {
        let lenta: Provider = Box::new(|| {
            std::thread::sleep(Duration::from_secs(5));
            Ok(Some(line("tarde")))
        });
        let started = Instant::now();
        let pronta: Provider = Box::new(|| Ok(Some(timed("ya llegó"))));
        let found = search_all(vec![pronta, lenta], Duration::from_secs(10));
        assert_eq!(found, Ok(Some(timed("ya llegó"))));
        assert!(started.elapsed() < Duration::from_secs(2));
        // Pasado el plazo, la que no respondió cuenta como caída.
        let colgada: Provider = Box::new(|| {
            std::thread::sleep(Duration::from_secs(5));
            Ok(None)
        });
        assert_eq!(search_all(vec![colgada], Duration::from_millis(50)), Err(ProviderDown));
    }

    #[test]
    fn netease_elige_el_nombre_y_artista_que_calzan() {
        let songs = serde_json::json!([
            { "id": 1, "name": "Despacito (Remix)", "duration": 229000, "artists": [{ "name": "Luis Fonsi" }] },
            { "id": 2, "name": "Despacito", "duration": 230413, "artists": [{ "name": "Luis Fonsi" }, { "name": "Daddy Yankee" }] },
            { "id": 3, "name": "Despacito", "duration": 230000, "artists": [{ "name": "Otro" }] },
            { "id": 4, "name": "Despacito", "duration": 300000, "artists": [{ "name": "Luis Fonsi" }] },
            { "id": 5, "name": "Despacito - Live", "duration": 230000, "artists": [{ "name": "Luis Fonsi" }] },
            { "id": 6, "name": "Despacito (Remix)", "duration": 230000, "artists": [{ "name": "Luis Fonsi" }], "album": { "name": "Vida" } }
        ]);
        let songs = songs.as_array().unwrap();
        // El nombre idéntico primero, luego el que trae «(Remix)»; sin otro artista,
        // otra duración ni otro título («Despacito - Live» no es «Despacito»).
        assert_eq!(netease_matches(songs, "Despacito", "Luis Fonsi", Some(230.0), ""), vec![2, 6, 1]);
        // El del disco que suena va antes que todo.
        assert_eq!(netease_matches(songs, "Despacito", "Luis Fonsi", Some(230.0), "VIDA")[0], 6);
        // Sin título limpio no hay con qué comparar.
        assert!(netease_matches(songs, "(Official Video)", "Luis Fonsi", None, "").is_empty());
    }

    #[test]
    fn netease_quita_creditos_y_rotulos_y_descarta_instrumentales() {
        let lrc = "[00:00.00]作词 : Alguien\n[00:01.00]作曲：Otro\n[00:02.00][Verso 1: X]\n[00:03.00]Hola\n[00:04.00]";
        assert_eq!(text(netease_clean(parse(lrc))), ["Hola", ""]);
        assert!(netease_clean(parse("[00:00.00]纯音乐，请欣赏\n[00:01.00]x")).is_empty());
        // Un verso que empieza con pocos caracteres chinos pero sin «:» no es un crédito.
        assert_eq!(text(netease_clean(parse("[00:01.00]我爱你 mi amor"))), ["我爱你 mi amor"]);
    }

    #[test]
    fn el_verso_de_titulo_con_el_artista_en_chino_no_se_canta() {
        // Así venía «Heaven Knows I'm Miserable Now» desde NetEase.
        let lrc = "[00:00.00]Heaven Knows I'm Miserable Now - The Smiths (史密斯乐团)\n\
                   [00:01.00]作词 : Morrissey\n\
                   [00:12.00]I was happy in the haze of a drunken hour\n\
                   [00:16.00]But heaven knows I'm miserable now (Oh)";
        let lines = without_title_line(without_han_notes(netease_clean(parse(lrc))), "Heaven Knows I'm Miserable Now", "The Smiths");
        assert_eq!(
            text(lines),
            ["I was happy in the haze of a drunken hour", "But heaven knows I'm miserable now (Oh)"]
        );
        // Con el título de YouTube y el artista traducido, igual se reconoce al principio.
        let lines = parse("[00:00.00]Heaven Knows I'm Miserable Now - 史密斯乐团\n[00:12.00]I was happy");
        assert_eq!(text(without_title_line(lines, "Heaven Knows I'm Miserable Now (2011 Remaster)", "The Smiths")), ["I was happy"]);
        // Un verso con « - » que no es el título se queda.
        let lines = parse("[00:01.00]Uno\n[00:02.00]Dos\n[00:03.00]Heaven - knows");
        assert_eq!(text(without_title_line(lines.clone(), "Heaven", "Otro")), text(lines));
    }

    #[test]
    fn el_titulo_que_trae_lyricsplus_desde_qq_music_no_se_canta() {
        // Lo que contestó LyricsPlus (fuente QQ Music) para el tema del video.
        let body = serde_json::json!({ "lyrics": [
            { "time": 0, "duration": 18580, "text": "Heaven Knows I'm Miserable Now - The Smiths (史密斯乐团)", "syllabus": [
                { "time": 0, "duration": 807, "text": "Heaven" }, { "time": 807, "duration": 807, "text": " " }, { "time": 1614, "duration": 807, "text": "Knows" }, { "time": 2421, "duration": 807, "text": " " },
                { "time": 3228, "duration": 807, "text": "I'm" }, { "time": 4035, "duration": 807, "text": " " }, { "time": 4842, "duration": 807, "text": "Miserable" }, { "time": 5649, "duration": 807, "text": " " },
                { "time": 6456, "duration": 807, "text": "Now" }, { "time": 7263, "duration": 807, "text": " " }, { "time": 8070, "duration": 807, "text": "-" }, { "time": 8877, "duration": 807, "text": " " },
                { "time": 9684, "duration": 807, "text": "The" }, { "time": 10491, "duration": 807, "text": " " }, { "time": 11298, "duration": 807, "text": "Smiths" }, { "time": 12105, "duration": 807, "text": " " },
                { "time": 12912, "duration": 807, "text": "(" }, { "time": 13719, "duration": 807, "text": "史" }, { "time": 14526, "duration": 807, "text": "密" }, { "time": 15333, "duration": 807, "text": "斯" },
                { "time": 16140, "duration": 807, "text": "乐" }, { "time": 16947, "duration": 807, "text": "团" }, { "time": 17754, "duration": 807, "text": ")" }
            ]},
            { "time": 18585, "duration": 4000, "text": "I was happy in the haze of a drunken hour", "syllabus": [
                { "time": 18585, "duration": 400, "text": "I " }, { "time": 19000, "duration": 400, "text": "was " },
                { "time": 19400, "duration": 3000, "text": "happy" }
            ]},
            { "time": 22971, "duration": 4000, "text": "But Heaven knows I'm miserable now" }
        ]});
        let lines = parse_lyrics_plus(body.to_string().as_bytes(), Some(215.0));
        let lines = without_title_line(without_han_notes(lines), "Heaven Knows I'm Miserable Now", "The Smiths");
        assert_eq!(lines[0].at, 18.585);
        assert!(lines.iter().all(|l| !l.text.contains("Smiths") && !l.text.chars().any(is_han)));
    }

    #[test]
    fn las_notas_en_chino_entre_parentesis_se_quitan_si_la_letra_no_es_en_chino() {
        let lines = parse("[00:01.00]Hello (你好) world\n[00:02.00]Bye（再见）\n[00:03.00]Stay (oh)\n[00:04.00]Más\n[00:05.00]Otra");
        assert_eq!(text(without_han_notes(lines)), ["Hello world", "Bye", "Stay (oh)", "Más", "Otra"]);
        // En una letra en chino no se toca.
        let chinese = parse("[00:01.00]我爱你 (你好)\n[00:02.00]再见");
        assert_eq!(without_han_notes(chinese.clone()), chinese);
    }

    #[test]
    fn el_yrc_de_netease_trae_cuando_se_canta_cada_palabra() {
        let yrc = "{\"t\":0,\"c\":[{\"tx\":\"作词: \"}]}\n\
                   [12000,3000](12000,400,0)I (12400,300,0)was (12700,800,0)happy\n\
                   [20000,1000](20000,500,0)love(20500,100,0),(20600,400,0)how(21000,300,0)to";
        let lines = parse_yrc(yrc);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "I was happy");
        assert_eq!(lines[0].at, 12.0);
        let starts: Vec<f32> = lines[0].words.iter().map(|w| w.start).collect();
        assert_eq!(starts, [12.0, 12.4, 12.7]);
        assert!(has_word_timing(&lines[0]));
        // La coma va pegada; «how» + «to» cortadas llevan el espacio que falta.
        assert_eq!(lines[1].text, "love,how to");
    }

    #[test]
    fn lyricsplus_arma_palabras_de_silabas_y_salta_el_fondo() {
        let body = serde_json::json!({ "lyrics": [
            { "time": 1000, "duration": 2000, "text": "empty room", "syllabus": [
                { "time": 1000, "duration": 300, "text": "emp" },
                { "time": 1300, "duration": 300, "text": "ty " },
                { "time": 1500, "duration": 300, "text": "(ooh) ", "isBackground": true },
                { "time": 1700, "duration": 400, "text": "room" }
            ]},
            { "time": 8000, "duration": 1000, "text": "solo línea" }
        ]});
        let lines = parse_lyrics_plus(body.to_string().as_bytes(), Some(10.0));
        assert_eq!(text(lines.clone()), ["empty room", "solo línea"]);
        let starts: Vec<f32> = lines[0].words.iter().map(|w| w.start).collect();
        assert_eq!(starts, [1.0, 1.7]);
        assert!(lines[1].words.is_empty());
        // Una letra que empieza pasado el largo del tema es de otra versión.
        assert!(parse_lyrics_plus(body.to_string().as_bytes(), Some(1.0)).is_empty());
    }

    #[test]
    fn los_tiempos_por_palabra_que_no_son_creibles_se_botan() {
        let s = |start: f32, duration: f32, text: &str| Syllable { start, duration, text: text.into() };
        // Desordenados.
        assert!(line_from_syllables(1.0, None, &[s(2.0, 0.2, "a "), s(1.5, 0.2, "b")]).words.is_empty());
        // Una sílaba eterna.
        assert!(line_from_syllables(1.0, None, &[s(1.0, 40.0, "a "), s(2.0, 0.2, "b")]).words.is_empty());
        // Todas al mismo tiempo.
        assert!(line_from_syllables(1.0, None, &[s(1.0, 0.2, "a "), s(1.0, 0.2, "b")]).words.is_empty());
        // Pasado el fin del verso.
        assert!(line_from_syllables(1.0, Some(2.0), &[s(1.0, 0.2, "a "), s(4.0, 0.2, "b")]).words.is_empty());
        assert_eq!(line_from_syllables(1.0, Some(3.0), &[s(1.0, 0.2, "a "), s(2.0, 0.2, "b")]).words.len(), 2);
    }

    #[test]
    fn el_ttml_de_betterlyrics_trae_palabras_y_salta_fondo_y_traduccion() {
        let ttml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><body><div>
<p begin="00:01.000" end="00:03.000"><span begin="00:01.000" end="00:01.400">Rock</span> <span begin="00:01.500" end="00:02.000">&amp;</span> <span begin="00:02.100" end="00:02.400">ro</span><span begin="00:02.400" end="00:02.900">ll</span><span ttm:role="x-bg"><span begin="00:02.5" end="00:02.8">(yeah)</span></span><span ttm:role="x-translation">traducción</span></p>
<p begin="4.5s" end="6s">Solo línea</p>
</div></body></tt>"#;
        let lines = parse_ttml(ttml, None);
        assert_eq!(text(lines.clone()), ["Rock & roll", "Solo línea"]);
        let starts: Vec<f32> = lines[0].words.iter().map(|w| w.start).collect();
        assert_eq!(starts, [1.0, 1.5, 2.1]);
        assert_eq!(lines[1].at, 4.5);
        assert!(lines[1].words.is_empty());
        assert!(parse_ttml("<tt><p>sin cerrar</tt>", None).is_empty());
    }

    #[test]
    fn los_tiempos_de_ttml() {
        assert_eq!(ttml_time(Some("01:02.500")), Some(62.5));
        assert_eq!(ttml_time(Some("1:01:02")), Some(3662.0));
        assert_eq!(ttml_time(Some("500ms")), Some(0.5));
        assert_eq!(ttml_time(Some("2.5")), Some(2.5));
        assert_eq!(ttml_time(Some("-1s")), None);
        assert_eq!(ttml_time(Some("x")), None);
        assert_eq!(ttml_time(None), None);
    }
}
