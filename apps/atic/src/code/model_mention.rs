//! Sugerencias de modelos con `@` en el compositor de Atic Code (`@muse` → la
//! lista de modelos que calzan). Lógica pura, sin UI: la capa visual (`mention.rs`)
//! y el envío (`mod.rs`, `editor.rs`) usan estas funciones. El token se detecta
//! con `mention_at` de `mention.rs`; aquí solo vive el filtrado, el orden y el
//! ida y vuelta del token.

use std::collections::HashSet;

use super::chat::AcpConfig;
use super::subscriptions::{self, Sub};

/// Cuántas sugerencias muestra la lista (como en `mention.rs`).
pub const MAX_SUGGESTIONS: usize = 8;

/// Un modelo elegible para `@`: lo que `hub_models` ya trae (`id`, `name` y, en
/// OpenCode, `provider` con lo que pide y si responde) más su orden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCandidate {
    pub backend: String,
    pub id: String,
    pub name: String,
    pub provider: String,
    pub usable: bool,
    pub rank: u8,
}

/// Los mejores modelos para `query` (hasta [`MAX_SUGGESTIONS`]): filtra por lo
/// escrito contra `id` y `name`, sin importar mayúsculas, tildes ni
/// espacios/guiones/puntos (así `muse13` o `muse 1.3` calzan con
/// `muse-spark-1.3-contributor`). Sin consulta devuelve los mejores en orden.
/// Ordena por mejor calce (nombre exacto, luego prefijo, luego subcadena, luego
/// subsecuencia) y, a igual calce, `usable` primero, `rank` menor, versión más
/// nueva (los números del id: 1.3 antes que 1.2) y al final alfabético.
pub fn rank_models(all: &[ModelCandidate], query: &str) -> Vec<ModelCandidate> {
    let sought = squeeze(query);
    let mut scored: Vec<(u8, bool, u8, Vec<u64>, &ModelCandidate)> = Vec::new();
    for candidate in all {
        let id = squeeze(&candidate.id);
        let name = squeeze(&candidate.name);
        let Some(score) = match_score(&id, &name, &sought) else {
            continue;
        };
        scored.push((score, !candidate.usable, candidate.rank, version_key(&candidate.id), candidate));
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(b.3.cmp(&a.3))
            .then(a.4.id.cmp(&b.4.id))
    });
    scored.into_iter().take(MAX_SUGGESTIONS).map(|(_, _, _, _, candidate)| candidate.clone()).collect()
}

/// El texto que se inserta en el compositor al elegir un modelo: `@` más su id
/// exacto, sin espacios.
pub fn mention_token(candidate: &ModelCandidate) -> String {
    format!("@{}", candidate.id)
}

/// El token `@id` o `@backend:id` ya escrito: el backend si venía y el id. Sin
/// `@` al inicio, vacío o con espacios no es un token de modelo.
pub fn parse_model_token(text: &str) -> Option<(Option<String>, String)> {
    let rest = text.strip_prefix('@')?;
    if rest.is_empty() || rest.chars().any(|c| c.is_whitespace() || c == '@') {
        return None;
    }
    match rest.split_once(':') {
        Some((backend, id)) if !backend.is_empty() && !id.is_empty() => {
            Some((Some(backend.to_string()), id.to_string()))
        }
        Some(_) => None,
        None => Some((None, rest.to_string())),
    }
}

/// Qué tan bien calza la consulta ya normalizada con un candidato (menor es
/// mejor): 0 nombre exacto, 1 prefijo, 2 subcadena, 3 subsecuencia. `None` si
/// no calza con ni el id ni el nombre. Sin consulta, todos calzan igual.
fn match_score(id: &str, name: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    let mut best: Option<u8> = None;
    for hay in [id, name] {
        let score = if hay == query {
            0
        } else if hay.starts_with(query) {
            1
        } else if hay.contains(query) {
            2
        } else if is_subsequence(hay, query) {
            3
        } else {
            continue;
        };
        best = Some(best.map_or(score, |prev| prev.min(score)));
    }
    best
}

/// ¿Van las letras de `needle` en orden dentro de `hay`? Así `muse13` calza con
/// `musespark13contributor` aunque haya letras entremedio.
fn is_subsequence(hay: &str, needle: &str) -> bool {
    let mut chars = hay.chars();
    needle.chars().all(|wanted| chars.any(|got| got == wanted))
}

