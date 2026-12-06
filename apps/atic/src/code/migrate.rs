//! Traspaso de una conversación a otro proveedor/modelo cuando se acaba la cuota.
//!
//! Ningún proveedor acepta inyectar historial ajeno como sesión nativa: migrar
//! es crear una conversación nueva en el destino cuyo primer mensaje lleva el
//! contexto reconstruido; la original queda intacta.
//!
//! Lógica pura y testeable: sin `gpui`, sin E/S. Los tipos son propios (no se
//! reuse `Chat`, que arrastra `Arc<gpui::Image>`); el paso que lea el `Chat`
//! real y arme el `ChatSnapshot` vive en otro módulo.
//!
//! Reconstrucción híbrida con presupuesto (`budget_chars`, en caracteres):
//! 1. cabecera fija (proyecto/cwd, origen → destino, fecha, qué se omitió),
//! 2. últimos turnos literales (del más nuevo al más viejo hasta ~60 %),
//! 3. `summary_src` con el resto en compacto (el resumen final lo genera otro
//!    paso a partir de este texto fuente),
//! 4. lista de archivos tocados.
//!
//! Pérdida inevitable: las cadenas de pensamiento nunca van literales, los
//! resultados de herramientas van como referencia con un extracto corto (los
//! errores, literales recortados) y las imágenes solo se cuentan.

/// Presupuesto por defecto: ~8k tokens a ~4 caracteres por token.
pub const DEFAULT_BUDGET_CHARS: usize = 32_000;

/// Presupuesto máximo de un paquete: lo pone cada modo (`budget_chars`).
pub const MIN_BUDGET_CHARS: usize = 4000;

/// Cuántos reintentos con paquete más chico si el destino rechaza por tamaño.
pub const MAX_TRANSFER_TRIES: u8 = 2;

/// Un error de herramienta se vuelca literal hasta este largo (en
/// caracteres), con un contador «…+N caracteres fuera». Los errores cortos
/// suelen decir por qué falló algo; sin ellos el destino repite el error.
const TOOL_RESULT_LIMIT: usize = 2000;

/// Un resultado normal (lecturas, salidas) va como referencia con este
/// extracto inicial como mucho (en caracteres): basta para ubicar el turno.
const TOOL_EXTRACT_CHARS: usize = 240;

/// Los turnos recientes ocupan hasta esta fracción del presupuesto.
const RECENT_NUM: usize = 6;
const RECENT_DEN: usize = 10;

/// Un turno ya desligado del `Chat`: texto plano, sin imágenes reales.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotTurn {
    pub user: String,
    pub reply: String,
    pub tools: Vec<SnapshotTool>,
    /// Cuántas imágenes llevaba el turno (se omiten, solo se cuentan).
    pub images: usize,
}

/// Una herramienta usada en un turno, con su resultado ya en texto.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotTool {
    pub name: String,
    pub input_summary: String,
    pub result: Option<String>,
    pub is_error: bool,
}

/// La conversación original, en orden cronológico.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatSnapshot {
    pub title: String,
    pub cwd: String,
    /// Agente/modelo de origen, en palabras (p. ej. «Claude Opus 4.5»).
    pub origin: String,
    pub turns: Vec<SnapshotTurn>,
    pub files: Vec<String>,
}

/// El paquete listo para abrir la conversación de destino. `recent` va en
/// orden cronológico con los resultados ya recortados; `render_prompt` lo
/// vuelve el primer mensaje.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferPackage {
    pub header: String,
    pub recent: Vec<SnapshotTurn>,
    pub summary_src: String,
    pub files: Vec<String>,
    pub omitted: Vec<String>,
}

/// Por qué se acabó la cuota, según el texto del error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaKind {
    /// Límite de velocidad temporal: se puede reintentar o esperar.
    RateLimit,
    /// Cuota del plan agotada o suscripción requerida: toca cambiar de plan.
    QuotaExhausted,
    /// Sin saldo, fondos o créditos: toca pagar o recargar.
    NoBalance,
}

/// Clasifica el texto de un error del proveedor. Insensible a mayúsculas.
/// Devuelve `None` con errores de red/DNS, de login (los maneja otro código)
/// y con cualquier texto que no hable de cuota. El «429» solo cuenta suelto:
/// «14290 líneas» o «puerto 4290» no son cuota.
pub fn quota_error(text: &str) -> Option<QuotaKind> {
    let lower = text.to_lowercase();
    if looks_like_network(&lower) || looks_like_login(&lower) {
        return None;
    }
    if has_rate_limit(&lower) {
        return Some(QuotaKind::RateLimit);
    }
    if has_no_balance(&lower) {
        return Some(QuotaKind::NoBalance);
    }
    if has_quota_exhausted(&lower) {
        return Some(QuotaKind::QuotaExhausted);
    }
    None
}

