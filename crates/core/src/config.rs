use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Host SSH para correr el agente en una VM remota.
///
/// No guarda secretos: passphrase/password van al keyring con clave
/// `ssh_host_{id}_…`. `identity_file` es solo la ruta local al archivo.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SshHost {
    /// Id estable (uuid).
    pub id: String,
    /// Etiqueta visible, p.ej. `prod-api`.
    pub label: String,
    /// Usuario SSH. Vacío = dejar que `~/.ssh/config` lo defina (alias Host).
    pub user: String,
    /// Hostname, IP, o alias de `Host` en `~/.ssh/config` (p.ej. `contabo`).
    pub host: String,
    /// Puerto. `0` = no pasar `-p` (usa el de ssh_config o el default de OpenSSH).
    pub port: u16,
    /// `agent` | `key` (password queda fuera del MVP de UI).
    pub auth: String,
    /// Ruta local al identity file. Nunca el contenido.
    pub identity_file: Option<String>,
    /// cwd remoto por defecto (POSIX).
    pub default_remote_cwd: Option<String>,
    /// Override del binario remoto; default `claude`.
    pub remote_agent_bin: Option<String>,
    /// Último test de conexión (sin secretos).
    pub last_test_ok: Option<bool>,
    /// Epoch secs del último test.
    pub last_test_at: Option<i64>,
}

impl Default for SshHost {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            user: String::new(),
            host: String::new(),
            port: 22,
            auth: "agent".into(),
            identity_file: None,
            default_remote_cwd: None,
            remote_agent_bin: None,
            last_test_ok: None,
            last_test_at: None,
        }
    }
}

/// Paletas de interfaz. Espejo de `UI_THEMES` en `src/lib/theme.ts`;
/// un valor que no esté acá se guarda como `system`.
const UI_THEMES: [&str; 9] = [
    "light",
    "sepia",
    "mist",
    "graphite",
    "midnight",
    "dark",
    "claude",
    "claude-dark",
    "custom",
];

/// Herramientas que pueden vivir en la pill. Espejo de `WHEEL_TOOLS` en
/// `src/lib/core/tools.ts` — el launcher queda fuera a propósito:
/// Spotlight vive en su atajo, no en la rueda.
const PILL_TOOLS: [&str; 9] = [
    "meetings",
    "dictation",
    "clipboard",
    "snippets",
    "agents",
    "system",
    "captures",
    "board",
    "color",
];

/// Tamaño de la pill y los paneles, relativo a 1 px CSS = 1 px de pantalla.
/// El 75% se retiró: la isla y la cara de la marca quedaban por debajo
/// de un hit usable. Quien lo tenga en el JSON pasa a 100% al cargar.
pub const OVERLAY_SCALE_MIN: f64 = 1.0;
pub const OVERLAY_SCALE_MAX: f64 = 1.5;
pub const OVERLAY_SCALE_DEFAULT: f64 = 1.0;

/// Acota y redondea a 5% para que el slider no deje basura en el JSON.
pub fn sanitize_overlay_scale(v: f64) -> f64 {
    if !v.is_finite() {
        return OVERLAY_SCALE_DEFAULT;
    }
    let snapped = (v * 20.0).round() / 20.0;
    snapped.clamp(OVERLAY_SCALE_MIN, OVERLAY_SCALE_MAX)
}

/// Ids válidos, sin repetidos y en el orden recibido.
///
/// No se completa con lo que falte: una lista corta es justamente lo que el
/// usuario pidió. Vacía significa «sin configurar», y de eso se encarga el
/// front, que es quien sabe qué herramientas existen hoy.
fn sanitize_pill_tools(ids: Vec<String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for id in ids {
        if PILL_TOOLS.contains(&id.as_str()) && !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

/// CLIs de agente que Atic sabe lanzar. Gemelo de `AGENTS` en `agentCatalog.ts`.
pub const AGENT_CLIS: &[&str] = &["claude", "opencode", "codex", "cursor-agent", "agy", "grok"];

/// Ids validos, sin repetidos y en el orden recibido.
///
/// Vacia significa «sin configurar», o sea todos: es lo que hace que sumar un
/// agente al catalogo lo muestre sin tocar la config de nadie.
fn sanitize_agents(ids: Vec<String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for id in ids {
        if AGENT_CLIS.contains(&id.as_str()) && !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

/// Las perillas del tema personalizado.
///
/// Se guardan las PERILLAS y no los colores derivados: la derivación vive en
/// `themeDerive.ts` y si algún día mejora, los temas ya guardados mejoran con
/// ella. Rust no deriva nada, solo valida rangos.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomTheme {
    /// Tema del que hereda estructura y colores de estado.
    pub base: String,
    /// Luminosidad del papel respecto del base. -100..100
    pub paper: i32,
    /// Distancia de la tinta al papel. 0..100
    pub ink: i32,
    /// Frío ↔ cálido. -100..100
    pub warmth: i32,
    /// Acento, `#rrggbb`.
    pub accent: String,
}

impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            base: "dark".to_string(),
            paper: 0,
            ink: 100,
            warmth: 0,
            accent: "#e8e8e0".to_string(),
        }
    }
}

impl CustomTheme {
    /// Rangos y base validados. Un valor fuera de lugar cae al del tema por
    /// defecto en vez de tumbar la config entera.
    fn sanitized(self) -> Self {
        let fallback = Self::default();
        let base = if UI_THEMES.contains(&self.base.as_str()) && self.base != "custom" {
            self.base
        } else {
            fallback.base
        };
        let accent = if is_hex_color(&self.accent) {
            self.accent
        } else {
            fallback.accent
        };
        Self {
            base,
            paper: self.paper.clamp(-100, 100),
            ink: self.ink.clamp(0, 100),
            warmth: self.warmth.clamp(-100, 100),
            accent,
        }
    }
}

fn is_hex_color(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6) && digits.chars().all(|c| c.is_ascii_hexdigit())
}

