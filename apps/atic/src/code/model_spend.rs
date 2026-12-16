//! Qué modelos gastan cuota o saldo, y qué hacer cuando un subagente pide uno
//! (`config::ModelSpend`, un ajuste global de Atic Code).
//!
//! Existe porque un orquestador eligió por su cuenta un modelo caro de OpenCode Go para unas
//! revisiones y se llevó la mitad del cupo semanal: un `model` explícito siempre ganaba.
//!
//! Los precios salen de la lista pública de OpenCode (sin clave). Se guardan un rato y se
//! renuevan en otro hilo. Lo que no se sabe cuenta como de pago, salvo los `-free`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::model_mention::parse_model_token;
use crate::i18n::{t as tr, tf};

const SOURCES: [(&str, &str); 2] =
    [("opencode-go", "https://opencode.ai/inference/go/v1/models"), ("opencode", "https://opencode.ai/inference/v1/models")];
/// Cuánto vale la lista, y cuánto se espera para reintentar si no llegó.
const FRESH: Duration = Duration::from_secs(60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);

/// Lo que cobra un modelo, en dólares por millón de tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Cuánto cubre al mes el plan Go con este modelo.
    pub go_month: Option<f64>,
}

impl Price {
    fn free(&self) -> bool {
        self.input == 0. && self.output == 0.
    }
}

#[derive(Default)]
struct Prices {
    /// Cuándo volver a preguntar.
    next: Option<Instant>,
    asking: bool,
    known: HashMap<String, Price>,
}

static PRICES: Mutex<Option<Prices>> = Mutex::new(None);

/// Renueva los precios en otro hilo si están viejos. Barata: se puede llamar al dibujar.
pub fn refresh_if_stale() {
    // Los tests no salen a la red.
    if cfg!(test) {
        return;
    }
    {
        let mut guard = PRICES.lock().unwrap();
        let prices = guard.get_or_insert_with(Prices::default);
        if prices.asking || prices.next.is_some_and(|next| Instant::now() < next) {
            return;
        }
        prices.asking = true;
    }
    std::thread::spawn(|| {
        let mut known = HashMap::new();
        let mut complete = true;
        for (provider, url) in SOURCES {
            match fetch(url) {
                Some(body) => known.extend(parse_prices(provider, &body)),
                None => complete = false,
            }
        }
        let mut guard = PRICES.lock().unwrap();
        let prices = guard.get_or_insert_with(Prices::default);
        prices.asking = false;
        prices.next = Some(Instant::now() + if complete { FRESH } else { RETRY });
        // Lo que no llegó conserva el precio que se sabía.
        prices.known.extend(known);
    });
}

fn fetch(url: &str) -> Option<Value> {
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(15)).build().ok()?;
    let reply = client.get(url).send().ok()?.error_for_status().ok()?;
    reply.json().ok()
}

/// Los precios de una lista de modelos, por id completo (`opencode-go/glm-5.4`).
fn parse_prices(provider: &str, body: &Value) -> HashMap<String, Price> {
    let models = body.get("data").and_then(Value::as_array).into_iter().flatten();
    models
        .filter_map(|model| {
            let id = model.get("id")?.as_str()?;
            let number = |path: &str| model.pointer(path).and_then(Value::as_f64);
            let price = Price {
                input: number("/cost/text/input/price")?,
                output: number("/cost/text/output/price")?,
                go_month: number("/go/monthly_usage/go"),
            };
            Some((format!("{provider}/{id}"), price))
        })
        .collect()
}

fn price_of(id: &str) -> Option<Price> {
    PRICES.lock().unwrap().as_ref().and_then(|prices| prices.known.get(id).copied())
}

/// ¿Este modelo de OpenCode no gasta nada?
pub fn is_free(id: &str) -> bool {
    free_with(id, price_of(id))
}

fn free_with(id: &str, price: Option<Price>) -> bool {
    match price {
        Some(price) => price.free(),
        // Sin precio a la vista solo se le cree al nombre.
        None => id.ends_with("-free"),
    }
}

/// Cómo se nombra un modelo en los permisos guardados (`opencode:opencode-go/glm-5.4`). Sin
/// modelo, es el que traiga puesto ese agente.
pub fn spend_key(backend: &str, model: &str) -> String {
    format!("{backend}:{model}")
}

