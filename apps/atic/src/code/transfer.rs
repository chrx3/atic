//! Traspaso en el mismo chat: la conversación sigue con otra cuenta o con
//! otro proveedor/modelo sin abrir un chat nuevo.
//!
//! La conversación conserva su clave y su título, sus mensajes quedan a la
//! vista y por dentro cambia la sesión: la vieja se cierra, `session_id` se
//! resetea y el contexto reconstruido (`migrate::build_transfer`) viaja
//! OCULTO pegado al siguiente mensaje del usuario (o se manda solo si el
//! usuario pidió continuar sin escribir), nunca como globo visible.
//!
//! En el punto del cambio queda un separador (`TransferMark`): quién era y
//! quién sigue, con el contexto plegado. La cadena de sesiones previas se
//! guarda en el tag de la conversación y en `code-transfer-chains.json`, y al
//! reabrir se rehidrata con los mismos `sessionMessages` de siempre.
//!
//! Lógica pura y testeable: sin `gpui`, sin E/S salvo el guardado local
//! (`chain_for`/`save_chain`), que lee y escribe un JSON como `acp_sessions`.

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// El envoltorio del contexto oculto: lo que va delante del mensaje del
/// usuario al mandarlo al agente. Al releer (eco, historial) se saca y la
/// burbuja muestra solo lo que escribió la persona.
pub const OPEN: &str = "<atic-transfer>";
/// Cierre del envoltorio del contexto oculto.
pub const CLOSE: &str = "</atic-transfer>";

/// Cuántas cadenas (una por sesión nueva) guarda el archivo local; las más
/// viejas se olvidan.
const MAX_CHAINS: usize = 60;
/// Cuántos traspasos guarda cada cadena; los más viejos se olvidan.
const MAX_RECORDS: usize = 12;

const FILE: &str = "code-transfer-chains.json";

/// Milisegundos desde 1970 (para `at_ms` y el «hace un momento»).
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// El contexto oculto delante del mensaje del usuario. Sin contexto, el
/// mensaje tal cual; sin mensaje, solo el contexto (se manda solo).
pub fn wrap_hidden(hidden: &str, user: &str) -> String {
    if hidden.trim().is_empty() {
        return user.to_string();
    }
    if user.trim().is_empty() {
        return format!("{OPEN}\n{hidden}\n{CLOSE}");
    }
    format!("{OPEN}\n{hidden}\n{CLOSE}\n\n{user}")
}

/// Saca el contexto oculto de un texto que llega del agente (eco o
/// historial): el contexto y lo que escribió la persona. Solo vale al
/// principio (con líneas en blanco da igual); pegado a media frase es texto.
pub fn strip_hidden(text: &str) -> (Option<String>, String) {
    let trimmed = text.trim_start();
    let Some(after_open) = trimmed.strip_prefix(OPEN) else {
        return (None, text.to_string());
    };
    let Some(end) = after_open.find(CLOSE) else {
        return (None, text.to_string());
    };
    let hidden = after_open[..end].trim().to_string();
    let rest = after_open[end + CLOSE.len()..].trim().to_string();
    (Some(hidden), rest)
}

/// Un traspaso ya guardado: lo que muestra el separador y con qué rehidratar
/// la parte anterior del hilo. `sent` en falso es contexto pendiente: todavía
/// no se mandó y se pega al próximo mensaje.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferRecord {
    /// `"claude"` o el CLI del agente de origen.
    pub from_provider: String,
    /// La cuenta o el perfil de origen, en palabras (el chip).
    pub from_label: String,
    /// `"claude"` o el CLI del agente destino.
    pub to_provider: String,
    /// La cuenta o el modelo destino, en palabras (el chip).
    pub to_label: String,
    /// Turnos de usuario que se llevaron al contexto.
    pub turns: usize,
    /// El contexto que se mandó (o se mandará), para el desplegable.
    pub prompt: String,
    /// Cuándo se traspasó, en milisegundos desde 1970.
    pub at_ms: u64,
    /// La sesión anterior, para rehidratarla o abrirla.
    pub prev_session: Option<String>,
    /// La cuenta de la sesión anterior, en palabras.
    pub prev_account: Option<String>,
    /// El agente de la sesión anterior (`None` es Claude).
    pub prev_agent: Option<String>,
    /// La carpeta de la sesión anterior.
    pub prev_cwd: Option<String>,
    /// La sesión nueva que sigue, si ya se sabe.
    pub new_session: Option<String>,
    /// El contexto ya se mandó (`false`: pendiente, va con el próximo).
    #[serde(default = "true_default")]
    pub sent: bool,
}