/// Preferencias del usuario, persistidas como JSON en el directorio de datos.
///
/// Los secretos (API keys, contraseña SMTP) NUNCA se guardan aquí; van al
/// llavero del sistema operativo. Este archivo solo contiene preferencias.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Idioma de transcripción: `system` (SO), `auto` (Whisper), o ISO (`es`, `en`, …).
    pub language: String,
    /// Modelo Whisper para reuniones / transcripción de grabaciones.
    pub whisper_model: String,
    /// Motor de transcripción de reuniones: `local` | `groq` | `apple` (el
    /// reconocimiento de voz de macOS, en el equipo).
    pub meeting_backend: String,
    /// Modelo Groq Whisper para reuniones (`whisper-large-v3-turbo`, …).
    pub meeting_groq_model: String,
    /// Modelo Whisper para dictado (latencia; suele ser más pequeño).
    pub dictation_whisper_model: String,
    /// Motor de dictado: `local` | `groq` | `apple` (el reconocimiento de voz
    /// de macOS, en el equipo).
    pub dictation_backend: String,
    /// Pulir el texto dictado con Apple Intelligence antes de pegarlo (macOS).
    pub dictation_polish: bool,
    /// Modelo Groq Whisper para dictado (`whisper-large-v3-turbo`, …).
    pub dictation_groq_model: String,
    /// Transcribir automáticamente los WAV completos al terminar una grabación.
    pub auto_transcribe_after_recording: bool,
    /// Vista previa experimental durante la grabación. Nunca es el transcript final.
    pub live_transcription: bool,
    /// Motor de live: `local` (la pill: el modelo Parakeet) | `groq` (BYOK).
    pub live_engine: String,
    /// Modelo Whisper dedicado a live (catálogo local).
    pub live_whisper_model: String,
    /// Largo de las líneas con el motor local: `short` | `normal` | `long`.
    pub live_local_lines: String,
    /// Modelo Groq Whisper para live.
    pub live_groq_model: String,
    /// Backend de resumen: id de proveedor (`claude`, `ollama`, `openai`, …).
    pub summary_backend: String,
    /// Modelo activo del backend de resumen.
    pub summary_model: String,
    /// URL base del backend (Ollama / OpenAI-compat / Custom). Claude la ignora.
    pub summary_base_url: String,
    /// Backend de correo: "mailto" | "smtp".
    pub mail_backend: String,
    /// Host SMTP (solo si `mail_backend` es smtp).
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    /// Remitente visible en el correo.
    pub smtp_from: String,
    /// Usar STARTTLS (puerto 587) o TLS implícito (465).
    pub smtp_use_tls: bool,
    /// Atajo global para iniciar/detener grabación.
    pub global_shortcut: String,
    /// Atajo global para dictado (mic → texto → pegar).
    pub dictation_shortcut: String,
    /// Atajo global para traer la pill al cursor (animación).
    pub summon_pill_shortcut: String,
    /// Atajo global: abrir la rueda de herramientas en la pill.
    pub pill_radial_shortcut: String,
    /// Atajo global: traer pill + abrir historial de clipboard.
    pub clipboard_shortcut: String,
    /// Atajo global: traer pill + abrir panel de fragmentos.
    pub snippets_shortcut: String,
    /// Atajo global: abrir/cerrar la consola de agentes.
    pub agents_shortcut: String,
    /// Modo de dictado: `toggle` | `push_to_talk`.
    pub dictation_mode: String,
    /// Micrófono preferido (ID WASAPI o nombre legacy). Vacío = default del SO.
    pub mic_device_id: String,
    /// Micrófono exclusivo para dictado. Vacío = reutiliza `mic_device_id`.
    pub dictation_mic_device_id: String,
    /// Salida preferida (ID WASAPI o nombre legacy). Vacío = default del SO.
    /// Se usa para loopback («Otros») y para el beep de consentimiento.
    pub output_device_id: String,
    /// Mostrar la pill flotante.
    pub show_pill: bool,
    /// Última posición conocida de la pill (x, y) en coordenadas de pantalla.
    pub pill_position: Option<(f64, f64)>,
    /// Tamaño al que dejaste la burbuja de agentes, en píxeles lógicos.
    ///
    /// Es la VENTANA, marco de sombra incluido, que es lo mismo que mide
    /// `BubbleShape`. `None` = nunca la redimensionaste y vale la de diseño.
    pub agents_bubble_size: Option<(i32, i32)>,
    /// Consola de agentes fijada arriba (always-on-top) mientras está abierta.
    ///
    /// Desfijada, el overlay deja de ser topmost para que otras apps la tapen;
    /// al cerrar la consola se restaura el topmost de la pill.
    pub agents_always_on_top: bool,
    /// Float de clipboard fijado arriba mientras está abierto.
    pub clipboard_always_on_top: bool,
    /// Float de textos/snippets fijado arriba mientras está abierto.
    pub snippets_always_on_top: bool,
    /// Float de sistema fijado arriba mientras está abierto.
    pub system_always_on_top: bool,
    /// Avisar en la pill cuando el equipo se ahoga (CPU o memoria sostenidas).
    ///
    /// El panel de sistema hay que acordarse de abrirlo; esto es lo que hace
    /// que el equipo te busque a ti. Apagado = no se vigila nada.
    pub system_alerts: bool,
    /// Umbral de CPU (%) que hay que superar para que avise. 0 = no vigilar.
    pub system_alert_cpu: u8,
    /// Umbral de memoria usada (%) para avisar. 0 = no vigilar.
    pub system_alert_ram: u8,
    /// Cuántos segundos seguidos hay que estar por encima antes de avisar.
    ///
    /// Un pico de dos segundos al abrir una app no es un problema; lo que
    /// molesta es lo sostenido. Por eso el aviso llega tarde a propósito.
    pub system_alert_seconds: u16,
    /// Sonido grave al iniciar/detener grabación (aviso de consentimiento).
    pub beep_on_start: bool,
    /// Toques graves de interfaz (capturas, dictado). Interruptor maestro.
    pub ui_sounds: bool,
    /// Timbre por acción: `grave` | `suave` | `cristal` | `madera` | `ninguno`.
    /// Vacío = el timbre por defecto de esa acción.
    pub sound_recording_start: String,
    pub sound_recording_stop: String,
    pub sound_dictation_start: String,
    pub sound_dictation_done: String,
    pub sound_capture: String,
    /// Timbre al pasar de herramienta en la rueda de la pill.
    pub sound_wheel_tick: String,

    /// Servidores MCP que Atic le suma al agente, como JSON serializado.
    ///
    /// Se guarda crudo porque el formato lo define cada servidor y esta capa no
    /// tiene por qué conocerlo: solo lo transporta hasta `--mcp-config`.
    pub agent_mcp_servers: String,
    /// Pistas a grabar: `both` | `mic` | `system`.
    pub record_tracks: String,
    /// Pistas a transcribir: `both` | `mic` | `system`.
    pub transcribe_tracks: String,
    /// Modo parlantes: prioriza solo audio del sistema (evita eco del mic).
    pub speakers_mode: bool,
    /// Supresión de ruido en mic: `off` | `low` | `medium` | `high`.
    /// Desactivada por defecto (`off`) para no alterar el audio sin aviso.
    pub noise_suppression: String,
    /// Arrancar Atic con el sistema (bandeja).
    pub autostart: bool,
    /// El usuario ya completó el onboarding de primer uso.
    pub onboarding_done: bool,
    /// Ya practicó rueda, dictado y portapapeles en el tutorial de primer uso.
    pub onboarding_practice_done: bool,
    /// Días que se conservan las grabaciones. `0` = sin vencimiento.
    pub retention_days: u32,
    /// Ejecutar la limpieza configurada al iniciar la aplicación.
    pub retention_auto_cleanup: bool,
    /// Detectar ventanas de reuniones y ofrecer iniciar una grabación.
    pub detect_meetings: bool,
    /// Guardar en disco lo que pasa por el portapapeles.
    ///
    /// Apagado, el panel sigue existiendo pero queda vacío: no hay vigilante
    /// que mire el portapapeles ni `history.json` que crezca. Es opt-out y no
    /// opt-in porque el historial es la razón por la que existe el panel, pero
    /// tiene que poder apagarse: lo copiado incluye lo que el usuario nunca
    /// eligió archivar.
    pub clipboard_history: bool,
    /// Atajo global para abrir el overlay de selección de captura.
    pub screenshot_shortcut: String,
    /// Atajo global para detener y guardar la grabación en curso.
    pub stop_recording_shortcut: String,
    /// Atajo global para la pizarra: dibujar sobre la pantalla congelada.
    pub board_shortcut: String,
    /// Atajo global para el cuentagotas: color de un píxel de la pantalla.
    pub color_shortcut: String,
    /// Atajo global para el launcher tipo Spotlight.
    pub launcher_shortcut: String,
    /// Atajo global para voltear la ventana al frente y anotar en el reverso.
    pub window_flip_shortcut: String,
    /// Atajo global para abrir Atic Code (la ventana de agentes).
    pub code_shortcut: String,
    /// Ids de entradas del launcher marcadas como favoritas (`app:…` / `action:…`).
    pub launcher_favorites: Vec<String>,
    /// Conversión de divisas en la calculadora del launcher (tasas en línea).
    ///
    /// Encendido por defecto: Atic descarga tablas públicas de tipos de cambio
    /// (mindicador.cl y exchangerate-api.com) y las cachea en disco. Lo que
    /// escribes en el launcher no se envía a ningún servidor.
    pub launcher_currency: bool,
    /// Lado del shelf de capturas: `right` | `left`.
    pub capture_shelf_side: String,
    /// Segundos sin interacción antes de que el shelf se retraiga.
    pub capture_shelf_timeout_seconds: u32,
    /// Horas que se conservan las capturas antes de borrarse. `0` = sin límite.
    pub capture_retention_hours: u32,
    /// Días que se conserva lo copiado antes de borrarse solo (lo fijado nunca). `0` = sin límite.
    pub clipboard_retention_days: u32,
    /// Comprimir solo, y sin pérdida, el audio de las reuniones y las imágenes guardadas.
    pub compress_storage: bool,
    /// Orden de la lista de Reuniones: `added` (agregadas hace poco) | `date` | `name` | `duration`.
    pub meetings_sort: String,
    /// Incluir el cursor del sistema en las capturas.
    pub capture_include_cursor: bool,
    /// Acción al hacer clic en la miniatura: `preview` (abrir imagen) |
    /// `location` (abrir carpeta) | `annotate` (dibujar encima).
    pub capture_click_action: String,
    /// Tema de interfaz. Uno de [`UI_THEMES`], o `system`.
    pub ui_theme: String,
    /// Perillas del tema `custom`. Se guardan aunque el tema activo sea otro.
    pub ui_theme_custom: CustomTheme,
    /// Idioma de la UI: `system` | `es` | `en`. Independiente de Whisper.
    pub ui_language: String,
    /// Tamaño de la pill y los paneles. `1.0` = 1 CSS px por px de pantalla.
    pub overlay_scale: f64,
    /// Herramientas en el anillo de la pill, en orden. Vacío = todas.
    ///
    /// Manda también en la tira acoplada al borde: es la misma pill, y lo que
    /// el usuario sacó de la rueda no tiene por qué reaparecer en el canto.
    pub pill_tools: Vec<String>,
    /// Herramientas detrás del gajo «Más», en orden. Vacío = no hay submenú.
    pub pill_more_tools: Vec<String>,
    /// La letra del tema que suena, en la pill en reposo.
    pub pill_lyrics: bool,
    /// El texto del agente («Pensando…», lo que está haciendo) junto a su
    /// logo en la pill. Apagado queda solo el logo.
    pub pill_agent_text: bool,
    /// La tira que se abre al pasar el mouse por el notch, arriba, en grande:
    /// dos filas con íconos más grandes y el nombre de cada herramienta. Apagada
    /// es la compacta de siempre (una fila, solo íconos). En un costado la tira
    /// siempre es compacta. Un campo que falta en `config.json` cuenta como
    /// encendido.
    pub pill_strip_large: bool,
    /// Sin notch (macOS): la pill se esconde y sus herramientas se abren en un
    /// panel bajo el ícono de la barra de menús. Apagado si falta.
    pub menu_bar_mode: bool,
    /// La pill es la app nativa (GPUI): Atic no crea su overlay ni registra
    /// atajos globales, y deja esas herramientas a la pill. Se aplica al
    /// reiniciar Atic.
    pub native_pill: bool,
    /// Agentes a la vista, en el lanzador y en el panel de cupos. Vacio = todos.
    ///
    /// Una sola lista para los dos sitios: el usuario elige «con que agentes
    /// trabajo», no «que agentes veo en cada pantalla».
    pub agents_shown: Vec<String>,
    /// Hosts SSH para sesiones de agente remotas.
    pub ssh_hosts: Vec<SshHost>,
    /// Guías de primera vez de las ventanas (`coach`) que ya se vieron, por id.
    pub coach_seen: Vec<String>,
    /// No mostrar las guías de primera vez en las ventanas.
    pub coach_off: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            // Base permite que la primera instalación sea local, rápida y
            // liviana: dictado y reuniones comparten una sola descarga.
            // Small/Medium siguen disponibles desde Ajustes si se privilegia
            // precisión por sobre velocidad y memoria.
            whisper_model: "base".to_string(),
            // Local por defecto: la reunión entera no sale del PC hasta que
            // el usuario elige Groq a propósito.
            meeting_backend: default_speech_backend("local"),
            meeting_groq_model: "whisper-large-v3".to_string(),
            // Dictado: Base prioriza latencia en frases cortas.
            dictation_whisper_model: "base".to_string(),
            // Groq por defecto cuando hay clave BYOK (más rápido en notebook).
            dictation_backend: default_speech_backend("groq"),
            dictation_polish: false,
            dictation_groq_model: "whisper-large-v3-turbo".to_string(),
            auto_transcribe_after_recording: true,
            live_transcription: false,
            live_engine: "local".to_string(),
            live_whisper_model: "small".to_string(),
            live_local_lines: "normal".to_string(),
            live_groq_model: "whisper-large-v3-turbo".to_string(),
            summary_backend: "claude".to_string(),
            summary_model: "claude-opus-4-8".to_string(),
            summary_base_url: String::new(),
            mail_backend: "mailto".to_string(),
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_username: String::new(),
            smtp_from: String::new(),
            smtp_use_tls: true,
            global_shortcut: keys::RECORD.to_string(),
            dictation_shortcut: keys::DICTATION.to_string(),
            summon_pill_shortcut: String::new(),
            // La rueda se abre manteniendo la pill: sin atajo por omisión.
            pill_radial_shortcut: String::new(),
            clipboard_shortcut: keys::CLIPBOARD.to_string(),
            snippets_shortcut: keys::SNIPPETS.to_string(),
            agents_shortcut: keys::AGENTS.to_string(),
            dictation_mode: "push_to_talk".to_string(),
            mic_device_id: String::new(),
            dictation_mic_device_id: String::new(),
            output_device_id: String::new(),
            show_pill: true,
            pill_position: None,
            agents_bubble_size: None,
            agents_always_on_top: false,
            clipboard_always_on_top: false,
            snippets_always_on_top: false,
            system_always_on_top: false,
            system_alerts: true,
            system_alert_cpu: 85,
            system_alert_ram: 90,
            system_alert_seconds: 120,
            beep_on_start: false,
            ui_sounds: true,
            sound_recording_start: String::new(),
            sound_recording_stop: String::new(),
            sound_dictation_start: String::new(),
            sound_dictation_done: String::new(),
            sound_capture: String::new(),
            sound_wheel_tick: String::new(),
            agent_mcp_servers: String::new(),
            record_tracks: "both".to_string(),
            transcribe_tracks: "both".to_string(),
            speakers_mode: false,
            noise_suppression: "off".to_string(),
            autostart: false,
            onboarding_done: false,
            onboarding_practice_done: false,
            retention_days: 0,
            retention_auto_cleanup: false,
            detect_meetings: false,
            clipboard_history: true,
            screenshot_shortcut: keys::SCREENSHOT.to_string(),
            stop_recording_shortcut: keys::STOP_RECORDING.to_string(),
            board_shortcut: keys::BOARD.to_string(),
            color_shortcut: keys::COLOR.to_string(),
            launcher_shortcut: keys::LAUNCHER.to_string(),
            window_flip_shortcut: keys::FLIP.to_string(),
            code_shortcut: keys::CODE.to_string(),
            launcher_favorites: Vec::new(),
            launcher_currency: true,
            capture_shelf_side: "right".to_string(),
            capture_shelf_timeout_seconds: 20,
            capture_retention_hours: 24,
            clipboard_retention_days: 0,
            compress_storage: true,
            meetings_sort: "added".into(),
            capture_include_cursor: false,
            capture_click_action: "preview".to_string(),
            ui_theme: "system".to_string(),
            ui_theme_custom: CustomTheme::default(),
            ui_language: "system".to_string(),
            overlay_scale: OVERLAY_SCALE_DEFAULT,
            agents_shown: Vec::new(),
            pill_tools: Vec::new(),
            pill_more_tools: Vec::new(),
            pill_lyrics: true,
            pill_agent_text: true,
            pill_strip_large: true,
            menu_bar_mode: false,
            native_pill: false,
            ssh_hosts: Vec::new(),
            coach_seen: Vec::new(),
            coach_off: false,
        }
    }
}