/// ¿Habla de un fallo de red o DNS antes que de cuota?
fn looks_like_network(lower: &str) -> bool {
    [
        "econnreset",
        "econnrefused",
        "etimedout",
        "enotfound",
        "eai_again",
        "getaddrinfo",
        "socket hang up",
        "network error",
        "connection refused",
        "connection reset",
        "connection timed out",
        "dns error",
        "name resolution",
        "failed to resolve",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// ¿Habla de iniciar sesión? Eso lo maneja otro código, no este detector.
fn looks_like_login(lower: &str) -> bool {
    if has_standalone_code(lower, "401") {
        return true;
    }
    [
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "authentication required",
        "login required",
        "please log in",
        "please login",
        "please sign in",
        "sign in to continue",
        "invalid api key",
        "invalid_api_key",
        "incorrect api key",
        "missing api key",
        "api key missing",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

fn has_rate_limit(lower: &str) -> bool {
    if has_standalone_code(lower, "429") {
        return true;
    }
    [
        "rate limit",
        "rate-limit",
        "rate_limit",
        "too many requests",
        "demasiadas solicitudes",
        "límite de velocidad",
        "limite de velocidad",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

fn has_no_balance(lower: &str) -> bool {
    [
        "insufficient account funds",
        "insufficient funds",
        "insufficient balance",
        "no balance",
        "out of credit",
        "out of credits",
        "billing",
        "facturación",
        "facturacion",
        "saldo insuficiente",
        "sin saldo",
        "fondos insuficientes",
        "sin fondos",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

fn has_quota_exhausted(lower: &str) -> bool {
    [
        "quota exceeded",
        "exceeded your quota",
        "exceeded quota",
        "quota exhausted",
        "quota limit",
        "over quota",
        "out of quota",
        "usage limit",
        "usage quota",
        "limit reached",
        "plan limit",
        "go subscription required",
        "go subscription is required",
        "subscription is required",
        "subscription required",
        "cuota excedida",
        "cuota agotada",
        "excediste tu cuota",
        "se acabó tu cuota",
        "se acabo tu cuota",
        "límite de uso",
        "limite de uso",
        "límite del plan",
        "limite del plan",
        "sin cupo",
        "cupo agotado",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// ¿Trae `code` suelto, sin dígito pegado? («error 429» sí; «14290» no).
fn has_standalone_code(lower: &str, code: &str) -> bool {
    let bytes = lower.as_bytes();
    let code = code.as_bytes();
    if code.len() > bytes.len() {
        return false;
    }
    let mut i = 0;
    while i + code.len() <= bytes.len() {
        if &bytes[i..i + code.len()] == code {
            let before = i.checked_sub(1).map(|j| bytes[j]).is_some_and(|b| b.is_ascii_digit());
            let after = bytes.get(i + code.len()).is_some_and(|b| b.is_ascii_digit());
            if !before && !after {
                return true;
            }
            i += code.len();
        } else {
            i += 1;
        }
    }
    false
}

/// Arma el paquete de traspaso sin pasarse nunca de `budget_chars`
/// (lo que rinde `render_prompt`, cabecera incluida, en bytes, que acota
/// también los caracteres). Con un presupuesto absurdamente chico recorta con
/// aviso en vez de pánico; con 0 devuelve el paquete vacío.
pub fn build_transfer(snapshot: &ChatSnapshot, target: &str, budget_chars: usize) -> TransferPackage {
    let mut files = snapshot.files.clone();
    files.sort();
    files.dedup();

    if budget_chars == 0 {
        return TransferPackage { header: String::new(), recent: Vec::new(), summary_src: String::new(), files: Vec::new(), omitted: Vec::new() };
    }

    // Los recientes se toman del más nuevo al más viejo hasta ~60 % del
    // presupuesto (un sufijo: lo que queda fuera es siempre lo más viejo).
    // Si ni el último entra, igual se lleva él solo: el bucle de ajuste de
    // abajo lo recorta antes que dejar la migración sin lo último.
    let recent_cap = budget_chars * RECENT_NUM / RECENT_DEN;
    let formatted: Vec<String> =
        snapshot.turns.iter().enumerate().map(|(i, turn)| format_turn(i + 1, &clipped_turn(turn))).collect();
    let mut recent_idx: Vec<usize> = Vec::new();
    let mut used = 0;
    for (i, text) in formatted.iter().enumerate().rev() {
        let size = text.len() + 2;
        if !recent_idx.is_empty() && used + size > recent_cap {
            break;
        }
        recent_idx.push(i);
        used += size;
    }
    recent_idx.reverse();

    let total_images: usize = snapshot.turns.iter().map(|turn| turn.images).sum();
    // Turnos que no van literales, en orden cronológico.
    let older: Vec<(usize, &SnapshotTurn)> = snapshot
        .turns
        .iter()
        .enumerate()
        .filter(|(i, _)| !recent_idx.contains(i))
        .map(|(i, turn)| (i + 1, turn))
        .collect();
    let mut summary_src = older.iter().map(|(n, turn)| compact_turn(*n, turn)).collect::<Vec<_>>().join("\n");

    // Ajuste final: primero se recorta el resumen, después se sueltan
    // recientes (el más viejo primero), después archivos y al último la
    // cabecera con aviso. Cada vuelta rearma lo omitido y la cabecera para
    // que no se desfase lo que cuentan.
    loop {
        let omitted = build_omitted(total_images, snapshot.turns.len() - recent_idx.len(), &snapshot.turns);
        let header = build_header(snapshot, target, &omitted);
        let recent: Vec<SnapshotTurn> = recent_idx.iter().map(|i| clipped_turn(&snapshot.turns[*i])).collect();
        let package =
            TransferPackage { header, recent, summary_src: summary_src.clone(), files: files.clone(), omitted };
        let over = render_prompt(&package).len().saturating_sub(budget_chars);
        if over == 0 {
            return package;
        }
        if !summary_src.is_empty() {
            let keep = summary_src.len().saturating_sub(over);
            summary_src = cut_with_notice(&summary_src, keep);
        } else if !recent_idx.is_empty() {
            // Se suelta el más viejo, pero su compacto se guarda al final del
            // resumen (es más nuevo que lo ya resumido): no se pierde en
            // silencio. Cada vuelta consume un reciente, así que termina.
            let dropped = recent_idx.remove(0);
            let line = compact_turn(dropped + 1, &snapshot.turns[dropped]);
            if summary_src.is_empty() {
                summary_src = line;
            } else {
                summary_src.push('\n');
                summary_src.push_str(&line);
            }
        } else if !files.is_empty() {
            files.pop();
        } else {
            let header = cut_with_notice(&package.header, budget_chars);
            return TransferPackage { header, recent: Vec::new(), summary_src: String::new(), files: Vec::new(), omitted: Vec::new() };
        }
    }
}

/// El primer mensaje de la conversación de destino. `build_transfer` ya deja
/// el paquete para que rinda dentro del presupuesto; esta función solo arma.
pub fn render_prompt(package: &TransferPackage) -> String {
    let mut out = package.header.clone();
    if !package.recent.is_empty() {
        out.push_str("\n\n## Últimos turnos (literales)\n");
        for (i, turn) in package.recent.iter().enumerate() {
            if i > 0 {
                out.push_str("\n\n");
            }
            out.push_str(&format_turn(i + 1, turn));
        }
    }
    if !package.summary_src.is_empty() {
        out.push_str("\n\n## Contexto anterior (resumen fuente)\n");
        out.push_str(&package.summary_src);
    }
    if !package.files.is_empty() {
        out.push_str("\n\n## Archivos tocados\n");
        for (i, file) in package.files.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(file);
        }
    }
    out
}

/// Lo que se omitió, en palabras: imágenes, turnos que van resumidos y el
/// razonamiento interno (las cadenas de pensamiento nunca van literales).
fn build_omitted(total_images: usize, summarized: usize, turns: &[SnapshotTurn]) -> Vec<String> {
    let mut omitted = Vec::new();
    if total_images > 0 {
        omitted.push(if total_images == 1 { "1 imagen".to_string() } else { format!("{total_images} imágenes") });
    }
    if summarized > 0 {
        omitted.push(
            if summarized == 1 { "1 turno resumido".to_string() } else { format!("{summarized} turnos resumidos") },
        );
    }
    if !turns.is_empty() {
        omitted.push("razonamiento interno".to_string());
    }
    omitted
}

fn build_header(snapshot: &ChatSnapshot, target: &str, omitted: &[String]) -> String {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let omitted = if omitted.is_empty() { "nada".to_string() } else { omitted.join("; ") };
    format!(
        "Esta conversación viene de {}; sigue desde acá con {target}.\nProyecto: {} ({})\nFecha del traspaso: {date}\nTen en cuenta lo que se omitió: {omitted}.",
        snapshot.origin, snapshot.title, snapshot.cwd
    )
}

/// El turno con cada resultado ya resumido: referencia con extracto (o el
/// error literal). Lo que rinde `render_prompt` ya cabe en el presupuesto.
fn clipped_turn(turn: &SnapshotTurn) -> SnapshotTurn {
    let mut clipped = turn.clone();
    for tool in &mut clipped.tools {
        if let Some(result) = tool.result.clone() {
            tool.result = Some(tool_reference(&tool.name, &tool.input_summary, &result, tool.is_error));
        }
    }
    clipped
}

/// Un resultado como referencia con un extracto corto: qué se leyó o ejecutó
/// y cuánto trajo, más el principio para ubicar el turno. Un `package.json`
/// entero no viaja literal: «leyó package.json (2.300 caracteres)». Los
/// errores sí van literales (recortados): sin ellos el destino repite el fallo.
fn tool_reference(name: &str, input: &str, result: &str, is_error: bool) -> String {
    if is_error {
        return clip_result(result);
    }
    let chars = result.chars().count();
    let input = input.trim();
    let what = tool_verb(name, input);
    let extract = take_chars(result.trim(), TOOL_EXTRACT_CHARS);
    let more = chars > TOOL_EXTRACT_CHARS;
    if more {
        format!("{what} ({} caracteres). Extracto: {extract}…", grouped(chars))
    } else {
        format!("{what} ({} caracteres). Extracto: {extract}", grouped(chars))
    }
}

/// Qué hizo la herramienta, en palabras: el verbo según su nombre y su
/// entrada ya resumida. El texto del aviso va en español, como la cabecera.
fn tool_verb(name: &str, input: &str) -> String {
    if input.is_empty() {
        return format!("usó {name}");
    }
    match name {
        "Read" => format!("leyó {input}"),
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => format!("escribió {input}"),
        "Bash" => format!("ejecutó `{input}`"),
        "Grep" | "Glob" => format!("buscó {input}"),
        "WebFetch" => format!("leyó {input}"),
        "WebSearch" => format!("buscó {input}"),
        "Task" | "Agent" => format!("delegó {input}"),
        _ => format!("{name}: {input}"),
    }
}

/// `1234567` → `1.234.567` (miles con punto, como en el resto del aviso).
fn grouped(n: usize) -> String {
    let digits: Vec<char> = n.to_string().chars().collect();
    let mut out = String::new();
    for (i, ch) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(*ch);
    }
    out
}

/// El resultado recortado a `TOOL_RESULT_LIMIT` caracteres con su contador.
/// Mismo patrón que `clip()` en `chat.rs`, pero en texto plano.
fn clip_result(result: &str) -> String {
    if result.chars().count() <= TOOL_RESULT_LIMIT {
        return result.to_string();
    }
    let head = take_chars(result, TOOL_RESULT_LIMIT);
    let rest = result.chars().count() - TOOL_RESULT_LIMIT;
    format!("{head}\n…+{rest} caracteres fuera")
}

/// El turno que no entra literal, en compacto: usuario y primera línea de la
/// respuesta (el resumen final lo genera otro paso desde este texto fuente).
fn compact_turn(n: usize, turn: &SnapshotTurn) -> String {
    let first = turn.reply.lines().find(|line| !line.trim().is_empty()).unwrap_or("(sin respuesta)");
    format!("- Turno {n}: {} → {}", take_chars(turn.user.trim(), 300), take_chars(first.trim(), 300))
}

fn format_turn(n: usize, turn: &SnapshotTurn) -> String {
    let mut out = format!("--- Turno {n} ---\nTú: {}\nRespuesta: {}", turn.user.trim_end(), turn.reply.trim_end());
    for tool in &turn.tools {
        match &tool.result {
            Some(result) => {
                if tool.is_error {
                    out.push_str(&format!("\n[{}: {}]\n  (error) {result}", tool.name, tool.input_summary));
                } else {
                    // La referencia ya dice la herramienta y su entrada.
                    out.push_str(&format!("\n{result}"));
                }
            }
            None => out.push_str(&format!("\n[{}: {}]\n  (sin resultado)", tool.name, tool.input_summary)),
        }
    }
    if turn.images > 0 {
        out.push_str(&format!(
            "\n({} {})",
            turn.images,
            if turn.images == 1 { "imagen omitida" } else { "imágenes omitidas" }
        ));
    }
    out
}

/// `s` recortado a como mucho `max` bytes, en límite de `char` (nunca parte
/// un UTF-8 a la mitad). Si recorta, avisa al final.
fn cut_with_notice(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    const NOTICE: &str = "…(recortado por presupuesto)";
    if max <= NOTICE.len() {
        return take_bytes(s, max).to_string();
    }
    format!("{}{NOTICE}", take_bytes(s, max - NOTICE.len()))
}

/// Las primeras `max` rayas de `s`, sin cortar UTF-8 a la mitad.
fn take_bytes(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Los primeros `max` caracteres de `s`.
fn take_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            break;
        }
        out.push(ch);
    }
    out
}

// --- Migración a otro proveedor/modelo (paso 4) -------------------------------
//
// Solo lógica y estado, sin vista. `CodeView` (`super`) usa estos tipos para
// `migrate_blockers` / `migrate_preview` / `migrate_chat`; la vista (paso
// posterior) los llamará para el diálogo y el aviso de cuota.
//
// Las tablas de rangos duplican a propósito las de `super::delegate`
// (`mode_rank`, `acp_mode_as_claude`, `capped_acp_mode`): este módulo es puro
// y testeable, sin `gpui`; si cambian los modos de un agente, hay que
// actualizarlas aquí también.

/// Cuánto contexto se lleva la migración: resumido (el default) o todo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
    /// El default: `DEFAULT_BUDGET_CHARS` y el resto en `summary_src`.
    Summary,
    /// Presupuesto grande para llevarse todo lo posible en literal.
    Full,
}

impl TransferMode {
    /// El presupuesto en caracteres de cada modo.
    pub fn budget_chars(&self) -> usize {
        match self {
            TransferMode::Summary => DEFAULT_BUDGET_CHARS,
            TransferMode::Full => FULL_BUDGET_CHARS,
        }
    }
}

/// Presupuesto grande de «Llevar todo»: ~50k tokens a ~4 caracteres por token.
pub const FULL_BUDGET_CHARS: usize = 200_000;

/// Límite de contexto conocido del destino, en tokens. Conservador: lo que
/// cada proveedor documenta para sus modelos de frente; lo desconocido supone
/// 100k. Sirve para ajustar el presupuesto y dejar margen, no como medida
/// exacta (el reintento con paquete más chico cubre el resto).
fn dest_context_tokens(agent: &str) -> usize {
    match agent.trim().to_lowercase().as_str() {
        "claude" => 200_000,
        "codex" => 400_000,
        "opencode" => 200_000,
        "cursor" | "cursor-agent" => 200_000,
        "grok" => 2_000_000,
        "antigravity" | "agy" => 1_000_000,
        _ => 100_000,
    }
}

/// El presupuesto en caracteres para el destino, con margen: como mucho un
/// cuarto del contexto en resumido y la mitad en «llevar todo», acotados por
/// arriba (`DEFAULT`/`FULL`) y por abajo (`MIN_BUDGET_CHARS`). Así un modelo
/// chico no recibe de entrada un paquete que lo rebota.
pub fn budget_for(agent: &str, _model: &str, mode: TransferMode) -> usize {
    let limit = dest_context_tokens(agent).saturating_mul(4);
    let wanted = match mode {
        TransferMode::Summary => limit / 4,
        TransferMode::Full => limit / 2,
    };
    wanted.clamp(MIN_BUDGET_CHARS, mode.budget_chars())
}

/// ¿Rechazó el destino por tamaño del mensaje? Patrones de ventana de
/// contexto llena o cuerpo demasiado grande; la cuota y el login los decide
/// otro código (`quota_error`). `true`: vale reintentar con menos contexto.
pub fn is_too_large_error(text: &str) -> bool {
    if quota_error(text).is_some() {
        return false;
    }
    let lower = text.to_lowercase();
    // Cuota, saldo y login no son tamaño: no se achica nada reintentando.
    if ["quota", "cuota", "cupo", "rate limit", "rate-limit", "billing", "factura", "credit", "crédit", "balance", "saldo", "payment", "pago", "login", "sign in", "unauthorized", "unauthenticated", "api key"]
        .iter()
        .any(|hint| lower.contains(hint))
    {
        return false;
    }
    [
        "too long",
        "too many tokens",
        "maximum context",
        "max context",
        "context length",
        "context_length",
        "token limit",
        "max_tokens",
        "input exceeds",
        "exceeds the maximum",
        "maximum input",
        "prompt too large",
        "prompt is too large",
        "content too large",
        "request too large",
        "request entity too large",
        "payload too large",
        "message too large",
        "message is too big",
        "input too big",
        "contexto",
        "demasiado largo",
        "demasiado grande",
        "muy largo",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
        || has_standalone_code(&lower, "413")
}

/// A dónde se migra: `"claude"` o un id de agente ACP (`codex`, `opencode`,
/// `cursor`, `grok`, `antigravity`; se aceptan los CLI `cursor-agent` y `agy`).
/// `model`/`effort` vacíos son los del destino por defecto; `mode` es el modo
/// de permisos que ya confirmó el usuario en la vista (si lo hay).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateTarget {
    pub agent: String,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
}

/// El destino ya normalizado: Claude o el CLI del agente ACP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrateAgent {
    Claude,
    Acp(&'static str),
}

/// El `agent` de `MigrateTarget` a `MigrateAgent`. `None`: desconocido.
pub fn migrate_agent(agent: &str) -> Option<MigrateAgent> {
    match agent.trim().to_lowercase().as_str() {
        "claude" => Some(MigrateAgent::Claude),
        "codex" => Some(MigrateAgent::Acp("codex")),
        "opencode" => Some(MigrateAgent::Acp("opencode")),
        "cursor" | "cursor-agent" => Some(MigrateAgent::Acp("cursor-agent")),
        "grok" => Some(MigrateAgent::Acp("grok")),
        "antigravity" | "agy" => Some(MigrateAgent::Acp("agy")),
        _ => None,
    }
}

/// Por qué no se puede migrar ahora (para habilitar o no el botón).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrateBlock {
    Busy,
    Starting,
    PendingPermissions,
    LiveSubagents,
    NoMessages,
    SameTarget,
}

impl MigrateBlock {
    /// La clave i18n del motivo, en `pill.es.json`/`pill.en.json`.
    pub fn reason_key(&self) -> &'static str {
        match self {
            MigrateBlock::Busy => "pill.code.migrate.blockBusy",
            MigrateBlock::Starting => "pill.code.migrate.blockStarting",
            MigrateBlock::PendingPermissions => "pill.code.migrate.blockPermissions",
            MigrateBlock::LiveSubagents => "pill.code.migrate.blockSubagents",
            MigrateBlock::NoMessages => "pill.code.migrate.blockEmpty",
            MigrateBlock::SameTarget => "pill.code.migrate.blockSame",
        }
    }
}

/// Lo que mostrará la vista previa: conteos, tamaño y el prompt ya renderizado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigratePreview {
    /// Turnos que van literales en el primer mensaje.
    pub literal_turns: usize,
    /// Turnos que van en el resumen fuente.
    pub summarized_turns: usize,
    /// Archivos tocados listados.
    pub files: usize,
    /// Imágenes del origen que se omiten (solo se cuentan).
    pub images_omitted: usize,
    /// El destino puede no aceptar imágenes: como no se sabe, se indica en
    /// la vista como «posiblemente». Siempre que haya omitidas.
    pub images_maybe_unsupported: bool,
    /// Tamaño estimado en caracteres (`prompt.len()`).
    pub chars: usize,
    /// El primer mensaje de la conversación nueva, ya renderizado.
    pub prompt: String,
}

/// Lo que se sugiere como modo de permisos del destino.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeSuggestion {
    /// El modo sugerido (id del destino); `None`: que elija el usuario.
    pub mode: Option<String>,
    /// El modo es el equivalente exacto del origen.
    pub exact: bool,
    /// El origen no preguntaba (`bypassPermissions` o «Permitir todo»): nunca
    /// se hereda en silencio; la vista debe pedir confirmación.
    pub was_bypass: bool,
}

/// Qué tanto deja hacer un modo de Claude, de menos a más permisivo. Como
/// `mode_rank` en `delegate.rs`.
fn claude_rank(mode: &str) -> Option<u8> {
    match mode {
        "plan" => Some(0),
        "default" => Some(1),
        "acceptEdits" => Some(2),
        "bypassPermissions" => Some(3),
        _ => None,
    }
}

/// El modo del origen en términos de Claude. `origin_allows_all` es
/// «Permitir todo» (`permissions::allows_all`): cuenta como no preguntar.
/// Los ids de modos ACP se traducen como en `acp_mode_as_claude` de
/// `delegate.rs` (unión de todos los agentes); lo desconocido pregunta.
fn origin_as_claude(origin_mode: Option<&str>, origin_allows_all: bool) -> &'static str {
    if origin_allows_all {
        return "bypassPermissions";
    }
    match origin_mode {
        Some("bypassPermissions") => "bypassPermissions",
        Some("plan") => "plan",
        Some("default") => "default",
        Some("acceptEdits") => "acceptEdits",
        Some("full-access") => "bypassPermissions",
        Some("workspace-write") => "acceptEdits",
        Some("auto") => "bypassPermissions",
        Some("accept-edits") => "acceptEdits",
        Some("read-only") | Some("ask") => "plan",
        _ => "default",
    }
}