fn true_default() -> bool {
    true
}

impl TransferRecord {
    /// El valor para el tag de la conversación y el archivo local.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Lee un registro del tag o del archivo local.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

/// El separador en el hilo, en el punto del cambio: lo mismo que el registro
/// más la hora de entrada (la animación sale del estado, no de cuándo se
/// dibuja). `unavailable` es que la sesión previa no se pudo cargar: se
/// muestra igual, con el enlace para abrirla.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferMark {
    /// `"claude"` o el CLI del agente de origen.
    pub from_provider: String,
    /// La cuenta o el perfil de origen, en palabras (el chip).
    pub from_label: String,
    /// `"claude"` o el CLI del agente destino.
    pub to_provider: String,
    /// La cuenta o el modelo destino, en palabras (el chip).
    pub to_label: String,
    /// Turnos de usuario que se llevaron al contexto.
    pub turns: usize,
    /// El contexto que se mandó (o se mandará), para el desplegable.
    pub prompt: String,
    /// Cuándo se traspasó, en milisegundos desde 1970.
    pub at_ms: u64,
    /// La sesión anterior, para rehidratarla o abrirla.
    pub prev_session: Option<String>,
    /// La cuenta de la sesión anterior, en palabras.
    pub prev_account: Option<String>,
    /// El contexto ya se mandó (`false`: pendiente, va con el próximo).
    pub sent: bool,
    /// La sesión previa no se pudo cargar: con enlace para abrirla.
    pub unavailable: bool,
    /// Presupuesto con que se mandó el contexto: para reintentar más chico.
    pub retry_budget: usize,
    /// Reintentos con paquete más chico ya usados (ver `MAX_TRANSFER_TRIES`).
    pub retry_tries: u8,
    /// La entrada suave sale de acá (transiciones-fluidas, regla 3).
    pub at: Instant,
}

impl TransferMark {
    /// El registro para el tag y el archivo local.
    pub fn to_record(&self, prev_agent: Option<String>, prev_cwd: Option<String>, new_session: Option<String>) -> TransferRecord {
        TransferRecord {
            from_provider: self.from_provider.clone(),
            from_label: self.from_label.clone(),
            to_provider: self.to_provider.clone(),
            to_label: self.to_label.clone(),
            turns: self.turns,
            prompt: self.prompt.clone(),
            at_ms: self.at_ms,
            prev_session: self.prev_session.clone(),
            prev_account: self.prev_account.clone(),
            prev_agent,
            prev_cwd,
            new_session,
            sent: self.sent,
        }
    }

    /// El separador desde un registro guardado. La entrada no se repite: con
    /// la hora vieja el resorte ya terminó.
    pub fn from_record(record: &TransferRecord, unavailable: bool) -> Self {
        Self {
            from_provider: record.from_provider.clone(),
            from_label: record.from_label.clone(),
            to_provider: record.to_provider.clone(),
            to_label: record.to_label.clone(),
            turns: record.turns,
            prompt: record.prompt.clone(),
            at_ms: record.at_ms,
            prev_session: record.prev_session.clone(),
            prev_account: record.prev_account.clone(),
            sent: record.sent,
            unavailable,
            // Sin presupuesto conocido no hay reintento automático.
            retry_budget: 0,
            retry_tries: 0,
            at: Instant::now().checked_sub(std::time::Duration::from_secs(3600)).unwrap_or_else(Instant::now),
        }
    }
}

