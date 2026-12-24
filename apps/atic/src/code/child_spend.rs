//! Cuánto gasta de cuota un subagente: lo que se mide de cada turno, cómo se reparte la subida
//! de una ventana cuando varios trabajaron a la vez y qué se puede estimar con eso.
//!
//! Todo aquí es puro (sin disco, red ni interfaz); lo conecta `quota_gate.rs`. No guarda
//! ningún texto de las conversaciones: solo números, el modelo y el rol.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::quota::QuotaWindow;

/// Con menos muestras que estas no se estima nada («sin datos todavía»).
pub const MIN_SAMPLES: usize = 3;
/// Puntos porcentuales de holgura: los proveedores redondean y siempre gasta alguien más.
pub const MARGIN: f64 = 2.0;
/// Cuántas muestras se guardan de un mismo modelo y en total.
const KEEP_PER_MODEL: usize = 40;
const KEEP_TOTAL: usize = 400;
/// Para calcular cuántos caben: con proveedores que redondean, un gasto de 0 no es «infinitos».
const MIN_COST: f64 = 0.5;
pub const MAX_FITS: u32 = 99;

/// La subida de cada ventana, en puntos porcentuales, por su `kind`.
pub type Rise = BTreeMap<String, f64>;
/// Lo que suele gastar un hijo en cada ventana (solo las que tienen muestras suficientes).
pub type Estimates = BTreeMap<String, Stat>;

/// Un turno de un subagente ya medido.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sample {
    /// Para no repetirla al unir lo que guardaron dos Atic.
    pub id: String,
    pub at_ms: i64,
    /// El id de la cuota (`claude`, `codex`, `cursor-agent`…).
    pub provider: String,
    /// La cuenta (vacía: la de siempre).
    pub account: String,
    /// El modelo que se pidió (vacío: el que traiga el agente) y el que de verdad usó.
    pub asked: String,
    pub model: String,
    pub role: Option<String>,
    pub duration_s: u64,
    pub tokens: Option<u64>,
    /// La subida se repartió con otros turnos de la misma cuenta.
    pub shared: bool,
    pub rise: Rise,
}

/// Las muestras guardadas, de la más vieja a la más nueva.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub samples: Vec<Sample>,
}

impl History {
    /// Une las muestras de otro historial sin repetirlas, de la más vieja a la más nueva.
    pub fn merge(&mut self, other: &History) {
        let mut all = std::mem::take(&mut self.samples);
        let known: HashSet<String> = all.iter().map(|s| s.id.clone()).collect();
        all.extend(other.samples.iter().filter(|s| !known.contains(&s.id)).cloned());
        all.sort_by_key(|s| s.at_ms);
        for sample in all {
            self.push(sample);
        }
    }