/// Forma intermedia para migrar configs antiguas (`claude_model` / `ollama_*`).
#[derive(Debug, Deserialize)]
#[serde(default)]
struct ConfigFile {
    language: String,
    whisper_model: String,
    meeting_backend: Option<String>,
    meeting_groq_model: Option<String>,
    dictation_whisper_model: Option<String>,
    dictation_backend: Option<String>,
    dictation_polish: Option<bool>,
    dictation_groq_model: Option<String>,
    auto_transcribe_after_recording: Option<bool>,
    live_transcription: Option<bool>,
    live_engine: Option<String>,
    live_whisper_model: Option<String>,
    live_local_lines: Option<String>,
    live_groq_model: Option<String>,
    summary_backend: String,
    summary_model: Option<String>,
    summary_base_url: Option<String>,
    /// Legacy.
    claude_model: Option<String>,
    ollama_base_url: Option<String>,
    ollama_model: Option<String>,
    mail_backend: String,
    smtp_host: String,
    smtp_port: u16,
    smtp_username: String,
    smtp_from: String,
    smtp_use_tls: bool,
    global_shortcut: String,
    dictation_shortcut: Option<String>,
    summon_pill_shortcut: Option<String>,
    pill_radial_shortcut: Option<String>,
    clipboard_shortcut: Option<String>,
    snippets_shortcut: Option<String>,
    agents_shortcut: Option<String>,
    dictation_mode: Option<String>,
    mic_device_id: Option<String>,
    dictation_mic_device_id: Option<String>,
    output_device_id: Option<String>,
    show_pill: bool,
    pill_position: Option<(f64, f64)>,
    agents_bubble_size: Option<(i32, i32)>,
    agents_always_on_top: Option<bool>,
    clipboard_always_on_top: Option<bool>,
    snippets_always_on_top: Option<bool>,
    system_always_on_top: Option<bool>,
    system_alerts: Option<bool>,
    system_alert_cpu: Option<u8>,
    system_alert_ram: Option<u8>,
    system_alert_seconds: Option<u16>,
    beep_on_start: bool,
    ui_sounds: Option<bool>,
    sound_recording_start: Option<String>,
    sound_recording_stop: Option<String>,
    sound_dictation_start: Option<String>,
    sound_dictation_done: Option<String>,
    sound_capture: Option<String>,
    sound_wheel_tick: Option<String>,
    agent_mcp_servers: Option<String>,
    record_tracks: Option<String>,
    transcribe_tracks: Option<String>,
    speakers_mode: Option<bool>,
    /// Acepta bool legacy (`true`/`false`) o string (`off`|`low`|`medium`|`high`).
    #[serde(default, deserialize_with = "deserialize_noise_suppression")]
    noise_suppression: Option<String>,
    autostart: Option<bool>,
    onboarding_done: Option<bool>,
    onboarding_practice_done: Option<bool>,
    retention_days: Option<u32>,
    retention_auto_cleanup: Option<bool>,
    detect_meetings: Option<bool>,
    clipboard_history: Option<bool>,
    screenshot_shortcut: Option<String>,
    stop_recording_shortcut: Option<String>,
    board_shortcut: Option<String>,
    color_shortcut: Option<String>,
    launcher_shortcut: Option<String>,
    window_flip_shortcut: Option<String>,
    code_shortcut: Option<String>,
    launcher_favorites: Option<Vec<String>>,
    launcher_currency: Option<bool>,
    capture_shelf_side: Option<String>,
    capture_shelf_timeout_seconds: Option<u32>,
    capture_retention_hours: Option<u32>,
    clipboard_retention_days: Option<u32>,
    compress_storage: Option<bool>,
    meetings_sort: Option<String>,
    capture_include_cursor: Option<bool>,
    capture_click_action: Option<String>,
    ui_theme: Option<String>,
    ui_theme_custom: Option<CustomTheme>,
    ui_language: Option<String>,
    overlay_scale: Option<f64>,
    agents_shown: Option<Vec<String>>,
    pill_tools: Option<Vec<String>>,
    pill_more_tools: Option<Vec<String>>,
    pill_lyrics: Option<bool>,
    pill_agent_text: Option<bool>,
    pill_strip_large: Option<bool>,
    menu_bar_mode: Option<bool>,
    native_pill: Option<bool>,
    ssh_hosts: Option<Vec<SshHost>>,
    coach_seen: Option<Vec<String>>,
    coach_off: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NoiseSuppressionRaw {
    Bool(bool),
    Str(String),
}

/// Migra `noise_suppression` bool → string y valida niveles conocidos.
fn deserialize_noise_suppression<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<NoiseSuppressionRaw>::deserialize(deserializer)?;
    Ok(opt.map(|raw| match raw {
        // Legacy: true → medium (filtro agresivo anterior), false → off.
        NoiseSuppressionRaw::Bool(true) => "medium".into(),
        NoiseSuppressionRaw::Bool(false) => "off".into(),
        NoiseSuppressionRaw::Str(s) => normalize_noise_level(&s),
    }))
}