/// Los registros del tag de una conversación (`sync_tag`).
pub fn records_from_tag(tag: &serde_json::Value) -> Vec<TransferRecord> {
    tag.get("transfers").and_then(|v| v.as_array()).map(|list| list.iter().filter_map(TransferRecord::from_value).collect()).unwrap_or_default()
}

/// El valor de los registros para el tag.
pub fn tag_value(records: &[TransferRecord]) -> serde_json::Value {
    serde_json::Value::Array(records.iter().map(TransferRecord::to_value).collect())
}

// --- Archivo local ------------------------------------------------------------

fn load_all() -> HashMap<String, Vec<TransferRecord>> {
    let path = crate::paths::file(FILE);
    let text = path.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    if text.trim().is_empty() {
        return HashMap::new();
    }
    let map: HashMap<String, Vec<TransferRecord>> = serde_json::from_str(&text).unwrap_or_default();
    map.into_iter().map(|(k, mut v)| {
        v.truncate(MAX_RECORDS);
        (k, v)
    }).collect()
}

fn save_all(map: &HashMap<String, Vec<TransferRecord>>) {
    // Una ventana abierta para capturas no guarda nada (como `history_cache`).
    if std::env::var_os("CODE_OPEN").is_some() {
        return;
    }
    let Some(path) = crate::paths::file(FILE) else {
        return;
    };
    let mut map = map.clone();
    if map.len() > MAX_CHAINS {
        let mut keys: Vec<(String, u64)> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().map(|r| r.at_ms).max().unwrap_or(0)))
            .collect();
        keys.sort_by_key(|(_, at)| *at);
        for (key, _) in keys.into_iter().take(map.len() - MAX_CHAINS) {
            map.remove(&key);
        }
    }
    if let Err(error) = atic_core::write_atomic_str(&path, &serde_json::to_string(&map).unwrap_or_default()) {
        tracing::warn!(%error, "atic code: no se guardó la cadena de traspasos");
    }
}

/// Guarda la cadena de traspasos de la sesión `session` (la nueva que sigue).
/// Sin sesión todavía, no hay dónde buscarla al reabrir: se guarda igual bajo
/// la previa para no perder el contexto pendiente.
pub fn save_chain(session: Option<&str>, prev_session: Option<&str>, records: &[TransferRecord]) {
    if records.is_empty() {
        return;
    }
    let mut map = load_all();
    let mut records: Vec<TransferRecord> = records.to_vec();
    records.truncate(MAX_RECORDS);
    if let Some(session) = session.filter(|s| !s.is_empty()) {
        map.insert(session.to_string(), records.clone());
    }
    if let Some(prev) = prev_session.filter(|s| !s.is_empty()) {
        map.insert(prev.to_string(), records);
    }
    save_all(&map);
}

/// La cadena de traspasos que sigue la sesión `session`, si se guardó.
pub fn chain_for(session: &str) -> Vec<TransferRecord> {
    if session.is_empty() {
        return Vec::new();
    }
    load_all().remove(session).unwrap_or_default()
}

/// La sesión nueva que sigue a `prev`, si ya se traspasó y se sabe.
pub fn continued_as(prev: &str) -> Option<String> {
    if prev.is_empty() {
        return None;
    }
    load_all().values().flatten().filter(|r| r.prev_session.as_deref() == Some(prev)).filter_map(|r| r.new_session.clone()).find(|s| !s.is_empty())
}