/// Qué tanto deja hacer un modo ACP, en la escala de Claude. Como
/// `capped_acp_mode` en `delegate.rs`: lo desconocido pregunta (`default`).
fn acp_rank(cli: &str, mode: &str) -> u8 {
    match (cli, mode) {
        ("codex", "read-only") => 0,
        ("codex", "workspace-write") => 2,
        ("codex", "full-access") => 3,
        ("agy", "plan") => 0,
        ("agy", "default") => 1,
        ("agy", "accept-edits") => 2,
        ("agy", "auto") => 3,
        (_, "read-only" | "plan" | "ask") => 0,
        _ => 1,
    }
}

/// Un modo ACP con el que el agente no pregunta antes de actuar. Solo estos
/// se excluyen al sugerir desde un origen que no preguntaba; los demás
/// agentes (OpenCode, Cursor, Grok) no tienen uno conocido.
fn acp_asks(cli: &str, mode: &str) -> bool {
    !matches!((cli, mode), ("codex", "full-access") | ("agy", "auto"))
}

/// Lleva el modo del origen a la escala de Claude y de ahí al destino. Si el
/// destino es Claude, el mismo modo (o el inmediatamente menos permisivo si
/// el origen no preguntaba); si es ACP, el más cercano en permisividad de
/// los que ofrece (`target_modes` como `(id, nombre)`). `exact` es falso si
/// hubo que aproximar o si el origen era `bypassPermissions`: en ese caso la
/// sugerencia nunca es un modo que no pregunta (`was_bypass` para que la
/// vista lo confirme). Sin modos o sin destino conocido, `mode` es `None`.
pub fn suggest_permission_mode(
    origin_mode: Option<&str>,
    origin_allows_all: bool,
    target: &str,
    target_modes: &[(String, String)],
) -> ModeSuggestion {
    let origin = origin_as_claude(origin_mode, origin_allows_all);
    let was_bypass = origin == "bypassPermissions";
    let origin_rank = claude_rank(origin).unwrap_or(1);
    match migrate_agent(target) {
        Some(MigrateAgent::Claude) => {
            if was_bypass {
                // «Permitir todo» nunca se hereda: lo más abierto que pregunta.
                ModeSuggestion { mode: Some("acceptEdits".to_string()), exact: false, was_bypass: true }
            } else {
                ModeSuggestion { mode: Some(origin.to_string()), exact: true, was_bypass: false }
            }
        }
        Some(MigrateAgent::Acp(cli)) => {
            if target_modes.is_empty() {
                return ModeSuggestion { mode: None, exact: false, was_bypass };
            }
            if was_bypass {
                let mut asking: Vec<&(String, String)> =
                    target_modes.iter().filter(|(id, _)| acp_asks(cli, id)).collect();
                if asking.is_empty() {
                    return ModeSuggestion { mode: None, exact: false, was_bypass: true };
                }
                asking.sort_by_key(|(id, _)| acp_rank(cli, id));
                let best = asking.last().map(|(id, _)| id.clone()).unwrap_or_default();
                return ModeSuggestion { mode: Some(best), exact: false, was_bypass: true };
            }
            // El más cercano en permisividad; en empate, el que pregunta más.
            let mut by_closeness: Vec<&(String, String)> = target_modes.iter().collect();
            by_closeness.sort_by_key(|(id, _)| {
                let rank = acp_rank(cli, id);
                (rank.abs_diff(origin_rank), rank)
            });
            let best = by_closeness.first().map(|(id, _)| id.clone()).unwrap_or_default();
            let exact = acp_rank(cli, &best) == origin_rank;
            ModeSuggestion { mode: Some(best), exact, was_bypass: false }
        }
        None => ModeSuggestion { mode: None, exact: false, was_bypass },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turno(user: &str, reply: &str) -> SnapshotTurn {
        SnapshotTurn { user: user.to_string(), reply: reply.to_string(), tools: Vec::new(), images: 0 }
    }

    fn conversacion(n: usize) -> ChatSnapshot {
        ChatSnapshot {
            title: "Mi proyecto".to_string(),
            cwd: "/casa/proyecto".to_string(),
            origin: "Claude Opus 4.5".to_string(),
            turns: (1..=n).map(|i| turno(&format!("pregunta {i}"), &format!("respuesta {i}"))).collect(),
            files: vec!["src/main.rs".to_string()],
        }
    }

    #[test]
    fn el_renderizado_nunca_excede_el_presupuesto() {
        let mut snapshot = conversacion(6);
        snapshot.turns[0] = SnapshotTurn {
            user: "mira esto".to_string(),
            reply: "listo".to_string(),
            tools: vec![SnapshotTool {
                name: "Read".to_string(),
                input_summary: "src/main.rs".to_string(),
                result: Some("x".repeat(5000)),
                is_error: false,
            }],
            images: 3,
        };
        for budget in [DEFAULT_BUDGET_CHARS, 2000, 500, 200, 100, 50, 10, 1] {
            let package = build_transfer(&snapshot, "Codex GPT-5", budget);
            let rendered = render_prompt(&package);
            assert!(rendered.len() <= budget, "presupuesto {budget}: rindió {}", rendered.len());
        }
        let empty = build_transfer(&snapshot, "Codex GPT-5", 0);
        assert_eq!(render_prompt(&empty), "");
    }

    #[test]
    fn los_recientes_van_en_orden_cronologico() {
        let package = build_transfer(&conversacion(4), "Codex GPT-5", DEFAULT_BUDGET_CHARS);
        assert_eq!(package.recent.len(), 4);
        for (i, turn) in package.recent.iter().enumerate() {
            assert_eq!(turn.user, format!("pregunta {}", i + 1));
        }
        assert!(package.summary_src.is_empty());
        assert_eq!(package.omitted, vec!["razonamiento interno".to_string()]);
    }

    #[test]
    fn con_poco_presupuesto_solo_van_los_ultimos() {
        // Turnos largos para que lo viejo no quepa en el ~60 % y sí en el resumen.
        let mut snapshot = conversacion(0);
        snapshot.turns = (1..=6)
            .map(|i| turno(&format!("pregunta {i}"), &format!("hecho {i}\n{}", "detalle ".repeat(60))))
            .collect();
        let package = build_transfer(&snapshot, "Codex GPT-5", 2000);
        assert!(!package.recent.is_empty());
        // El último siempre se lleva: migrar sin lo último no sirve.
        assert_eq!(package.recent.last().unwrap().user, "pregunta 6");
        // Y lo que no entró va al resumen, en orden.
        assert!(package.summary_src.contains("pregunta 1"));
        assert!(!package.summary_src.contains("pregunta 6"));
        assert!(package.omitted.iter().any(|o| o.contains("resumido")));
        assert!(render_prompt(&package).len() <= 2000);
    }

    #[test]
    fn el_resultado_largo_se_trunca_con_contador_exacto() {
        let result = "x".repeat(TOOL_RESULT_LIMIT + 5);
        let clipped = clip_result(&result);
        let (head, note) = clipped.split_once("\n…+").unwrap();
        assert_eq!(head.chars().count(), TOOL_RESULT_LIMIT);
        assert_eq!(note, "5 caracteres fuera");
        assert_eq!(clip_result("corto"), "corto");
        assert_eq!(clip_result(&"x".repeat(TOOL_RESULT_LIMIT)), "x".repeat(TOOL_RESULT_LIMIT));
    }

    #[test]
    fn el_corte_no_parte_el_utf8_a_la_mitad() {
        // Emojis y tildes justo en el borde del recorte.
        let result = "🎉".repeat(TOOL_RESULT_LIMIT + 10);
        let clipped = clip_result(&result);
        assert_eq!(clipped.chars().take(TOOL_RESULT_LIMIT).count(), TOOL_RESULT_LIMIT);
        assert!(clipped.ends_with("10 caracteres fuera"));
        let accented = "áéíóúñ".repeat(500);
        let cut = cut_with_notice(&accented, 100);
        assert!(cut.len() <= 100);
        assert!(cut.ends_with("…(recortado por presupuesto)"));
        assert!(cut.is_char_boundary(cut.len()));
        // Un presupuesto minúsculo con tildes no entra en pánico.
        let mut snapshot = conversacion(2);
        snapshot.turns[0].reply = "camión 🚚 árbol".to_string();
        let package = build_transfer(&snapshot, "Grok", 60);
        assert!(render_prompt(&package).len() <= 60);
    }

    #[test]
    fn los_archivos_se_deduplican_y_ordenan() {
        let mut snapshot = conversacion(1);
        snapshot.files = vec!["b.rs".to_string(), "a.rs".to_string(), "b.rs".to_string()];
        let package = build_transfer(&snapshot, "Codex GPT-5", DEFAULT_BUDGET_CHARS);
        assert_eq!(package.files, vec!["a.rs".to_string(), "b.rs".to_string()]);
        assert!(render_prompt(&package).contains("- a.rs\n- b.rs"));
    }

    #[test]
    fn lo_omitido_cuenta_imagenes_y_resumenes() {
        let mut snapshot = conversacion(3);
        snapshot.turns[0].images = 2;
        snapshot.turns[2].images = 1;
        // Presupuesto bajo el render completo para forzar la ruta de recorte.
        let full = render_prompt(&build_transfer(&snapshot, "Codex GPT-5", DEFAULT_BUDGET_CHARS)).len();
        assert!(full > 300, "el caso necesita holgura para recortar: {full}");
        let package = build_transfer(&snapshot, "Codex GPT-5", full - 200);
        assert!(package.omitted.iter().any(|o| o == "3 imágenes"));
        assert!(package.omitted.iter().any(|o| o.contains("resumido")));
        assert!(package.omitted.contains(&"razonamiento interno".to_string()));
        assert!(package.header.contains("3 imágenes"));
        assert!(package.header.contains("Claude Opus 4.5"));
        assert!(package.header.contains("Codex GPT-5"));
        assert!(render_prompt(&package).len() <= full - 200);
    }

    #[test]
    fn el_resumen_compacto_lleva_usuario_y_primera_linea() {
        let mut snapshot = conversacion(0);
        snapshot.turns = vec![
            turno("¿cómo va el parser?", &format!("Bien.\n{}", "Segunda línea larga. ".repeat(40))),
            turno("¿y los tests?", "pasan"),
        ];
        let package = build_transfer(&snapshot, "Codex GPT-5", 700);
        assert_eq!(package.recent.len(), 1);
        assert_eq!(package.recent[0].user, "¿y los tests?");
        assert!(package.summary_src.contains("¿cómo va el parser?"));
        assert!(package.summary_src.contains("Bien."));
        assert!(!package.summary_src.contains("Segunda línea"));
    }

    #[test]
    fn el_detector_reconoce_cada_tipo() {
        for text in [
            "Rate limit exceeded",
            "RATE LIMIT exceeded, retry later",
            "Error 429: slow down",
            "HTTP 429 Too Many Requests",
            "Demasiadas solicitudes, espera un poco",
        ] {
            assert_eq!(quota_error(text), Some(QuotaKind::RateLimit), "{text}");
        }
        for text in [
            "You exceeded your quota",
            "quota exceeded for this month",
            "usage limit reached",
            "limit reached, upgrade your plan",
            "plan limit exceeded",
            "An active OpenCode Go subscription is required to use Go models.",
            "Se acabó tu cuota del plan",
            "Límite de uso alcanzado",
        ] {
            assert_eq!(quota_error(text), Some(QuotaKind::QuotaExhausted), "{text}");
        }
        for text in [
            "Insufficient account funds",
            "insufficient funds, add credits",
            "out of credits",
            "no balance left",
            "Billing issue: update your payment method",
            "Saldo insuficiente para seguir",
        ] {
            assert_eq!(quota_error(text), Some(QuotaKind::NoBalance), "{text}");
        }
    }

    #[test]
    fn el_detector_evita_falsos_positivos() {
        // «Rate limit exceeded» es cuota aunque otro código lo trate aparte.
        assert_eq!(quota_error("OpenCode: Rate limit exceeded"), Some(QuotaKind::RateLimit));
        for text in [
            "procesó 14290 líneas sin errores",
            "escucha en el puerto 4290",
            "limit the results to 10",
            "Error: ECONNRESET while fetching",
            "getaddrinfo ENOTFOUND api.ejemplo.cl",
            "Error: Not logged in. Run `codex login`",
            "401 Unauthorized",
            "Please sign in to continue",
            "todo listo, sin errores",
            "",
        ] {
            assert_eq!(quota_error(text), None, "{text}");
        }
    }

    fn modos(ids: &[&str]) -> Vec<(String, String)> {
        ids.iter().map(|id| (id.to_string(), id.to_string())).collect()
    }

    #[test]
    fn el_destino_se_normaliza_por_nombre_o_cli() {
        assert_eq!(migrate_agent("claude"), Some(MigrateAgent::Claude));
        assert_eq!(migrate_agent("Codex"), Some(MigrateAgent::Acp("codex")));
        assert_eq!(migrate_agent("cursor"), Some(MigrateAgent::Acp("cursor-agent")));
        assert_eq!(migrate_agent("cursor-agent"), Some(MigrateAgent::Acp("cursor-agent")));
        assert_eq!(migrate_agent("antigravity"), Some(MigrateAgent::Acp("agy")));
        assert_eq!(migrate_agent("agy"), Some(MigrateAgent::Acp("agy")));
        assert_eq!(migrate_agent("otro"), None);
    }

    #[test]
    fn el_modo_equivalente_llega_igual() {
        // Claude → Claude: el mismo.
        let got = suggest_permission_mode(Some("acceptEdits"), false, "claude", &[]);
        assert_eq!(got, ModeSuggestion { mode: Some("acceptEdits".to_string()), exact: true, was_bypass: false });
        // ACP → Claude: el modo del agente en términos de Claude.
        let got = suggest_permission_mode(Some("workspace-write"), false, "claude", &[]);
        assert_eq!(got, ModeSuggestion { mode: Some("acceptEdits".to_string()), exact: true, was_bypass: false });
        // Lo desconocido pregunta.
        let got = suggest_permission_mode(Some("raro"), false, "claude", &[]);
        assert_eq!(got.mode.as_deref(), Some("default"));
    }

    #[test]
    fn a_acp_se_elige_el_mas_cercano() {
        let codex = modos(&["read-only", "workspace-write", "full-access"]);
        // Claude «default» equidista de solo-lectura y escribir: gana el que pregunta más.
        let got = suggest_permission_mode(Some("default"), false, "codex", &codex);
        assert_eq!(got, ModeSuggestion { mode: Some("read-only".to_string()), exact: false, was_bypass: false });
        // Claude «acceptEdits» sí tiene equivalente exacto en Codex.
        let got = suggest_permission_mode(Some("acceptEdits"), false, "codex", &codex);
        assert_eq!(got, ModeSuggestion { mode: Some("workspace-write".to_string()), exact: true, was_bypass: false });
        // Sin modos no hay sugerencia.
        let got = suggest_permission_mode(Some("default"), false, "codex", &[]);
        assert_eq!(got.mode, None);
    }

    #[test]
    fn permitir_todo_nunca_se_hereda() {
        // A Claude: lo más abierto que pregunta, y la vista debe confirmarlo.
        let got = suggest_permission_mode(Some("bypassPermissions"), false, "claude", &[]);
        assert_eq!(got, ModeSuggestion { mode: Some("acceptEdits".to_string()), exact: false, was_bypass: true });
        // «Permitir todo» en memoria cuenta igual que el modo.
        let got = suggest_permission_mode(Some("default"), true, "claude", &[]);
        assert_eq!(got.was_bypass, true);
        assert_ne!(got.mode.as_deref(), Some("bypassPermissions"));
        // A Codex: acceso total excluido aunque sea lo más cercano.
        let codex = modos(&["read-only", "workspace-write", "full-access"]);
        let got = suggest_permission_mode(Some("bypassPermissions"), false, "codex", &codex);
        assert_eq!(got, ModeSuggestion { mode: Some("workspace-write".to_string()), exact: false, was_bypass: true });
        // Si solo ofrece no preguntar, no hay sugerencia.
        let got = suggest_permission_mode(Some("bypassPermissions"), false, "codex", &modos(&["full-access"]));
        assert_eq!(got, ModeSuggestion { mode: None, exact: false, was_bypass: true });
    }

    #[test]
    fn cada_bloqueo_tiene_su_clave_i18n() {
        assert_eq!(MigrateBlock::Busy.reason_key(), "pill.code.migrate.blockBusy");
        assert_eq!(MigrateBlock::Starting.reason_key(), "pill.code.migrate.blockStarting");
        assert_eq!(MigrateBlock::PendingPermissions.reason_key(), "pill.code.migrate.blockPermissions");
        assert_eq!(MigrateBlock::LiveSubagents.reason_key(), "pill.code.migrate.blockSubagents");
        assert_eq!(MigrateBlock::NoMessages.reason_key(), "pill.code.migrate.blockEmpty");
        assert_eq!(MigrateBlock::SameTarget.reason_key(), "pill.code.migrate.blockSame");
    }

    #[test]
    fn el_presupuesto_grande_es_mayor_que_el_default() {
        assert_eq!(TransferMode::Summary.budget_chars(), DEFAULT_BUDGET_CHARS);
        assert!(TransferMode::Full.budget_chars() > DEFAULT_BUDGET_CHARS);
    }

    #[test]
    fn el_resultado_normal_va_como_referencia_con_extracto() {
        let package = "{\n  \"name\": \"x\"\n}".to_string() + &"y".repeat(2283);
        assert_eq!(package.chars().count(), 2300);
        let got = tool_reference("Read", "package.json", &package, false);
        assert!(got.starts_with("leyó package.json (2.300 caracteres). Extracto:"), "{got}");
        assert!(got.chars().count() < 400, "corto, no los 2.300 literales");
        // Corto: igual va con su tamaño, sin recorte.
        let got = tool_reference("Bash", "npm test", "ok", false);
        assert_eq!(got, "ejecutó `npm test` (2 caracteres). Extracto: ok");
        assert_eq!(tool_reference("Otra", "", "algo", false), "usó Otra (4 caracteres). Extracto: algo");
    }

    #[test]
    fn el_error_va_literal_y_recortado() {
        let long = "falla\n".repeat(500);
        let got = tool_reference("Bash", "npm test", &long, true);
        assert!(got.starts_with("falla\n"), "literal");
        assert!(got.ends_with("caracteres fuera"));
        assert!(got.chars().count() < long.chars().count());
        let short = tool_reference("Read", "a.rs", "no existe", true);
        assert_eq!(short, "no existe");
    }

    #[test]
    fn los_miles_llevan_punto() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1.000");
        assert_eq!(grouped(2300), "2.300");
        assert_eq!(grouped(1234567), "1.234.567");
    }

    #[test]
    fn el_presupuesto_deja_margen_segun_el_destino() {
        // Los grandes quedan como antes…
        assert_eq!(budget_for("claude", "", TransferMode::Summary), DEFAULT_BUDGET_CHARS);
        assert_eq!(budget_for("codex", "", TransferMode::Full), FULL_BUDGET_CHARS);
        // …y nunca baja del mínimo ni pasa del tope del modo.
        for agent in ["claude", "codex", "opencode", "cursor", "grok", "agy", "otro", ""] {
            let summary = budget_for(agent, "cualquiera", TransferMode::Summary);
            let full = budget_for(agent, "cualquiera", TransferMode::Full);
            assert!((MIN_BUDGET_CHARS..=DEFAULT_BUDGET_CHARS).contains(&summary), "{agent}: {summary}");
            assert!((MIN_BUDGET_CHARS..=FULL_BUDGET_CHARS).contains(&full), "{agent}: {full}");
            assert!(full >= summary, "{agent}");
        }
    }

    #[test]
    fn el_detector_de_tamano_no_confunde_cuota_ni_login() {
        for text in [
            "Input is too long for requested model",
            "This model's maximum context length is 200000 tokens, however you requested 250000",
            "too many tokens: 300k > 200k",
            "prompt too large",
            "Request Entity Too Large",
            "Error 413: payload too large",
            "El contexto es demasiado largo",
        ] {
            assert!(is_too_large_error(text), "{text}");
        }
        for text in [
            "Rate limit exceeded",
            "quota exceeded for this month",
            "Insufficient balance, add credits",
            "Not logged in. Run `codex login`",
            "401 Unauthorized",
            "todo listo, sin errores",
            "",
        ] {
            assert!(!is_too_large_error(text), "{text}");
        }
    }
}