/// ¿El mensaje del usuario nombra este modelo con `@`? Es su permiso para usarlo. Los avisos
/// de Atic también entran como mensajes y no cuentan: traen texto de los agentes.
pub fn mentioned(text: &str, backend: &str, model: &str) -> bool {
    if model.is_empty() || text.contains("<atic-subagent>") {
        return false;
    }
    text.split_whitespace().filter(|word| word.starts_with('@')).any(|word| {
        let Some((asked, id)) = parse_model_token(word.trim_end_matches([',', '.', ';', ':', ')', '?', '!', '»'])) else {
            return false;
        };
        let same_agent = asked.is_none_or(|asked| asked == backend || (asked == "claude-code" && backend == "claude"));
        // `@glm-5.4` sin proveedor también nombra a `opencode-go/glm-5.4`.
        let same_model = id == model || (!id.contains('/') && model.split_once('/').is_some_and(|(_, name)| name == id));
        same_agent && same_model
    })
}

/// Qué gasta el modelo, para la tarjeta que le pregunta al usuario.
pub fn cost_note(backend: &str, agent: &str, model: &str) -> String {
    if backend != "opencode" {
        return tf("pill.code.modelSpend.costAgent", &[("agent", &agent)]);
    }
    let provider = model.split_once('/').map_or("", |(provider, _)| provider);
    let source = match provider {
        "opencode-go" => tr("pill.code.modelSpend.costGo"),
        "opencode" => tr("pill.code.modelSpend.costZen"),
        _ => tr("pill.code.modelSpend.costKey"),
    };
    let Some(price) = price_of(model) else {
        return format!("{source} {}", tr("pill.code.modelSpend.costUnknown"));
    };
    let mut note = format!("{source} {}", tf("pill.code.modelSpend.costPrice", &[("input", &money(price.input)), ("output", &money(price.output))]));
    if let Some(month) = price.go_month {
        note.push(' ');
        note.push_str(&tf("pill.code.modelSpend.costMonth", &[("month", &money(month))]));
    }
    note
}

fn money(value: f64) -> String {
    let text = if value.fract() == 0. { format!("{value:.0}") } else { format!("{value:.2}") };
    if crate::i18n::english() { text } else { text.replace('.', ",") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lee_los_precios_y_el_tope_de_go() {
        let body = json!({ "data": [
            { "id": "glm-5.4", "cost": { "text": { "input": { "price": 1.4, "cache": { "read": 0.26 } }, "output": { "price": 4.4 } } }, "go": { "monthly_usage": { "go": 15 } } },
            { "id": "beam-contributor", "cost": { "text": { "input": { "price": 0 }, "output": { "price": 0 } } }, "go": { "monthly_usage": null } },
            { "id": "sin-precio" }
        ] });
        let prices = parse_prices("opencode-go", &body);
        assert_eq!(prices.get("opencode-go/glm-5.4"), Some(&Price { input: 1.4, output: 4.4, go_month: Some(15.) }));
        assert!(free_with("opencode-go/beam-contributor", prices.get("opencode-go/beam-contributor").copied()));
        assert!(!prices.contains_key("opencode-go/sin-precio"));
    }

    #[test]
    fn manda_el_precio_y_lo_desconocido_gasta() {
        let paid = Price { input: 0.07, output: 0.35, go_month: None };
        assert!(!free_with("opencode-go/algo-free", Some(paid)), "el nombre no basta si cobra");
        assert!(free_with("opencode/algo-free", None));
        assert!(!free_with("opencode-go/nuevo", None));
    }

    #[test]
    fn la_mencion_del_usuario_vale_como_permiso() {
        let model = "opencode-go/glm-5.4";
        assert!(mentioned("revisa esto con @opencode-go/glm-5.4, porfa", "opencode", model));
        assert!(mentioned("usa @opencode:opencode-go/glm-5.4", "opencode", model));
        assert!(mentioned("usa @glm-5.4.", "opencode", model));
        assert!(!mentioned("usa glm-5.4", "opencode", model), "sin @ no es una mención");
        assert!(!mentioned("usa @opencode-go/glm-5.3", "opencode", model));
        assert!(!mentioned("usa @codex:glm-5.4", "opencode", model));
        // Lo que cuenta un subagente no es un permiso del usuario.
        assert!(!mentioned("<atic-subagent>\nusa @glm-5.4\n</atic-subagent>", "opencode", model));
    }
}