fn normalize_noise_level(v: &str) -> String {
    match v {
        "off" | "low" | "medium" | "high" => v.to_string(),
        _ => "off".to_string(),
    }
}

impl Default for ConfigFile {
    fn default() -> Self {
        let d = Config::default();
        Self {
            language: d.language,
            whisper_model: d.whisper_model,
            meeting_backend: None,
            meeting_groq_model: None,
            dictation_whisper_model: None,
            dictation_backend: None,
            dictation_polish: None,
            dictation_groq_model: None,
            auto_transcribe_after_recording: None,
            live_transcription: None,
            live_engine: None,
            live_whisper_model: None,
            live_local_lines: None,
            live_groq_model: None,
            summary_backend: d.summary_backend,
            summary_model: None,
            summary_base_url: None,
            claude_model: None,
            ollama_base_url: None,
            ollama_model: None,
            mail_backend: d.mail_backend,
            smtp_host: d.smtp_host,
            smtp_port: d.smtp_port,
            smtp_username: d.smtp_username,
            smtp_from: d.smtp_from,
            smtp_use_tls: d.smtp_use_tls,
            global_shortcut: d.global_shortcut,
            dictation_shortcut: None,
            summon_pill_shortcut: None,
            pill_radial_shortcut: None,
            clipboard_shortcut: None,
            snippets_shortcut: None,
            agents_shortcut: None,
            dictation_mode: None,
            mic_device_id: None,
            dictation_mic_device_id: None,
            output_device_id: None,
            show_pill: d.show_pill,
            pill_position: d.pill_position,
            agents_bubble_size: d.agents_bubble_size,
            agents_always_on_top: Some(d.agents_always_on_top),
            clipboard_always_on_top: Some(d.clipboard_always_on_top),
            snippets_always_on_top: Some(d.snippets_always_on_top),
            system_always_on_top: Some(d.system_always_on_top),
            system_alerts: Some(d.system_alerts),
            system_alert_cpu: Some(d.system_alert_cpu),
            system_alert_ram: Some(d.system_alert_ram),
            system_alert_seconds: Some(d.system_alert_seconds),
            beep_on_start: d.beep_on_start,
            ui_sounds: None,
            sound_recording_start: None,
            sound_recording_stop: None,
            sound_dictation_start: None,
            sound_dictation_done: None,
            sound_capture: None,
            sound_wheel_tick: None,
            agent_mcp_servers: None,
            record_tracks: None,
            transcribe_tracks: None,
            speakers_mode: None,
            noise_suppression: None,
            autostart: None,
            onboarding_done: None,
            onboarding_practice_done: None,
            retention_days: None,
            retention_auto_cleanup: None,
            detect_meetings: None,
            clipboard_history: None,
            screenshot_shortcut: None,
            stop_recording_shortcut: None,
            board_shortcut: None,
            color_shortcut: None,
            launcher_shortcut: None,
            window_flip_shortcut: None,
            code_shortcut: None,
            launcher_favorites: None,
            launcher_currency: None,
            capture_shelf_side: None,
            capture_shelf_timeout_seconds: None,
            capture_retention_hours: None,
            clipboard_retention_days: None,
            compress_storage: None,
            meetings_sort: None,
            capture_include_cursor: None,
            capture_click_action: None,
            ui_theme: None,
            ui_theme_custom: None,
            ui_language: None,
            overlay_scale: None,
            agents_shown: None,
            pill_tools: None,
            pill_more_tools: None,
            pill_lyrics: None,
            pill_agent_text: None,
            pill_strip_large: None,
            menu_bar_mode: None,
            native_pill: None,
            ssh_hosts: None,
            coach_seen: None,
            coach_off: None,
        }
    }
}