/// Minúsculas, sin tildes y sin separadores, como `clipboard::fold` más quitar
/// los espacios, guiones, guiones bajos y puntos.
fn squeeze(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|ch| match ch {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            other => other,
        })
        .filter(|ch| !matches!(ch, ' ' | '-' | '_' | '.'))
        .collect()
}

/// Los números del id, en orden, para preferir la versión más nueva:
/// `muse-spark-1.3-contributor` → `[1, 3]`.
fn version_key(id: &str) -> Vec<u64> {
    let mut numbers = Vec::new();
    let mut current: Option<u64> = None;
    for ch in id.chars() {
        if let Some(digit) = ch.to_digit(10) {
            current = Some(current.unwrap_or(0).saturating_mul(10).saturating_add(digit as u64));
        } else if let Some(done) = current.take() {
            numbers.push(done);
        }
    }
    if let Some(done) = current.take() {
        numbers.push(done);
    }
    numbers
}

/// El orden de un modelo de OpenCode para un subagente: Go, Zen gratis, claves
/// propias, Zen de pago. Espejo de `opencode_rank` de `delegate.rs` (ese archivo
/// lo edita otro ahora mismo): si cambia allá, cambia aquí.
fn opencode_rank(id: &str) -> u8 {
    match id.split_once('/').map_or("", |(p, _)| p) {
        "opencode-go" => 0,
        "opencode" if id.ends_with("-free") => 1,
        "opencode" => 3,
        _ => 2,
    }
}

/// Lo que un agente ACP deja elegir como modelo: su CLI y su borrador (o su
/// sesión abierta), de donde salen las opciones de categoría `model`.
pub struct DraftModels<'a> {
    pub backend: &'static str,
    pub draft: &'a AcpConfig,
}

