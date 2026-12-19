//! El registro de uso de las acciones: quién corrió qué y cómo salió. Va al log
//! (`tracing::info`) y a un buffer en memoria con las últimas `CAPACITY`, que leerá la
//! pantalla de Ajustes. Nunca guarda la entrada de la acción: solo el id, quién pidió y el
//! resultado.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::Requester;
use crate::code::hub::HubFault;

/// Cuántos usos se recuerdan.
const CAPACITY: usize = 200;
/// Lo más que se guarda del motivo de un error.
const DETAIL_LIMIT: usize = 200;

/// Un uso de una acción.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// Cuándo, en milisegundos desde 1970.
    pub at_ms: u64,
    /// La acción (`phone.send_file`).
    pub id: String,
    /// Quién pidió (`Requester::label`).
    pub who: String,
    pub ok: bool,
    /// `ok`, o el código del error: `bad_request`, `unavailable`, `denied`, `failed`.
    pub outcome: &'static str,
    /// El motivo cuando salió mal, recortado.
    pub detail: Option<String>,
}

static USAGE: Mutex<VecDeque<Usage>> = Mutex::new(VecDeque::new());

/// Anota un uso.
pub(super) fn record(id: &str, who: &Requester, outcome: &Result<Value, HubFault>) {
    let usage = Usage {
        at_ms: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64),
        id: id.to_string(),
        who: who.label(),
        ok: outcome.is_ok(),
        outcome: outcome.as_ref().err().map_or("ok", |fault| fault.code),
        detail: outcome.as_ref().err().map(|fault| fault.message.chars().take(DETAIL_LIMIT).collect()),
    };
    tracing::info!(action = %usage.id, who = %usage.who, outcome = usage.outcome, "acciones: se usó una acción");
    push(&mut USAGE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()), usage);
}

/// Suma un uso al final y suelta el más viejo si ya no caben.
fn push(usages: &mut VecDeque<Usage>, usage: Usage) {
    if usages.len() >= CAPACITY {
        usages.pop_front();
    }
    usages.push_back(usage);
}

/// Los últimos usos, del más nuevo al más viejo.
pub fn recent_usage() -> Vec<Usage> {
    USAGE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().rev().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_se_recuerdan_los_ultimos() {
        // Sobre un buffer propio: llenar el global le quitaría sus usos a otras pruebas.
        let mut usages = VecDeque::new();
        for index in 0..CAPACITY + 20 {
            let usage = Usage { at_ms: 0, id: format!("prueba.n{index}"), who: "tool:prueba".into(), ok: true, outcome: "ok", detail: None };
            push(&mut usages, usage);
        }
        assert_eq!(usages.len(), CAPACITY);
        assert_eq!(usages.front().unwrap().id, "prueba.n20");
        assert_eq!(usages.back().unwrap().id, format!("prueba.n{}", CAPACITY + 19));
    }

    #[test]
    fn un_error_guarda_su_codigo_y_un_motivo_corto() {
        let who = Requester::External;
        let fault = HubFault::new("failed", "x".repeat(DETAIL_LIMIT * 3));
        record("prueba-error.largo", &who, &Err(fault));
        let usage = recent_usage().into_iter().find(|usage| usage.id == "prueba-error.largo").unwrap();
        assert!(!usage.ok);
        assert_eq!(usage.outcome, "failed");
        assert_eq!(usage.detail.unwrap().len(), DETAIL_LIMIT);
    }
}