/// Groq apaga modelos con 404 (`The model \`x\` does not exist`).
///
/// El catálogo de Ajustes se actualiza aparte; esto reescribe configs ya
/// guardadas para que el resumen no muera en silencio al próximo deprecado.
/// El motor de voz por defecto: en Mac, el reconocimiento de voz de macOS (en el
/// equipo, sin llave ni internet); en Windows, `otherwise`.
/// Los atajos por omisión. En Mac, Comando (⌘⇧ + letra); en Windows, Alt + la
/// misma letra: Ctrl+Shift chocaba con «pegar sin formato», «guardar como» y la
/// recarga de los navegadores. La rueda y traer la pill no tienen.
mod keys {
    pub const RECORD: &str = if cfg!(windows) { "Alt+R" } else { "CmdOrCtrl+Shift+R" };
    pub const DICTATION: &str = if cfg!(windows) { "Alt+D" } else { "CmdOrCtrl+Shift+D" };
    pub const CLIPBOARD: &str = if cfg!(windows) { "Alt+V" } else { "CmdOrCtrl+Shift+V" };
    pub const SNIPPETS: &str = if cfg!(windows) { "Alt+Shift+V" } else { "Cmd+Ctrl+V" };
    pub const AGENTS: &str = if cfg!(windows) { "Alt+A" } else { "CmdOrCtrl+Shift+A" };
    pub const SCREENSHOT: &str = if cfg!(windows) { "Alt+S" } else { "CmdOrCtrl+Shift+S" };
    pub const STOP_RECORDING: &str = if cfg!(windows) { "Alt+E" } else { "CmdOrCtrl+Shift+E" };
    pub const BOARD: &str = if cfg!(windows) { "Alt+X" } else { "CmdOrCtrl+Shift+X" };
    pub const COLOR: &str = if cfg!(windows) { "Alt+C" } else { "CmdOrCtrl+Shift+C" };
    // Alt+Espacio a secas es el menú de ventana de Windows.
    pub const LAUNCHER: &str = if cfg!(windows) { "Alt+Shift+Space" } else { "CmdOrCtrl+Shift+Space" };
    pub const FLIP: &str = if cfg!(windows) { "Alt+B" } else { "CmdOrCtrl+Shift+B" };
    pub const CODE: &str = if cfg!(windows) { "Alt+K" } else { "CmdOrCtrl+Shift+K" };
}

/// Un atajo leído: vacío o ausente, el de omisión. Uno que sigue en un valor
/// de omisión anterior (`old`) pasa al de ahora: quien nunca lo tocó recibe
/// los nuevos, y quien eligió otro lo conserva.
fn shortcut(value: Option<String>, old: &[&str], default: &str) -> String {
    match value {
        Some(value) if !value.is_empty() && !old.contains(&value.as_str()) => value,
        _ => default.to_string(),
    }
}

fn default_speech_backend(otherwise: &str) -> String {
    if cfg!(target_os = "macos") { "apple" } else { otherwise }.to_string()
}

fn migrate_retired_groq_model(model: &str) -> String {
    match model {
        "llama-3.1-8b-instant" => "openai/gpt-oss-20b".into(),
        "llama-3.3-70b-versatile"
        | "qwen/qwen3-32b"
        | "meta-llama/llama-4-scout-17b-16e-instruct"
        | "meta-llama/llama-4-maverick-17b-128e-instruct" => "openai/gpt-oss-120b".into(),
        // Groq no tiene (ni tuvo) este Qwen: el catálogo lo nombró mal.
        "qwen/qwen3.6-27b" => "qwen/qwen3.8-27b".into(),
        other => other.to_string(),
    }
}

/// Google retiró el Gemini CLI clásico (jun-2026); su sucesor es Antigravity
/// (`agy`). Reescribe configs guardadas para que la marca del usuario no se
/// pierda cuando `sanitize_agents` deje de reconocer el id viejo.
fn migrate_retired_agent_cli(cli: String) -> String {
    if cli == "gemini" {
        "agy".into()
    } else {
        cli
    }
}