/// Todos los modelos que la pill ya conoce para `@`: los de Claude (`self.models`,
/// sin el vacío del predeterminado) y los de cada agente ACP probado (opción
/// `model`). `usable` sale de las suscripciones y `rank`, de `opencode_rank`,
/// como en `hub_models` de `delegate.rs`.
pub fn all_known_models(claude: &[(String, String)], drafts: &[DraftModels<'_>], subs: &[Sub]) -> Vec<ModelCandidate> {
    let mut out = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for (id, name) in claude {
        if id.is_empty() || !seen.insert(("claude", id.as_str())) {
            continue;
        }
        out.push(ModelCandidate {
            backend: "claude".into(),
            id: id.clone(),
            name: if name.is_empty() { id.clone() } else { name.clone() },
            provider: "claude".into(),
            usable: true,
            rank: 0,
        });
    }
    for draft in drafts {
        let choices = draft.draft.options.iter().filter(|o| o.category == "model").flat_map(|o| o.choices.iter());
        for choice in choices {
            if !seen.insert((draft.backend, choice.value.as_str())) {
                continue;
            }
            let provider = choice.value.split_once('/').map_or("", |(prefix, _)| prefix).to_string();
            let usable = if draft.backend == "opencode" { subscriptions::model_usable(&choice.value, subs) } else { true };
            out.push(ModelCandidate {
                backend: draft.backend.into(),
                id: choice.value.clone(),
                name: if choice.name.is_empty() { choice.value.clone() } else { choice.name.clone() },
                provider,
                usable,
                rank: opencode_rank(&choice.value),
            });
        }
    }
    out
}

/// ¿El token `@…` (con su `@`) es un modelo de la lista conocida? Solo calce
/// exacto con un id conocido (con o sin agente delante): una ruta con `/` nunca
/// es modelo salvo que sea un id conocido.
pub fn is_model_token(token: &str, known: &[ModelCandidate]) -> bool {
    let Some((backend, id)) = parse_model_token(token) else {
        return false;
    };
    match backend {
        Some(who) => known.iter().any(|c| c.backend == who && c.id == id),
        None => known.iter().any(|c| c.id == id),
    }
}

/// ¿Menciona `text` la ruta `rel` con `@` para algo que no sea un modelo
/// conocido? Un `@id` que calza exacto con un modelo conocido es el modelo,
/// aunque haya una ruta igual: no cuenta como mención del archivo.
pub fn mentions_path(text: &str, rel: &str, known: &[ModelCandidate]) -> bool {
    let needle = format!("@{rel}");
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(&needle)) {
        let at = from + found;
        let end = at + needle.len();
        // El token completo desde la `@`: hasta el próximo espacio o `@`.
        let token_end = text[end..].find(|c: char| c.is_whitespace() || c == '@').map_or(text.len(), |next| end + next);
        if !is_model_token(&text[at..token_end], known) {
            return true;
        }
        from = token_end.max(at + 1);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(backend: &str, id: &str, name: &str, usable: bool, rank: u8) -> ModelCandidate {
        let provider = id.split_once('/').map_or("", |(prefix, _)| prefix).to_string();
        ModelCandidate { backend: backend.into(), id: id.into(), name: name.into(), provider, usable, rank }
    }

    fn muses() -> Vec<ModelCandidate> {
        vec![
            model("opencode", "opencode-go/muse-spark-1.2-contributor", "Muse Spark 1.2", true, 0),
            model("opencode", "opencode-go/otro-modelo", "Otro Modelo", true, 0),
            model("opencode", "opencode-go/muse-spark-1.3-contributor", "Muse Spark 1.3", true, 0),
        ]
    }

    fn ids(found: Vec<ModelCandidate>) -> Vec<String> {
        found.into_iter().map(|candidate| candidate.id).collect()
    }

    #[test]
    fn arroba_muse_lista_13_antes_que_12_y_deja_fuera_lo_que_no_calza() {
        let found = ids(rank_models(&muses(), "muse"));
        assert_eq!(found, vec![
            "opencode-go/muse-spark-1.3-contributor".to_string(),
            "opencode-go/muse-spark-1.2-contributor".to_string(),
        ]);
    }

    #[test]
    fn arroba_muse_no_trae_modelos_que_no_calzan() {
        // `@muse` enseña solo los Muse: un modelo sin calce (ni subcadena ni
        // subsecuencia en su id o nombre, como DeepSeek) no sale en la lista.
        let all = vec![
            model("opencode", "opencode-go/muse-spark-1.2-contributor", "Muse Spark 1.2 Contributor", true, 0),
            model("opencode", "opencode-go/deepseek-v4.1-flash", "DeepSeek V4.1 Flash", true, 0),
            model("opencode", "opencode-go/muse-spark-1.3-contributor", "Muse Spark 1.3 Contributor", true, 0),
        ];
        let found = ids(rank_models(&all, "muse"));
        assert_eq!(found, vec![
            "opencode-go/muse-spark-1.3-contributor".to_string(),
            "opencode-go/muse-spark-1.2-contributor".to_string(),
        ]);
    }

    #[test]
    fn muse13_y_muse_13_calzan_con_13_pero_no_con_12() {
        for query in ["muse13", "muse 1.3", "Muse-1.3"] {
            let found = ids(rank_models(&muses(), query));
            assert_eq!(found, vec!["opencode-go/muse-spark-1.3-contributor".to_string()], "con {query}");
        }
    }

    #[test]
    fn el_nombre_exacto_va_antes_que_la_subcadena() {
        let all = vec![
            model("opencode", "opencode-go/super-muse-pro", "Super Muse Pro", true, 0),
            model("opencode", "opencode-go/muse", "Muse", true, 0),
        ];
        let found = ids(rank_models(&all, "muse"));
        assert_eq!(found[0], "opencode-go/muse");
    }

    #[test]
    fn usable_gana_a_no_usable_a_igual_calce() {
        let all = vec![
            model("opencode", "opencode/muse-x", "Muse X", false, 0),
            model("opencode", "opencode-go/muse-x", "Muse X", true, 2),
        ];
        let found = ids(rank_models(&all, "muse"));
        assert_eq!(found, vec!["opencode-go/muse-x".to_string(), "opencode/muse-x".to_string()]);
    }

    #[test]
    fn mismo_nombre_en_distintos_proveedores_y_va_primero_el_de_menor_rank() {
        let all = vec![
            model("opencode", "opencode/muse-x", "Muse X", true, 3),
            model("opencode", "opencode-go/muse-x", "Muse X", true, 0),
        ];
        let found = ids(rank_models(&all, "muse"));
        assert_eq!(found, vec!["opencode-go/muse-x".to_string(), "opencode/muse-x".to_string()]);
    }

    #[test]
    fn la_lista_corta_en_ocho() {
        let all: Vec<ModelCandidate> =
            (0..10).map(|i| model("opencode", &format!("opencode-go/muse-{i}"), &format!("Muse {i}"), true, 0)).collect();
        let found = rank_models(&all, "muse");
        assert_eq!(found.len(), 8);
        // Y los ocho son los más nuevos.
        assert_eq!(found[0].id, "opencode-go/muse-9");
    }

    #[test]
    fn el_token_es_la_arroba_mas_el_id_y_vuelve_a_parsearse() {
        let candidate = model("opencode", "opencode-go/muse-spark-1.3-contributor", "Muse Spark 1.3", true, 0);
        let token = mention_token(&candidate);
        assert_eq!(token, "@opencode-go/muse-spark-1.3-contributor");
        assert!(!token.contains(' '));
        assert_eq!(parse_model_token(&token), Some((None, candidate.id.clone())));
        assert_eq!(parse_model_token("@opencode:muse-x"), Some((Some("opencode".into()), "muse-x".into())));
        assert_eq!(parse_model_token("muse-x"), None);
        assert_eq!(parse_model_token("@"), None);
        assert_eq!(parse_model_token("@con espacio"), None);
    }

    #[test]
    fn sin_coincidencias_la_lista_va_vacia_y_sin_consulta_van_los_mejores() {
        assert!(rank_models(&muses(), "zzz").is_empty());
        let all = vec![
            model("opencode", "opencode/muse-viejo", "Muse Viejo", false, 3),
            model("opencode", "opencode-go/muse-nuevo", "Muse Nuevo", true, 0),
        ];
        let found = ids(rank_models(&all, ""));
        assert_eq!(found, vec!["opencode-go/muse-nuevo".to_string(), "opencode/muse-viejo".to_string()]);
    }

    #[test]
    fn la_lista_conocida_junta_claude_y_drafts_sin_repetir() {
        use super::super::chat::{AcpChoice, AcpConfig as Config, AcpOption};
        use super::super::subscriptions::{Status, Sub};
        let opt = |choices: Vec<(&str, &str)>| AcpOption {
            id: "model".into(),
            name: "Modelo".into(),
            category: "model".into(),
            current: String::new(),
            choices: choices
                .into_iter()
                .map(|(value, name)| AcpChoice { value: value.into(), name: name.into(), description: String::new() })
                .collect(),
        };
        let claude = vec![(String::new(), "Predeterminado".into()), ("opus".into(), "Opus".into())];
        let mut opencode = Config::default();
        opencode.options.push(opt(vec![("opencode-go/muse-spark-1.3-contributor", "Muse Spark 1.3")]));
        let mut cursor = Config::default();
        cursor.options.push(opt(vec![("cursor-agent/muse-x", "")]));
        let drafts = [DraftModels { backend: "opencode", draft: &opencode }, DraftModels { backend: "cursor-agent", draft: &cursor }];
        let subs = [Sub { provider: "opencode-go".into(), status: Status::Active, detail: None }];
        let known = all_known_models(&claude, &drafts, &subs);
        let ids: Vec<&str> = known.iter().map(|c| c.id.as_str()).collect();
        // Sin el vacío del predeterminado; el nombre vacío toma el id.
        assert_eq!(ids, vec!["opus", "opencode-go/muse-spark-1.3-contributor", "cursor-agent/muse-x"]);
        assert_eq!(known[2].name, "cursor-agent/muse-x");
        assert!(known.iter().all(|c| c.usable));
        assert_eq!(known[1].rank, 0);
    }

    #[test]
    fn el_token_es_modelo_solo_si_calza_exacto_con_la_lista() {
        let known = muses();
        assert!(is_model_token("@opencode-go/muse-spark-1.3-contributor", &known));
        assert!(!is_model_token("@opencode-go/muse-spark-1.9-otro", &known));
        assert!(!is_model_token("@src/main.rs", &known));
        assert!(!is_model_token("opencode-go/muse-spark-1.3-contributor", &known));
        assert!(!is_model_token("@", &known));
    }

    #[test]
    fn una_ruta_igual_a_un_id_cuenta_como_modelo_no_como_archivo() {
        let known = muses();
        // El token del modelo no menciona ningún archivo…
        assert!(!mentions_path("usa @opencode-go/muse-spark-1.3-contributor", "opencode-go/muse-spark-1.3-contributor", &known));
        assert!(!mentions_path("usa @opencode-go/muse-spark-1.3-contributor", "muse-spark-1.3-contributor", &known));
        // …pero otra ocurrencia sí cuenta, y sin lista todo es archivo.
        assert!(mentions_path("usa @opencode-go/muse-spark-1.3-contributor y mira @notas.md", "notas.md", &known));
        assert!(mentions_path("mira @notas.md", "notas.md", &known));
        assert!(mentions_path("usa @opencode-go/muse-spark-1.3-contributor", "opencode-go/muse-spark-1.3-contributor", &[]));
        assert!(!mentions_path("nada aquí", "notas.md", &known));
    }
}