    pub fn push(&mut self, sample: Sample) {
        let same = |other: &Sample| other.provider == sample.provider && other.account == sample.account && other.asked == sample.asked;
        let mut extra = (self.samples.iter().filter(|s| same(s)).count() + 1).saturating_sub(KEEP_PER_MODEL);
        self.samples.retain(|s| {
            let drop = extra > 0 && same(s);
            extra -= usize::from(drop);
            !drop
        });
        self.samples.push(sample);
        let over = self.samples.len().saturating_sub(KEEP_TOTAL);
        self.samples.drain(..over);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub samples: usize,
    /// La mediana.
    pub typical: f64,
    /// El percentil 80.
    pub high: f64,
}

/// La cuenta como se compara: la de siempre es vacía, venga como venga.
pub fn account_key(account: Option<&str>) -> String {
    account.map(str::trim).filter(|id| *id != "default").unwrap_or_default().to_string()
}

/// El id de la cuota de un agente delegado (`delegate::backend_of`).
pub fn provider_of(backend: &str) -> &str {
    match backend {
        "cursor" => "cursor-agent",
        "antigravity" => "agy",
        other => other,
    }
}

/// El modelo como se compara. Claude se nombra por alias (`sonnet`) y contesta con el id
/// completo (`claude-sonnet-5-6`): los dos son la misma familia.
pub fn model_key(provider: &str, model: &str) -> String {
    let model = model.trim().to_lowercase();
    if model == "default" {
        return String::new();
    }
    if provider == "claude" {
        if let Some(family) = ["opus", "sonnet", "haiku", "fable"].iter().find(|family| model.contains(*family)) {
            return (*family).to_string();
        }
    }
    model
}

/// ¿Este modelo gasta de una ventana que Atic puede leer? OpenCode solo publica las de Go:
/// Zen y las claves propias cobran saldo y siguen con sus reglas (`model_spend.rs`).
pub fn metered(provider: &str, model: &str) -> bool {
    provider != "opencode" || model.starts_with("opencode-go/")
}

/// ¿La ventana `kind` le corre a este modelo? Las semanales de un modelo no frenan a otro.
pub fn window_applies(provider: &str, kind: &str, model: &str) -> bool {
    // El uso extra es plata, no un cupo que se renueve.
    if kind == "extra" || !metered(provider, model) {
        return false;
    }
    match (provider, kind) {
        ("cursor-agent", "auto") => model.is_empty() || model.contains("auto"),
        ("cursor-agent", "api") => !model.is_empty() && !model.contains("auto"),
        (_, "7dOpus") => model.contains("opus"),
        (_, "7dSonnet") => model.contains("sonnet"),
        _ => {
            let group = ["7d:", "5h:", "unknown:"].iter().find_map(|prefix| kind.strip_prefix(prefix));
            // Antigravity sin ventana conocida manda el grupo a secas.
            match group.or_else(|| (provider == "agy").then_some(kind)) {
                Some(group) => group.split('+').any(|name| model.contains(&name.to_lowercase())),
                None => true,
            }
        }
    }
}

/// Las ventanas que todavía no se reinician.
fn live(windows: &[QuotaWindow], now_ms: i64) -> impl Iterator<Item = &QuotaWindow> {
    windows.iter().filter(move |w| w.resets_at.is_none_or(|at| at > now_ms))
}

/// Cuánto subió cada ventana entre dos lecturas. La que se reinició entre medio (o bajó, que
/// en una ventana móvil es lo mismo) no dice nada.
pub fn rise_between(before: &[QuotaWindow], after: &[QuotaWindow], after_ms: i64) -> Rise {
    before
        .iter()
        .filter(|b| b.resets_at.is_none_or(|at| at > after_ms))
        .filter_map(|b| {
            let a = after.iter().find(|a| a.kind == b.kind)?;
            let rise = a.used_percent - b.used_percent;
            (rise > -0.01).then(|| (b.kind.clone(), rise.max(0.)))
        })
        .collect()
}

/// El peso y los tokens de un turno, según su `usage`. Los pesos siguen la proporción de lo
/// que cuesta cada tipo de token: leer de caché es barato y escribir la respuesta es caro.
pub fn weight(usage: &Value) -> Option<(f64, u64)> {
    let n = |field: &str| usage.get(field).and_then(Value::as_u64).unwrap_or(0);
    let (input, created, read, output) = (n("input_tokens"), n("cache_creation_input_tokens"), n("cache_read_input_tokens"), n("output_tokens"));
    let tokens = input + created + read + output;
    (tokens > 0).then(|| (input as f64 + created as f64 * 1.25 + read as f64 * 0.1 + output as f64 * 5., tokens))
}

/// Qué parte de la subida le toca a cada turno que trabajó a la vez. Solo, todo es suyo; con
/// varios hacen falta los pesos de todos, y sin ellos no se reparte (`None`).
pub fn shares(weights: &[Option<f64>]) -> Option<Vec<f64>> {
    if weights.len() == 1 {
        return Some(vec![1.]);
    }
    let all: Vec<f64> = weights.iter().copied().collect::<Option<_>>()?;
    let total: f64 = all.iter().sum();
    (total > 0.).then(|| all.iter().map(|w| w / total).collect())
}

/// Lo que suele gastar un hijo en esa cuenta. Con `model` `None` vale cualquiera; vacío, los
/// que se pidieron sin modelo.
pub fn estimate(history: &History, provider: &str, account: &str, model: Option<&str>) -> Estimates {
    let matching: Vec<&Sample> = history
        .samples
        .iter()
        .filter(|s| s.provider == provider && s.account == account)
        .filter(|s| match model {
            None => true,
            Some("") => s.asked.is_empty(),
            Some(model) => s.asked == model || s.model == model,
        })
        .collect();
    let mut values: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for sample in matching {
        for (kind, rise) in &sample.rise {
            values.entry(kind.clone()).or_default().push(*rise);
        }
    }
    values.into_iter().filter(|(_, v)| v.len() >= MIN_SAMPLES).map(|(kind, v)| (kind, stat(v))).collect()
}

fn stat(mut values: Vec<f64>) -> Stat {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    let typical = if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2. };
    let high = values[(n * 4).div_ceil(5).clamp(1, n) - 1];
    Stat { samples: n, typical, high }
}