/// Solo el JSON, para probar sin tocar el disco.
#[cfg(test)]
pub fn decode_chains(text: &str) -> HashMap<String, Vec<TransferRecord>> {
    serde_json::from_str(text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_contexto_viaja_delante_y_se_saca_al_leer() {
        let wrapped = wrap_hidden("ctx", "hola");
        assert!(wrapped.starts_with(OPEN));
        assert!(wrapped.ends_with("hola"));
        let (hidden, rest) = strip_hidden(&wrapped);
        assert_eq!(hidden.as_deref(), Some("ctx"));
        assert_eq!(rest, "hola");
        // Sin contexto, el mensaje queda igual y no hay nada que sacar.
        assert_eq!(wrap_hidden("", "hola"), "hola");
        assert_eq!(wrap_hidden("  ", "hola"), "hola");
        assert_eq!(strip_hidden("hola"), (None, "hola".to_string()));
    }

    #[test]
    fn el_contexto_solo_se_manda_solo_sin_mensaje() {
        let wrapped = wrap_hidden("ctx", "  ");
        let (hidden, rest) = strip_hidden(&wrapped);
        assert_eq!(hidden.as_deref(), Some("ctx"));
        assert!(rest.is_empty());
    }

    #[test]
    fn lo_pegado_a_media_frase_es_texto() {
        let text = "mira esto <atic-transfer>\nctx\n</atic-transfer> qué tal";
        assert_eq!(strip_hidden(text), (None, text.to_string()));
        // Sin cierre no hay envoltorio.
        assert_eq!(strip_hidden("<atic-transfer>\nsin cierre"), (None, "<atic-transfer>\nsin cierre".to_string()));
    }

    #[test]
    fn el_ida_y_vuelta_del_registro_conserva_el_pendiente() {
        let record = TransferRecord {
            from_provider: "claude".into(),
            from_label: "Trabajo".into(),
            to_provider: "codex".into(),
            to_label: "Codex GPT-5".into(),
            turns: 3,
            prompt: "ctx".into(),
            at_ms: 42,
            prev_session: Some("s0".into()),
            prev_account: Some("Trabajo".into()),
            prev_agent: None,
            prev_cwd: Some("/repo".into()),
            new_session: Some("s1".into()),
            sent: false,
        };
        let back = TransferRecord::from_value(&record.to_value()).expect("vuelve");
        assert_eq!(back, record);
        assert!(!back.sent, "el pendiente se conserva");
    }

    #[test]
    fn el_tag_sin_traspasos_da_lista_vacia() {
        assert!(records_from_tag(&serde_json::json!({})).is_empty());
        assert!(records_from_tag(&serde_json::json!({ "transfers": null })).is_empty());
        let tag = serde_json::json!({ "transfers": [{ "from_provider": "claude" }] });
        assert!(records_from_tag(&tag).is_empty(), "incompleto no vale");
    }

    #[test]
    fn el_separador_viejo_no_repite_la_entrada() {
        let record = TransferRecord {
            from_provider: "claude".into(),
            from_label: "A".into(),
            to_provider: "claude".into(),
            to_label: "B".into(),
            turns: 1,
            prompt: "ctx".into(),
            at_ms: 1,
            prev_session: None,
            prev_account: None,
            prev_agent: None,
            prev_cwd: None,
            new_session: None,
            sent: true,
        };
        let mark = TransferMark::from_record(&record, false);
        assert!(mark.at.elapsed().as_secs() >= 3000, "la hora es vieja: el resorte ya terminó");
        assert!(!mark.unavailable);
        assert!(TransferMark::from_record(&record, true).unavailable);
    }

    #[test]
    fn el_guardado_recorta_y_el_decodificado_no_falla() {
        assert!(decode_chains("").is_empty());
        assert!(decode_chains("no json").is_empty());
        let text = r#"{"s1": [{"from_provider":"claude","from_label":"A","to_provider":"codex","to_label":"B","turns":1,"prompt":"c","at_ms":7,"prev_session":null,"prev_account":null,"prev_agent":null,"prev_cwd":null,"new_session":null}]}"#;
        let map = decode_chains(text);
        assert_eq!(map["s1"].len(), 1);
        // Sin `sent` vale como ya mandado (los viejos no lo traen).
        assert!(map["s1"][0].sent);
    }
}