impl From<ConfigFile> for Config {
    fn from(f: ConfigFile) -> Self {
        // La incorporación de este campo marca la nueva separación entre preview
        // y transcript final. Las configs anteriores podían tener live=true por
        // defecto, así que se apaga una vez hasta que el usuario lo vuelva a elegir.
        let migrating_to_batch_default = f.auto_transcribe_after_recording.is_none();
        // Las dos listas de la pill se resuelven juntas: lo que ya está en el
        // anillo no puede repetirse en el submenú, y un mismo gajo dos veces en
        // la misma rueda no es un estado que exista.
        let pill_ring = sanitize_pill_tools(f.pill_tools.clone().unwrap_or_default());
        let pill_more: Vec<String> =
            sanitize_pill_tools(f.pill_more_tools.clone().unwrap_or_default())
                .into_iter()
                .filter(|id| !pill_ring.contains(id))
                .collect();
        let backend = f.summary_backend;
        let summary_model = f
            .summary_model
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| match backend.as_str() {
                "ollama" => f
                    .ollama_model
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "llama3.2".into()),
                "openai" => "gpt-4.1-mini".into(),
                "openrouter" => "openai/gpt-4.1-mini".into(),
                // Qwen razona mejor los resúmenes largos que gpt-oss.
                "groq" => "qwen/qwen3.8-27b".into(),
                "minimax" => "MiniMax-M3".into(),
                "custom" => String::new(),
                _ => f
                    .claude_model
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "claude-opus-4-8".into()),
            });
        let summary_model = if backend == "groq" {
            migrate_retired_groq_model(&summary_model)
        } else {
            summary_model
        };
        let summary_base_url = f
            .summary_base_url
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if backend == "ollama" {
                    f.ollama_base_url.filter(|s| !s.is_empty())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| match backend.as_str() {
                "ollama" => "http://127.0.0.1:11434".into(),
                "openai" => "https://api.openai.com/v1".into(),
                "openrouter" => "https://openrouter.ai/api/v1".into(),
                "groq" => "https://api.groq.com/openai/v1".into(),
                "minimax" => "https://api.minimax.io/v1".into(),
                _ => String::new(),
            });

        Config {
            language: match f.language.as_str() {
                "en" | "es" | "pt" | "fr" | "auto" | "system" => f.language,
                _ => "system".into(),
            },
            whisper_model: f.whisper_model,
            meeting_backend: match f.meeting_backend.as_deref() {
                Some(backend @ ("groq" | "local" | "apple" | "parakeet")) => backend.into(),
                _ => default_speech_backend("local"),
            },
            meeting_groq_model: f
                .meeting_groq_model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "whisper-large-v3".into()),
            // Configs antiguas sin el campo: dictado usa Base (rápido).
            dictation_whisper_model: f
                .dictation_whisper_model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "base".into()),
            dictation_backend: match f.dictation_backend.as_deref() {
                Some(backend @ ("groq" | "local" | "apple" | "parakeet")) => backend.into(),
                // Default interno: Groq, o la voz de macOS en Mac (también configs
                // antiguas sin el campo).
                _ => default_speech_backend("groq"),
            },
            dictation_polish: f.dictation_polish.unwrap_or(false),
            dictation_groq_model: f
                .dictation_groq_model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "whisper-large-v3-turbo".into()),
            auto_transcribe_after_recording: f.auto_transcribe_after_recording.unwrap_or(true),
            live_transcription: if migrating_to_batch_default {
                false
            } else {
                f.live_transcription.unwrap_or(false)
            },
            live_engine: match f.live_engine.as_deref() {
                Some("groq") => "groq".into(),
                _ => "local".into(),
            },
            live_whisper_model: f
                .live_whisper_model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "small".into()),
            live_local_lines: match f.live_local_lines.as_deref() {
                Some("short") => "short".into(),
                Some("long") => "long".into(),
                _ => "normal".into(),
            },
            live_groq_model: f
                .live_groq_model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "whisper-large-v3-turbo".into()),
            summary_backend: backend,
            summary_model,
            summary_base_url,
            mail_backend: f.mail_backend,
            smtp_host: f.smtp_host,
            smtp_port: f.smtp_port,
            smtp_username: f.smtp_username,
            smtp_from: f.smtp_from,
            smtp_use_tls: f.smtp_use_tls,
            global_shortcut: shortcut(Some(f.global_shortcut), &["CmdOrCtrl+Shift+R"], keys::RECORD),
            dictation_shortcut: shortcut(f.dictation_shortcut, &["CmdOrCtrl+Shift+D"], keys::DICTATION),
            summon_pill_shortcut: shortcut(f.summon_pill_shortcut, &["CmdOrCtrl+Shift+P"], ""),
            // "Alt+Space" (hasta 0.2.0) secuestraba el menú de ventana del SO.
            pill_radial_shortcut: shortcut(f.pill_radial_shortcut, &["Alt+Space", "Alt+Z"], ""),
            clipboard_shortcut: shortcut(f.clipboard_shortcut, &["CmdOrCtrl+Shift+V"], keys::CLIPBOARD),
            snippets_shortcut: shortcut(f.snippets_shortcut, &["CmdOrCtrl+Shift+S"], keys::SNIPPETS),
            agents_shortcut: shortcut(f.agents_shortcut, &["CmdOrCtrl+Shift+A"], keys::AGENTS),
            dictation_mode: match f.dictation_mode.as_deref() {
                Some("toggle") => "toggle".into(),
                _ => "push_to_talk".into(),
            },
            mic_device_id: f.mic_device_id.unwrap_or_default(),
            dictation_mic_device_id: f.dictation_mic_device_id.unwrap_or_default(),
            output_device_id: f.output_device_id.unwrap_or_default(),
            show_pill: f.show_pill,
            pill_position: f.pill_position,
            agents_bubble_size: f.agents_bubble_size,
            // Ausente en configs viejas / nuevas: pin OFF por defecto.
            agents_always_on_top: f.agents_always_on_top.unwrap_or(false),
            clipboard_always_on_top: f.clipboard_always_on_top.unwrap_or(false),
            snippets_always_on_top: f.snippets_always_on_top.unwrap_or(false),
            system_always_on_top: f.system_always_on_top.unwrap_or(false),
            system_alerts: f.system_alerts.unwrap_or(true),
            system_alert_cpu: f.system_alert_cpu.unwrap_or(85),
            system_alert_ram: f.system_alert_ram.unwrap_or(90),
            system_alert_seconds: f.system_alert_seconds.unwrap_or(120),
            beep_on_start: f.beep_on_start,
            // Configs antiguas: activar toques de UI (captura/dictado).
            ui_sounds: f.ui_sounds.unwrap_or(true),
            sound_recording_start: f.sound_recording_start.unwrap_or_default(),
            sound_recording_stop: f.sound_recording_stop.unwrap_or_default(),
            sound_dictation_start: f.sound_dictation_start.unwrap_or_default(),
            sound_dictation_done: f.sound_dictation_done.unwrap_or_default(),
            sound_capture: f.sound_capture.unwrap_or_default(),
            sound_wheel_tick: f.sound_wheel_tick.unwrap_or_default(),
            agent_mcp_servers: f.agent_mcp_servers.unwrap_or_default(),
            record_tracks: f.record_tracks.unwrap_or_else(|| "both".into()),
            transcribe_tracks: f.transcribe_tracks.unwrap_or_else(|| "both".into()),
            speakers_mode: f.speakers_mode.unwrap_or(false),
            noise_suppression: f.noise_suppression.unwrap_or_else(|| "off".into()),
            autostart: f.autostart.unwrap_or(false),
            // Configs antiguas: no volver a mostrar el wizard.
            onboarding_done: f.onboarding_done.unwrap_or(true),
            // Quien ya usaba la app no tiene que repetir la práctica.
            onboarding_practice_done: f.onboarding_practice_done.unwrap_or(true),
            retention_days: f.retention_days.unwrap_or(0).min(3_650),
            retention_auto_cleanup: f.retention_auto_cleanup.unwrap_or(false),
            detect_meetings: f.detect_meetings.unwrap_or(false),
            // Ausente en configs viejas: ahí el historial ya venía andando, y
            // apagarlo de golpe en una actualización perdería lo guardado.
            clipboard_history: f.clipboard_history.unwrap_or(true),
            screenshot_shortcut: shortcut(f.screenshot_shortcut, &["CmdOrCtrl+Shift+4"], keys::SCREENSHOT),
            stop_recording_shortcut: shortcut(f.stop_recording_shortcut, &[], keys::STOP_RECORDING),
            board_shortcut: shortcut(f.board_shortcut, &["CmdOrCtrl+Shift+X"], keys::BOARD),
            color_shortcut: shortcut(f.color_shortcut, &["CmdOrCtrl+Shift+C"], keys::COLOR),
            launcher_shortcut: shortcut(f.launcher_shortcut, &["CmdOrCtrl+Space"], keys::LAUNCHER),
            window_flip_shortcut: shortcut(f.window_flip_shortcut, &["CmdOrCtrl+Shift+B"], keys::FLIP),
            code_shortcut: shortcut(f.code_shortcut, &[], keys::CODE),
            launcher_favorites: f.launcher_favorites.unwrap_or_default(),
            launcher_currency: f.launcher_currency.unwrap_or(true),
            capture_shelf_side: match f.capture_shelf_side.as_deref() {
                Some("left") => "left".into(),
                _ => "right".into(),
            },
            capture_shelf_timeout_seconds: f.capture_shelf_timeout_seconds.unwrap_or(20),
            capture_retention_hours: f.capture_retention_hours.unwrap_or(24),
            clipboard_retention_days: f.clipboard_retention_days.unwrap_or(0),
            compress_storage: f.compress_storage.unwrap_or(true),
            meetings_sort: f
                .meetings_sort
                .filter(|sort| matches!(sort.as_str(), "added" | "date" | "name" | "duration"))
                .unwrap_or_else(|| "added".into()),
            capture_include_cursor: f.capture_include_cursor.unwrap_or(false),
            capture_click_action: match f.capture_click_action.as_deref() {
                Some("location") => "location".into(),
                Some("annotate") => "annotate".into(),
                _ => "preview".into(),
            },
            ui_theme: match f.ui_theme.as_deref() {
                Some(theme) if UI_THEMES.contains(&theme) => theme.into(),
                _ => "system".into(),
            },
            ui_theme_custom: f
                .ui_theme_custom
                .map(CustomTheme::sanitized)
                .unwrap_or_default(),
            ui_language: match f.ui_language.as_deref() {
                Some("en") => "en".into(),
                Some("es") => "es".into(),
                _ => "system".into(),
            },
            overlay_scale: sanitize_overlay_scale(f.overlay_scale.unwrap_or(OVERLAY_SCALE_DEFAULT)),
            agents_shown: sanitize_agents(
                f.agents_shown
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(migrate_retired_agent_cli)
                    .collect(),
            ),
            pill_tools: pill_ring,
            pill_more_tools: pill_more,
            pill_lyrics: f.pill_lyrics.unwrap_or(true),
            pill_agent_text: f.pill_agent_text.unwrap_or(true),
            pill_strip_large: f.pill_strip_large.unwrap_or(true),
            menu_bar_mode: f.menu_bar_mode.unwrap_or(false),
            native_pill: f.native_pill.unwrap_or(false),
            ssh_hosts: f.ssh_hosts.unwrap_or_default(),
            coach_seen: f.coach_seen.unwrap_or_default(),
            coach_off: f.coach_off.unwrap_or(false),
        }
    }
}

/// Si un `config.json` con este contenido se leería. Con un solo campo de otro tipo,
/// [`Config::load`] lo descarta entero: antes de escribir algo que viene de otro equipo
/// se pregunta aquí.
pub(crate) fn file_parses(value: &serde_json::Value) -> bool {
    ConfigFile::deserialize(value).is_ok()
}

impl Config {
    /// Idioma de interfaz efectivo (`es` o `en`).
    pub fn resolved_ui_language(&self) -> String {
        crate::locale::resolve_ui_language(&self.ui_language)
    }

    /// Idioma para Whisper. `None` = que detecte el audio.
    pub fn whisper_language(&self) -> Option<String> {
        crate::locale::resolve_whisper_language(&self.language)
    }

    /// Qué pistas grabar tras aplicar `speakers_mode`.
    pub fn effective_record_tracks(&self) -> &str {
        if self.speakers_mode {
            "system"
        } else {
            match self.record_tracks.as_str() {
                "mic" | "system" => self.record_tracks.as_str(),
                _ => "both",
            }
        }
    }

    /// Qué pistas enviar a Whisper.
    pub fn effective_transcribe_tracks(&self) -> &str {
        if self.speakers_mode {
            return "system";
        }
        match self.transcribe_tracks.as_str() {
            "mic" | "system" => self.transcribe_tracks.as_str(),
            _ => "both",
        }
    }

    /// Carga la configuración desde disco; si no existe o está corrupta,
    /// devuelve los valores por defecto (sin fallar). La corrupta queda copiada
    /// al lado (`config.json.invalido`): el próximo guardado la reemplaza.
    pub fn load(path: &Path) -> Self {
        crate::fs_atomic::load_json::<ConfigFile>(path).map(Config::from).unwrap_or_default()
    }