/// No alcanza: en qué ventana, cuánto queda y hasta cuándo habría que esperar.
#[derive(Clone, Debug, PartialEq)]
pub struct Shortage {
    pub kind: String,
    pub minutes: Option<u64>,
    pub left: f64,
    pub typical: f64,
    /// Cuándo se renueva la ventana más apretada.
    pub resets_at: Option<i64>,
    /// Cuándo se renuevan todas las que faltan (`None`: alguna no lo dice).
    pub wait_until: Option<i64>,
}

/// ¿Cabe un hijo nuevo, además de lo que ya trabaja (`flying`)? Sin estimación o sin ventana
/// que leer, sí: no se bloquea a ciegas.
pub fn shortage(provider: &str, model: &str, windows: &[QuotaWindow], estimates: &Estimates, flying: &Rise, now_ms: i64) -> Option<Shortage> {
    let short: Vec<(&QuotaWindow, f64, Stat)> = live(windows, now_ms)
        .filter(|w| window_applies(provider, &w.kind, model))
        .filter_map(|w| {
            let stat = *estimates.get(&w.kind)?;
            let left = (100. - w.used_percent).max(0.);
            (flying.get(&w.kind).copied().unwrap_or(0.) + stat.high + MARGIN > left).then_some((w, left, stat))
        })
        .collect();
    let (window, left, stat) = short.iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
    let wait_until = short.iter().map(|(w, ..)| w.resets_at).collect::<Option<Vec<_>>>().and_then(|all| all.into_iter().max());
    Some(Shortage {
        kind: window.kind.clone(),
        minutes: window.minutes,
        left: *left,
        typical: stat.typical,
        resets_at: window.resets_at,
        wait_until,
    })
}

/// La ventana más apretada de una cuenta y cuántos hijos típicos caben en ella.
#[derive(Clone, Debug, PartialEq)]
pub struct Headroom {
    pub kind: String,
    pub minutes: Option<u64>,
    pub left: f64,
    pub resets_at: Option<i64>,
    pub stat: Option<Stat>,
    pub fits: Option<u32>,
}

pub fn headroom(provider: &str, model: Option<&str>, windows: &[QuotaWindow], estimates: &Estimates, flying: &Rise, now_ms: i64) -> Option<Headroom> {
    live(windows, now_ms)
        // Sin un modelo en mente (lo que se muestra de una cuenta) vale cualquier cupo.
        .filter(|w| model.map_or(w.kind != "extra", |model| window_applies(provider, &w.kind, model)))
        .map(|w| {
            let stat = estimates.get(&w.kind).copied();
            let left = (100. - w.used_percent).max(0.);
            let fits = stat.map(|stat| {
                let free = (left - MARGIN - flying.get(&w.kind).copied().unwrap_or(0.)).max(0.);
                ((free / stat.typical.max(MIN_COST)).floor() as u32).min(MAX_FITS)
            });
            Headroom { kind: w.kind.clone(), minutes: w.minutes, left, resets_at: w.resets_at, stat, fits }
        })
        // La que menos hijos deja; una sin estimar solo manda si ya casi no le queda.
        .min_by(|a, b| {
            let rank = |h: &Headroom| h.fits.unwrap_or(if h.left <= MARGIN { 0 } else { u32::MAX });
            rank(a).cmp(&rank(b)).then(a.left.total_cmp(&b.left))
        })
}

/// Cuándo vuelve a haber cuota: cuando se renueve la última de las ventanas agotadas.
pub fn exhausted_until(provider: &str, model: &str, windows: &[QuotaWindow], now_ms: i64) -> Option<(String, Option<u64>, i64)> {
    live(windows, now_ms)
        .filter(|w| window_applies(provider, &w.kind, model) && w.used_percent >= 99.)
        .filter_map(|w| Some((w.kind.clone(), w.minutes, w.resets_at?)))
        .max_by_key(|(.., at)| *at)
}

