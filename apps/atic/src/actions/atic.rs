//! Las acciones de la propia Atic (dominio `atic`).

use serde_json::{json, Value};

use super::{always_available, Action, Requester, Risk};

pub(super) fn actions() -> Vec<Action> {
    vec![Action {
        id: "atic.status",
        title: "Estado de Atic",
        description: "Dice qué versión de Atic corre, si Atic Code está abierto (sin él no se puede delegar en otros agentes) y si hay un celular conectado. Úsala para saber qué se puede hacer ahora.",
        input: json!({ "type": "object", "properties": {} }),
        risk: Risk::Read,
        available: always_available,
        run: status,
    }]
}

fn status(_: Value, _: &Requester) -> Result<Value, String> {
    let phone = crate::phone::status();
    let connected: Vec<Value> = phone.devices.iter().filter(|(_, _, connected)| *connected).map(|(id, name, _)| json!({ "id": id, "name": name })).collect();
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "code_open": crate::code::hub::code_attached(),
        "phone": {
            "connected": connected,
            "can_send_files": crate::phone::can_send_files(),
        },
    }))
}