    /// Persiste la configuración a disco (JSON con formato legible).
    ///
    /// Atómica a propósito: [`Config::load`] está escrito para no fallar ante
    /// un archivo roto —devuelve los valores por defecto—, así que una escritura
    /// truncada a mitad no se vería como un error sino como la configuración del
    /// usuario borrada, sin aviso.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        crate::fs_atomic::write_atomic_str(path, &text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn una_config_invalida_no_se_pierde_al_guardar_encima() {
        let dir = std::env::temp_dir().join(format!("atic-config-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let broken = r#"{"language": "en",}"#;
        std::fs::write(&path, broken).unwrap();
        Config::load(&path).save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("config.json.invalido")).unwrap(), broken);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migrates_legacy_claude_fields() {
        let json = r#"{
            "language": "es",
            "whisper_model": "base",
            "summary_backend": "claude",
            "claude_model": "claude-sonnet-4-5",
            "ollama_base_url": "http://127.0.0.1:11434",
            "ollama_model": "llama3.2",
            "mail_backend": "mailto",
            "smtp_host": "",
            "smtp_port": 587,
            "smtp_username": "",
            "smtp_from": "",
            "smtp_use_tls": true,
            "global_shortcut": "CmdOrCtrl+Shift+R",
            "show_pill": true,
            "beep_on_start": false
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "claude-sonnet-4-5");
        assert!(cfg.summary_base_url.is_empty());
        assert_eq!(cfg.dictation_mode, "push_to_talk");
        assert!(cfg.mic_device_id.is_empty());
        assert!(cfg.output_device_id.is_empty());
        assert_eq!(cfg.record_tracks, "both");
        assert!(cfg.ui_sounds);
        assert!((cfg.overlay_scale - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn pill_tools_drop_unknown_ids_and_duplicates() {
        let json = r#"{
            "language": "es",
            "whisper_model": "base",
            "summary_backend": "claude",
            "mail_backend": "mailto",
            "smtp_host": "",
            "smtp_port": 587,
            "smtp_username": "",
            "smtp_from": "",
            "smtp_use_tls": true,
            "global_shortcut": "CmdOrCtrl+Shift+R",
            "show_pill": true,
            "beep_on_start": false,
            "pill_tools": ["captures", "launcher", "captures", "dictation"],
            "pill_more_tools": ["board", "dictation", "nope"]
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        // `launcher` no vive en la pill, y el repetido se queda con su primer sitio.
        assert_eq!(cfg.pill_tools, vec!["captures", "dictation"]);
        // `dictation` ya está en el anillo: no puede volver a salir en el submenú.
        assert_eq!(cfg.pill_more_tools, vec!["board"]);
    }

    #[test]
    fn the_big_strip_is_on_by_default_and_can_be_turned_off() {
        assert!(Config::default().pill_strip_large);
        // Una config de antes del campo la ve encendida.
        let missing: Config = serde_json::from_str::<ConfigFile>("{}").unwrap().into();
        assert!(missing.pill_strip_large);
        let json = r#"{ "pill_strip_large": false }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(!cfg.pill_strip_large);
    }

    #[test]
    fn the_notch_stays_unless_menu_bar_mode_is_turned_on() {
        assert!(!Config::default().menu_bar_mode);
        let missing: Config = serde_json::from_str::<ConfigFile>("{}").unwrap().into();
        assert!(!missing.menu_bar_mode);
        let json = r#"{ "menu_bar_mode": true }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.menu_bar_mode);
    }

    #[test]
    fn pill_tools_default_to_empty_meaning_unconfigured() {
        let cfg = Config::default();
        assert!(cfg.pill_tools.is_empty());
        assert!(cfg.pill_more_tools.is_empty());
    }

    #[test]
    fn overlay_scale_clamps_and_snaps() {
        assert!((sanitize_overlay_scale(1.0) - 1.0).abs() < f64::EPSILON);
        assert!((sanitize_overlay_scale(1.25) - 1.25).abs() < f64::EPSILON);
        assert!((sanitize_overlay_scale(0.75) - OVERLAY_SCALE_MIN).abs() < f64::EPSILON);
        assert!((sanitize_overlay_scale(0.1) - OVERLAY_SCALE_MIN).abs() < f64::EPSILON);
        assert!((sanitize_overlay_scale(9.0) - OVERLAY_SCALE_MAX).abs() < f64::EPSILON);
        assert!((sanitize_overlay_scale(f64::NAN) - OVERLAY_SCALE_DEFAULT).abs() < f64::EPSILON);
    }

    #[test]
    fn migrates_the_retired_gemini_cli_to_antigravity() {
        let json = r#"{
            "language": "es",
            "whisper_model": "base",
            "summary_backend": "claude",
            "mail_backend": "mailto",
            "smtp_host": "",
            "smtp_port": 587,
            "smtp_username": "",
            "smtp_from": "",
            "smtp_use_tls": true,
            "global_shortcut": "CmdOrCtrl+Shift+R",
            "show_pill": true,
            "beep_on_start": false,
            "agents_shown": ["claude", "gemini", "agy"]
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        // `gemini` se convierte en `agy`; el duplicado se queda con su primer sitio.
        assert_eq!(cfg.agents_shown, vec!["claude", "agy"]);
    }

    #[test]
    fn speakers_mode_forces_system() {
        let cfg = Config {
            speakers_mode: true,
            ..Config::default()
        };
        assert_eq!(cfg.effective_record_tracks(), "system");
        assert_eq!(cfg.effective_transcribe_tracks(), "system");
    }

    #[test]
    fn default_languages_follow_system() {
        let cfg = Config::default();
        assert_eq!(cfg.ui_language, "system");
        assert_eq!(cfg.language, "auto");
        assert_eq!(
            cfg.resolved_ui_language(),
            crate::locale::ui_language_from_tag(crate::locale::os_locale_tag().as_deref())
        );
    }

    #[test]
    fn missing_ui_language_follows_system() {
        let json = r#"{ "language": "es" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.ui_language, "system");
        assert_eq!(cfg.language, "es");
    }

    #[test]
    fn accepts_english_ui_language() {
        let json = r#"{ "ui_language": "en" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.ui_language, "en");
    }

    #[test]
    fn currency_conversion_is_on_by_default() {
        assert!(Config::default().launcher_currency);
        let missing: Config = serde_json::from_str::<ConfigFile>("{}").unwrap().into();
        assert!(missing.launcher_currency);
        let json = r#"{ "launcher_currency": false }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(!cfg.launcher_currency);
    }

    #[test]
    fn migrates_the_radial_shortcut_away_from_the_system_alt_space() {
        // Alt+Space es el menú de ventana del SO: registrarlo global lo mataba
        // en todas las apps, así que las configs viejas se reescriben.
        let json = r#"{ "pill_radial_shortcut": "Alt+Space" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.pill_radial_shortcut, "");
    }

    #[test]
    fn untouched_shortcuts_move_to_the_new_defaults() {
        // Los de omisión de antes (sin tocar) pasan a los de ahora; la rueda y
        // traer la pill quedan sin atajo; uno elegido se conserva.
        let json = r#"{ "screenshot_shortcut": "CmdOrCtrl+Shift+4", "snippets_shortcut": "CmdOrCtrl+Shift+S",
            "launcher_shortcut": "CmdOrCtrl+Space", "pill_radial_shortcut": "Alt+Z",
            "summon_pill_shortcut": "CmdOrCtrl+Shift+P", "board_shortcut": "Alt+Q" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.screenshot_shortcut, keys::SCREENSHOT);
        assert_eq!(cfg.snippets_shortcut, keys::SNIPPETS);
        assert_eq!(cfg.launcher_shortcut, keys::LAUNCHER);
        assert_eq!(cfg.pill_radial_shortcut, "");
        assert_eq!(cfg.summon_pill_shortcut, "");
        assert_eq!(cfg.board_shortcut, "Alt+Q");
        // Las nuevas los traen igual.
        let fresh = Config::default();
        assert_eq!(fresh.screenshot_shortcut, keys::SCREENSHOT);
        assert_eq!(fresh.stop_recording_shortcut, keys::STOP_RECORDING);
        assert!(fresh.pill_radial_shortcut.is_empty() && fresh.summon_pill_shortcut.is_empty());
    }

    #[test]
    fn keeps_a_radial_shortcut_the_user_chose() {
        let json = r#"{ "pill_radial_shortcut": "CmdOrCtrl+Shift+Space" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.pill_radial_shortcut, "CmdOrCtrl+Shift+Space");
    }

    #[test]
    fn an_old_config_gets_the_code_shortcut() {
        // Sin el campo (configs de antes de Atic Code en los atajos): el de omisión.
        let cfg: Config = serde_json::from_str::<ConfigFile>("{}").unwrap().into();
        assert_eq!(cfg.code_shortcut, keys::CODE);
        let json = r#"{ "code_shortcut": "Alt+J" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.code_shortcut, "Alt+J");
    }

    #[test]
    fn an_old_config_gets_the_stop_recording_shortcut() {
        // Sin el campo (configs de antes del atajo de detener): el de omisión.
        let cfg: Config = serde_json::from_str::<ConfigFile>("{}").unwrap().into();
        assert_eq!(cfg.stop_recording_shortcut, keys::STOP_RECORDING);
        let json = r#"{ "stop_recording_shortcut": "Alt+Q" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.stop_recording_shortcut, "Alt+Q");
    }

    #[test]
    fn default_shortcuts_do_not_collide() {
        // Los de omisión tienen que ser distintos entre sí (sin contar los
        // vacíos: la rueda y traer la pill no tienen atajo).
        let cfg = Config::default();
        let shortcuts = [
            cfg.global_shortcut.as_str(),
            cfg.dictation_shortcut.as_str(),
            cfg.clipboard_shortcut.as_str(),
            cfg.snippets_shortcut.as_str(),
            cfg.agents_shortcut.as_str(),
            cfg.screenshot_shortcut.as_str(),
            cfg.stop_recording_shortcut.as_str(),
            cfg.board_shortcut.as_str(),
            cfg.color_shortcut.as_str(),
            cfg.launcher_shortcut.as_str(),
            cfg.window_flip_shortcut.as_str(),
            cfg.code_shortcut.as_str(),
        ];
        assert!(shortcuts.iter().all(|s| !s.is_empty()));
        let mut seen = std::collections::HashSet::new();
        for shortcut in shortcuts {
            assert!(seen.insert(shortcut), "atajo repetido: {shortcut}");
        }
    }

    #[test]
    fn default_models_share_the_fast_local_model() {
        let cfg = Config::default();
        assert_eq!(cfg.whisper_model, "base");
        assert_eq!(cfg.dictation_whisper_model, "base");
        // En Mac la voz va por defecto con el reconocimiento de macOS.
        let (dictation, meeting) = if cfg!(target_os = "macos") { ("apple", "apple") } else { ("groq", "local") };
        assert_eq!(cfg.dictation_backend, dictation);
        assert_eq!(cfg.meeting_backend, meeting);
        assert!(!cfg.dictation_polish);
    }

    #[test]
    fn keeps_the_local_parakeet_backend() {
        // El modelo local de la pill (`local_stt.rs`): se conserva para los dos.
        let json = r#"{ "dictation_backend": "parakeet", "meeting_backend": "parakeet" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.dictation_backend, "parakeet");
        assert_eq!(cfg.meeting_backend, "parakeet");
    }

    #[test]
    fn keeps_the_apple_speech_backend() {
        let json = r#"{ "dictation_backend": "apple", "meeting_backend": "apple", "dictation_polish": true }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.dictation_backend, "apple");
        assert_eq!(cfg.meeting_backend, "apple");
        assert!(cfg.dictation_polish);
        // Uno desconocido vuelve al de la plataforma.
        let cfg: Config = serde_json::from_str::<ConfigFile>(r#"{ "dictation_backend": "otro" }"#).unwrap().into();
        assert_eq!(cfg.dictation_backend, default_speech_backend("groq"));
    }

    #[test]
    fn migrates_missing_dictation_model_to_base() {
        let json = r#"{ "whisper_model": "small" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.whisper_model, "small");
        assert_eq!(cfg.dictation_whisper_model, "base");
    }

    #[test]
    fn keeps_the_clipboard_history_on_for_configs_without_the_field() {
        let json = r#"{ "language": "es" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.clipboard_history);
    }

    #[test]
    fn respects_an_explicit_clipboard_history_opt_out() {
        let json = r#"{ "clipboard_history": false }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(!cfg.clipboard_history);
    }

    #[test]
    fn migrates_noise_suppression_bool_true() {
        let json = r#"{ "noise_suppression": true }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.noise_suppression, "medium");
    }

    #[test]
    fn migrates_noise_suppression_bool_false() {
        let json = r#"{ "noise_suppression": false }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.noise_suppression, "off");
    }

    #[test]
    fn accepts_noise_suppression_string() {
        let json = r#"{ "noise_suppression": "low" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.noise_suppression, "low");
    }

    #[test]
    fn defaults_to_batch_transcription_without_live_preview() {
        let cfg = Config::default();
        assert!(cfg.auto_transcribe_after_recording);
        assert!(!cfg.live_transcription);
        assert_eq!(cfg.live_engine, "local");
        assert_eq!(cfg.live_whisper_model, "small");
        assert_eq!(cfg.live_local_lines, "normal");
    }

    #[test]
    fn the_local_caption_lines_keep_a_known_value() {
        let pick = |json: &str| -> String { Config::from(serde_json::from_str::<ConfigFile>(json).unwrap()).live_local_lines };
        assert_eq!(pick(r#"{ "live_local_lines": "short" }"#), "short");
        assert_eq!(pick(r#"{ "live_local_lines": "long" }"#), "long");
        assert_eq!(pick(r#"{ "live_local_lines": "rarisimo" }"#), "normal");
        assert_eq!(pick("{}"), "normal");
    }

    #[test]
    fn migrates_missing_live_fields() {
        let json = r#"{ "whisper_model": "base" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.auto_transcribe_after_recording);
        assert!(!cfg.live_transcription);
        assert_eq!(cfg.live_engine, "local");
        assert_eq!(cfg.live_whisper_model, "small");
    }

    #[test]
    fn meeting_transcription_stays_local_when_the_field_is_missing() {
        let json = r#"{ "whisper_model": "small" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.meeting_backend, default_speech_backend("local"));
        assert_eq!(cfg.meeting_groq_model, "whisper-large-v3");
    }

    #[test]
    fn keeps_an_explicit_groq_meeting_backend() {
        let json = r#"{ "meeting_backend": "groq", "meeting_groq_model": "whisper-large-v3" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.meeting_backend, "groq");
        assert_eq!(cfg.meeting_groq_model, "whisper-large-v3");
    }

    #[test]
    fn disables_the_old_live_default_during_batch_migration() {
        let json = r#"{ "live_transcription": true }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.auto_transcribe_after_recording);
        assert!(!cfg.live_transcription);
    }

    #[test]
    fn preserves_an_explicit_live_preview_choice_after_migration() {
        let json = r#"{
            "auto_transcribe_after_recording": true,
            "live_transcription": true
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.live_transcription);
    }

    #[test]
    fn existing_configs_skip_onboarding_practice() {
        let json = r#"{ "language": "es" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.onboarding_done);
        assert!(cfg.onboarding_practice_done);
    }

    #[test]
    fn existing_configs_start_with_window_guides_unseen() {
        let json = r#"{ "language": "es" }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert!(cfg.coach_seen.is_empty());
        assert!(!cfg.coach_off);
    }

    #[test]
    fn new_install_starts_onboarding_and_practice() {
        let cfg = Config::default();
        assert!(!cfg.onboarding_done);
        assert!(!cfg.onboarding_practice_done);
    }

    #[test]
    fn migrates_legacy_ollama_fields() {
        let json = r#"{
            "summary_backend": "ollama",
            "ollama_base_url": "http://localhost:11434",
            "ollama_model": "mistral"
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "mistral");
        assert_eq!(cfg.summary_base_url, "http://localhost:11434");
    }

    #[test]
    fn migrates_retired_groq_summary_models() {
        let json = r#"{
            "summary_backend": "groq",
            "summary_model": "meta-llama/llama-4-maverick-17b-128e-instruct"
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "openai/gpt-oss-120b");

        let json = r#"{
            "summary_backend": "groq",
            "summary_model": "llama-3.1-8b-instant"
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "openai/gpt-oss-20b");

        let json = r#"{
            "summary_backend": "groq",
            "summary_model": "qwen/qwen3.6-27b"
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "qwen/qwen3.8-27b");

        let json = r#"{
            "summary_backend": "groq",
            "summary_model": "openai/gpt-oss-120b"
        }"#;
        let cfg: Config = serde_json::from_str::<ConfigFile>(json).unwrap().into();
        assert_eq!(cfg.summary_model, "openai/gpt-oss-120b");
    }
}