/// ¿El texto de un fallo dice que se acabó la cuota? Más estrecho que la clasificación de la
/// tarjeta de fallo: esto también mira lo que alcanzó a responder el hijo.
pub fn says_quota_is_over(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "usage limit",
        "hit your limit",
        "session limit",
        "weekly limit",
        "limit reached",
        "rate limit",
        "ratelimit",
        "too many requests",
        "quota exceeded",
        "exceeded your current quota",
        "insufficient_quota",
        "se acabó la cuota",
        "cuota agotada",
        "límite de uso",
    ]
    .iter()
    .any(|hint| text.contains(hint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn window(kind: &str, used: f64, resets_at: Option<i64>) -> QuotaWindow {
        QuotaWindow { kind: kind.into(), minutes: None, used_percent: used, resets_at }
    }

    fn sample(asked: &str, rise: &[(&str, f64)]) -> Sample {
        Sample {
            provider: "claude".into(),
            asked: asked.into(),
            model: "sonnet".into(),
            rise: rise.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            ..Default::default()
        }
    }

    fn history(rises: &[f64]) -> History {
        History { samples: rises.iter().map(|r| sample("sonnet", &[("5h", *r)])).collect() }
    }

    #[test]
    fn con_menos_de_tres_muestras_no_hay_estimacion() {
        assert!(estimate(&history(&[5., 5.]), "claude", "", Some("sonnet")).is_empty());
        let stats = estimate(&history(&[9., 3., 5.]), "claude", "", Some("sonnet"));
        assert_eq!(stats["5h"], Stat { samples: 3, typical: 5., high: 9. });
    }

    #[test]
    fn la_estimacion_es_mediana_y_percentil_alto() {
        let stats = estimate(&history(&[1., 2., 3., 4., 5., 6., 7., 8., 9., 40.]), "claude", "", None);
        assert_eq!((stats["5h"].typical, stats["5h"].high), (5.5, 8.));
    }

    #[test]
    fn cada_cuenta_y_modelo_tiene_lo_suyo() {
        let history = history(&[4., 4., 4.]);
        assert!(estimate(&history, "codex", "", None).is_empty());
        assert!(estimate(&history, "claude", "trabajo", None).is_empty());
        assert!(estimate(&history, "claude", "", Some("opus")).is_empty());
        assert!(estimate(&history, "claude", "", Some("")).is_empty(), "sin modelo pedido es otra cosa");
        assert_eq!(model_key("claude", "claude-sonnet-5-6"), "sonnet");
        assert_eq!(model_key("codex", "GPT-5.5"), "gpt-5.5");
        assert_eq!(account_key(Some("default")), account_key(None));
    }

    #[test]
    fn el_historial_tiene_tope_por_modelo() {
        let mut history = History::default();
        history.push(sample("opus", &[("5h", 1.)]));
        for n in 0..(KEEP_PER_MODEL + 5) {
            history.push(sample("sonnet", &[("5h", n as f64)]));
        }
        assert_eq!(history.samples.len(), KEEP_PER_MODEL + 1);
        assert_eq!(history.samples[0].asked, "opus", "el tope de un modelo no bota las de otro");
        assert_eq!(history.samples[1].rise["5h"], 5., "se van las más viejas");
    }

    #[test]
    fn una_ventana_que_se_reinicio_no_se_mide() {
        let before = [window("5h", 80., Some(1_000)), window("7d", 10., Some(90_000))];
        let after = [window("5h", 3., Some(19_000)), window("7d", 12.5, Some(90_000))];
        let rise = rise_between(&before, &after, 5_000);
        assert_eq!(rise, Rise::from([("7d".to_string(), 2.5)]));
    }

    #[test]
    fn la_subida_se_reparte_por_tokens_o_no_se_reparte() {
        assert_eq!(shares(&[None]), Some(vec![1.]), "solo, todo es suyo");
        assert_eq!(shares(&[Some(300.), Some(100.)]), Some(vec![0.75, 0.25]));
        assert_eq!(shares(&[Some(300.), None]), None, "no se inventa");
        let heavy = weight(&json!({ "input_tokens": 100, "output_tokens": 100, "cache_read_input_tokens": 1000 })).unwrap();
        assert_eq!(heavy, (700., 1200));
        assert_eq!(weight(&json!({ "output_tokens": null })), None);
    }

    #[test]
    fn avisa_cuando_lo_que_trabaja_mas_el_nuevo_no_cabe() {
        let stats = estimate(&history(&[5., 5., 6.]), "claude", "", None);
        let windows = [window("5h", 80., Some(9_000)), window("7d", 10., Some(90_000))];
        assert_eq!(shortage("claude", "sonnet", &windows, &stats, &Rise::new(), 0), None, "quedan 20 y pide 6");
        let flying = Rise::from([("5h".to_string(), 15.)]);
        let short = shortage("claude", "sonnet", &windows, &stats, &flying, 0).unwrap();
        assert_eq!((short.kind.as_str(), short.left, short.typical, short.wait_until), ("5h", 20., 5., Some(9_000)));
    }

    #[test]
    fn sin_datos_o_sin_cuota_no_se_bloquea() {
        let full = [window("5h", 100., Some(9_000))];
        assert_eq!(shortage("claude", "sonnet", &full, &Estimates::new(), &Rise::new(), 0), None);
        let stats = estimate(&history(&[5., 5., 6.]), "claude", "", None);
        assert_eq!(shortage("claude", "sonnet", &[], &stats, &Rise::new(), 0), None);
        assert_eq!(shortage("claude", "sonnet", &full, &stats, &Rise::new(), 10_000), None, "ya se renovó");
    }

    #[test]
    fn sin_hora_de_renovacion_no_se_ofrece_esperar() {
        let stats = estimate(&history(&[5., 5., 6.]), "claude", "", None);
        let short = shortage("claude", "sonnet", &[window("5h", 99., None)], &stats, &Rise::new(), 0).unwrap();
        assert_eq!(short.wait_until, None);
    }

    #[test]
    fn las_ventanas_de_otro_modelo_no_cuentan() {
        assert!(window_applies("claude", "7dOpus", "opus"));
        assert!(!window_applies("claude", "7dOpus", "sonnet"));
        assert!(window_applies("claude", "7d:fable", "fable"));
        assert!(!window_applies("claude", "extra", "opus"));
        assert!(window_applies("agy", "5h:claude+GPT", "gpt-oss"));
        assert!(!window_applies("agy", "7d:gemini", "claude-opus"));
        assert!(window_applies("cursor-agent", "auto", ""));
        assert!(!window_applies("cursor-agent", "api", "auto"));
        assert!(window_applies("opencode", "weekly", "opencode-go/glm-5.4"));
        assert!(!window_applies("opencode", "weekly", "opencode/glm-5.4"), "Zen cobra saldo");
    }

    #[test]
    fn cuantos_caben_sale_de_la_ventana_mas_apretada() {
        let stats = estimate(&history(&[5., 5., 6.]), "claude", "", None);
        let windows = [window("5h", 66., Some(9_000)), window("7d", 95., Some(90_000))];
        let room = headroom("claude", Some("sonnet"), &windows, &stats, &Rise::new(), 0).unwrap();
        assert_eq!((room.kind.as_str(), room.fits), ("5h", Some(6)), "la 7d casi agotada no está estimada");
        let windows = [window("5h", 66., Some(9_000)), window("7d", 99., Some(90_000))];
        let room = headroom("claude", Some("sonnet"), &windows, &stats, &Rise::new(), 0).unwrap();
        assert_eq!((room.kind.as_str(), room.fits), ("7d", None));
    }

    #[test]
    fn dice_cuando_vuelve_la_cuota_y_reconoce_el_corte() {
        let windows = [window("5h", 100., Some(9_000)), window("7d", 100., Some(90_000))];
        assert_eq!(exhausted_until("claude", "sonnet", &windows, 0), Some(("7d".to_string(), None, 90_000)));
        assert!(says_quota_is_over("You've hit your limit · resets 3pm"));
        assert!(says_quota_is_over("Error 429: too many requests"));
        assert!(!says_quota_is_over("No such file or directory"));
    }
}
