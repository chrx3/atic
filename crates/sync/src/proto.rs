//! Mensajes del canal y su encuadre.
//!
//! Una sola corriente bidireccional por conexión. Cada mensaje es JSON con un
//! prefijo de 4 bytes (big endian) con su largo. JSON y no binario: el volumen
//! es mínimo (una foto de agentes cada tanto) y se puede leer al depurar.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Versión del protocolo en el ALPN: un cambio incompatible cambia el ALPN.
pub const ALPN: &[u8] = b"atic/sync/1";

/// Tope por mensaje. Una foto de agentes no llega a 100 KB; lo grande es una
/// imagen del portapapeles pedida a propósito (ver [`MAX_IMAGE_BYTES`]).
const MAX_FRAME: u32 = 8 << 20;

/// Tope de una imagen completa del portapapeles (base64 incluido cabe en el frame).
pub const MAX_IMAGE_BYTES: usize = 5 << 20;
/// Tope de una miniatura del historial.
pub const MAX_THUMB_BYTES: usize = 48 * 1024;

/// Lo que el escritorio sabe de un agente. Espeja `AgentPresence` del desktop
/// más el permiso pendiente, que solo traen las sesiones que Atic maneja.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub id: String,
    pub backend_id: String,
    pub backend_name: String,
    /// Último segmento del `cwd`.
    pub project: String,
    pub status: AgentStatus,
    pub activity: Option<AgentActivity>,
    pub preview: Option<String>,
    /// Solo si el celular puede contestarlo.
    pub permission: Option<PermissionAsk>,
    /// El título de la conversación (Atic Code), si lo tiene. Un PC viejo no lo manda.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Terminó un turno y nadie lo ha mirado: va en «Por revisar» hasta
    /// [`AgentAction::Accept`] o hasta que se mire en el PC.
    #[serde(default)]
    pub unread: bool,
    /// El modelo que usa («claude-opus-4-1»…), si se sabe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// La última vez que hizo algo, en milisegundos desde 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<i64>,
    /// Vive en una conversación de Atic Code: recibe imágenes y se puede
    /// detener ([`AgentAction::Stop`]). Uno de consola solo recibe texto.
    #[serde(default)]
    pub chat: bool,
    /// Es un subagente delegado (`atic_delegate`): recibe mensajes solo de la
    /// conversación que lo delegó, así que el celular no le ofrece escribirle.
    #[serde(default)]
    pub subagent: bool,
    /// El `id` de la tarjeta de la conversación que lo delegó, si está en Atic Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// El rol con que se le delegó («review»…), si tenía uno.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// El modo de permisos de su conversación (`default`, `acceptEdits`, `plan`,
    /// `bypassPermissions` o el modo de un agente ACP), si se sabe ([`feature::PROJECTS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub permission_mode: Option<String>,
    /// El esfuerzo elegido (`low`…`max`); vacío o `None`: el predeterminado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub effort: Option<String>,
    /// La clave de su conversación en Atic Code: la misma que vuelve en
    /// [`ToPhone::ChatCreated`], para reconocer la tarjeta de un chat recién creado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub chat_key: Option<String>,
    /// El [`ProjectInfo::id`] de su proyecto, si es una conversación de Atic Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub project_id: Option<String>,
}

/// Lo que el celular le puede hacer a un agente además de escribirle ([`feature::AGENTS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum AgentAction {
    /// Lo que terminó queda revisado, como «Aceptar» en la pill.
    Accept,
    /// Abrir su conversación en el PC, al frente.
    Open,
    /// Detener el turno en curso (pide además [`feature::PROMPT`]).
    Stop,
}

/// Una imagen que va con un mensaje para un agente ([`ToDesktop::Prompt`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PromptImage {
    /// `image/jpeg`, `image/png`, `image/webp` o `image/gif`.
    pub mime: String,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
}

/// Qué es cada parte de lo que se mira en vivo ([`ToPhone::AgentEntries`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum EntryKind {
    /// Lo que escribió el usuario (texto plano), con sus imágenes.
    User,
    /// La respuesta del agente, en Markdown.
    Assistant,
    /// Una herramienta que usó: una línea corta («Editando main.rs»).
    Tool,
    /// Un aviso del agente o de Atic, en una línea o dos: un modelo que cambió, un
    /// contexto compactado, un traspaso. Solo a un celular con [`feature::ENTRY_NOTICES`].
    Notice,
    /// Un error del proveedor o del agente (sin sesión, sin cuota, sin red…), con el
    /// mensaje listo para leer. Solo a un celular con [`feature::ENTRY_NOTICES`].
    Error,
}

/// Una parte de la conversación que se mira en vivo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AgentEntry {
    pub kind: EntryKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<EntryImage>,
    /// La herramienta con detalle, solo a un celular con [`feature::TOOLS`]. Una
    /// entrada con el mismo [`ToolCall::id`] que otra anterior la completa (así llega
    /// el resultado): trae el `status` y el `detail` nuevos, y `verb`, `target` y `diff`
    /// vacíos que se conservan de la anterior. Esas entradas traen `text` vacío y a un
    /// celular viejo no se le mandan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub tool: Option<ToolCall>,
}

/// Cómo va una herramienta ([`ToolCall`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

/// Una herramienta que usó el agente, con detalle ([`feature::TOOLS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// El id de la llamada (`tool_use_id`): el resultado llega con el mismo.
    #[serde(default)]
    pub id: String,
    /// El nombre de la herramienta («Edit», «Bash», «Read»…).
    pub verb: String,
    /// Sobre qué: la ruta, el comando, el patrón o la URL. Puede ir vacío.
    #[serde(default)]
    pub target: String,
    pub status: ToolStatus,
    /// La salida o la entrada completa, hasta [`MAX_TOOL_DETAIL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Las líneas que cambian (`-` quita, `+` suma), hasta [`MAX_TOOL_DIFF`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Se cortó `detail` o `diff` por el tope: lo entero se pide como archivo.
    #[serde(default)]
    pub truncated: bool,
}

/// Tope del detalle de una herramienta: lo grande va por la corriente de archivos.
pub const MAX_TOOL_DETAIL: usize = 8 * 1024;
/// Tope del diff de una herramienta.
pub const MAX_TOOL_DIFF: usize = 64 * 1024;

impl ToolCall {
    /// Corta `detail` y `diff` a sus topes (en un borde de carácter) y lo marca.
    pub fn cap(&mut self) {
        let mut cut = false;
        for (text, max) in [(&mut self.detail, MAX_TOOL_DETAIL), (&mut self.diff, MAX_TOOL_DIFF)] {
            if let Some(text) = text.as_mut().filter(|t| t.len() > max) {
                let mut end = max;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                text.push('…');
                cut = true;
            }
        }
        for text in [&mut self.verb, &mut self.target] {
            if text.len() > 1024 {
                let mut end = 1024;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                text.push('…');
                cut = true;
            }
        }
        self.truncated |= cut;
    }
}

/// Algo que se elige de una lista (un modelo, un modo, un agente): su id y su nombre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Choice {
    pub id: String,
    pub name: String,
}

/// Una conversación guardada de un proyecto ([`ProjectInfo::sessions`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ProjectSession {
    /// El id de la sesión: el mismo que [`AgentCard::id`] cuando está abierta.
    pub id: String,
    pub title: String,
    /// La última actividad, en milisegundos desde 1970.
    #[serde(default)]
    pub updated_ms: Option<i64>,
    /// La rama de git en la que quedó.
    #[serde(default)]
    pub branch: Option<String>,
    /// Está abierta en Atic Code (tiene tarjeta en [`ToPhone::Agents`]).
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub unread: bool,
    /// El agente (`claude`, `opencode`…), si se sabe.
    #[serde(default)]
    pub agent: Option<String>,
}

/// Un proyecto (espacio) de Atic Code ([`ToPhone::Projects`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    /// Su carpeta principal, para mostrarla (el celular nunca manda rutas absolutas).
    pub root: String,
    #[serde(default)]
    pub branch: Option<String>,
    /// Lo más nuevo primero, hasta [`MAX_PROJECT_SESSIONS`].
    #[serde(default)]
    pub sessions: Vec<ProjectSession>,
}

/// Proyectos que van en un [`ToPhone::Projects`].
pub const MAX_PROJECTS: usize = 100;
/// Conversaciones por proyecto.
pub const MAX_PROJECT_SESSIONS: usize = 60;

/// Un archivo cambiado (o un artefacto) del proyecto de un agente ([`ToPhone::Changes`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    /// Relativa a la raíz del proyecto, con `/`: lo que se pide en [`ToDesktop::FetchFile`].
    pub rel_path: String,
    /// `M` modificado, `A` agregado, `N` sin seguimiento, `D` borrado, `R` renombrado,
    /// `I` ignorado por git (un artefacto de compilación).
    pub status: String,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    /// En bytes; 0 si se borró.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub binary: bool,
    #[serde(default)]
    pub ignored: bool,
    /// Está en la lista de bloqueo (`.env`, llaves…): se lista pero no se baja.
    #[serde(default)]
    pub blocked: bool,
}

/// Archivos que van en un [`ToPhone::Changes`].
pub const MAX_CHANGED_FILES: usize = 2000;

/// Un archivo que calzó en una búsqueda ([`ToPhone::FileMatches`]): ya quedó
/// ofrecido, así que se baja con [`ToDesktop::FetchFile`] como lo de [`ToPhone::Changes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct FileMatch {
    /// Relativa a la raíz del proyecto, con `/`.
    pub rel_path: String,
    /// En bytes.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mime: String,
    /// Cuándo cambió por última vez, en milisegundos desde 1970.
    #[serde(default)]
    pub modified_ms: i64,
}

/// Coincidencias que van en un [`ToPhone::FileMatches`].
pub const MAX_FILE_MATCHES: usize = 200;

/// Una imagen de un mensaje, achicada para el celular (JPEG de unos 720 px).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EntryImage {
    pub mime: String,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Imágenes por mensaje para un agente.
pub const MAX_PROMPT_IMAGES: usize = 4;
/// Lo que pesan todas juntas (base64 incluido cabe en el frame).
pub const MAX_PROMPT_IMAGE_BYTES: usize = 5 << 20;

/// Si las imágenes de un mensaje caben: cuántas, cuánto pesan y de qué tipo.
pub fn prompt_images_ok(images: &[PromptImage]) -> bool {
    images.len() <= MAX_PROMPT_IMAGES
        && images.iter().map(|i| i.data.len()).sum::<usize>() <= MAX_PROMPT_IMAGE_BYTES
        && images.iter().all(|i| !i.data.is_empty() && matches!(i.mime.as_str(), "image/jpeg" | "image/png" | "image/webp" | "image/gif"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum AgentStatus {
    Working,
    Waiting,
    Ready,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum ActivityKind {
    Thinking,
    Writing,
    Editing,
    Reading,
    Searching,
    Running,
    Delegating,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AgentActivity {
    pub kind: ActivityKind,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct PermissionAsk {
    pub id: String,
    pub title: String,
    pub detail: Option<String>,
    pub can_allow_always: bool,
    /// Si no está vacío, el permiso es una pregunta del agente
    /// (`AskUserQuestion`): se contesta con [`ToDesktop::Answer`], no con
    /// permitir o rechazar.
    #[serde(default)]
    pub questions: Vec<AgentQuestion>,
}

/// Una pregunta con opciones que hace el agente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestion {
    pub question: String,
    /// Un rótulo corto («BD», «Tests»).
    pub header: String,
    pub options: Vec<QuestionOption>,
    /// Se puede elegir más de una opción.
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

/// Igual que `PermissionDecision` en `agents/mod.rs` del desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Allow,
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum ClipKind {
    #[default]
    Text,
    Image,
}

/// Algo que se copió en un equipo y viaja al otro.
///
/// Las imágenes del historial viajan como miniatura; la imagen entera se pide
/// aparte ([`ToDesktop::FetchImage`]) solo si el usuario la toca.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ClipItem {
    pub id: String,
    /// Vacío en las imágenes.
    pub text: String,
    #[serde(default)]
    pub kind: ClipKind,
    /// Miniatura JPEG de una imagen.
    #[serde(default, with = "b64_opt", skip_serializing_if = "Option::is_none")]
    pub thumb: Option<Vec<u8>>,
    /// Tamaño de la imagen original, en píxeles.
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// Quién lo copió, para mostrarlo ("PC de Carlos", "Galaxy S24").
    pub source_name: String,
    /// Epoch en milisegundos, según el reloj de quien lo copió.
    pub copied_at_ms: i64,
    /// Fijado en el historial del PC.
    #[serde(default)]
    pub pinned: bool,
}

/// Tope de cada texto del historial que viaja al celular: el historial entero
/// va en un mensaje y no puede pasar el tope de [`MAX_FRAME`].
pub const MAX_HISTORY_ITEM_BYTES: usize = 16 * 1024;
/// Cuántos textos del historial viajan.
pub const MAX_HISTORY_ITEMS: usize = 30;

/// Lo que pasa en el PC fuera de los agentes: lo que suena y si está grabando.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct PcState {
    pub media: Option<MediaState>,
    pub recording: Option<RecordingState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct MediaState {
    pub title: String,
    pub artist: String,
    /// De qué app viene, legible («Spotify»).
    pub app: String,
    pub playing: bool,
    pub can_toggle: bool,
    pub can_next: bool,
    pub can_prev: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct RecordingState {
    /// Epoch en milisegundos: el celular cuenta el cronómetro solo.
    pub started_at_ms: i64,
}

/// Lo que el celular le puede pedir al PC fuera de los permisos.
///
/// No hay «empezar a grabar»: prender el micrófono del PC a distancia es otra
/// conversación. Detener sí, que es lo que se olvida.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum PcCommand {
    MediaToggle,
    MediaNext,
    MediaPrev,
    StopRecording,
    // Desde acá, solo a un PC con [`feature::CONTROL`].
    VolumeUp,
    VolumeDown,
    Mute,
    LockScreen,
    SlideNext,
    SlidePrev,
    // Desde acá, solo a un PC con [`feature::REMOTE`].
    /// Suspender el PC.
    Sleep,
}

impl PcCommand {
    /// La función que tiene que anunciar el PC para recibirlo: uno viejo no
    /// conoce el comando y cortaría la sesión. `None`: lo conocen todos.
    pub fn feature(self) -> Option<&'static str> {
        match self {
            Self::MediaToggle | Self::MediaNext | Self::MediaPrev | Self::StopRecording => None,
            Self::VolumeUp | Self::VolumeDown | Self::Mute | Self::LockScreen | Self::SlideNext | Self::SlidePrev => {
                Some(feature::CONTROL)
            }
            Self::Sleep => Some(feature::REMOTE),
        }
    }
}

/// Puntero y teclado: celular → PC (`REMOTE`) o PC → celular (`SCREEN_CONTROL`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InputEvent {
    /// Mover el puntero, en puntos de pantalla.
    Move { dx: f32, dy: f32 },
    /// Desplazar, en puntos; `dy` positivo baja por la página.
    Scroll { dx: f32, dy: f32 },
    Click { button: MouseButton },
    /// Apretar o soltar un botón, para arrastrar.
    Button { button: MouseButton, down: bool },
    /// Texto tal cual, como si se tecleara.
    Text { text: String },
    Key { key: PcKey },
    /// Teclas con modificadores (Ctrl, Alt, Shift, Cmd/Win) y atajos como copiar y pegar.
    /// Solo a quien anuncia [`feature::KEY_COMBOS`]: un equipo viejo no lo conoce y
    /// cortaría la sesión al leerlo.
    Combo { mods: Vec<KeyModifier>, key: ComboKey },
    /// Poner el puntero de 0 a 1 sobre el cuadro de la pantalla compartida.
    PointerTo { x: f32, y: f32 },
    /// Un dedo sobre la pantalla compartida del PC: `x`, `y` de 0 a 1 sobre el cuadro mostrado
    /// (el espacio de la imagen, ya con la rotación aplicada: el celular no necesita saber cómo está girado el PC).
    /// Solo a quien anuncia [`feature::TOUCH`]. `id`: el dedo (0..10). `pressure`: 0..1 (1 si no se sabe).
    Touch { id: u32, phase: TouchPhase, x: f32, y: f32, pressure: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// En qué va un dedo de un [`InputEvent::Touch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

/// Teclas sueltas y atajos que cambian según el sistema: cada PC los traduce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum PcKey {
    Enter,
    Escape,
    Backspace,
    Tab,
    Space,
    Up,
    Down,
    Left,
    Right,
    /// Cambiar a la app anterior (⌘Tab, Alt+Tab).
    AppSwitch,
    /// Pantalla completa de la ventana del frente (⌃⌘F, F11).
    Fullscreen,
    /// Ver el escritorio (F11 en Mac, Win+D).
    ShowDesktop,
    /// Pantalla en negro en una presentación (B en PowerPoint, Keynote y Slides).
    BlackScreen,
    Home,
    Recents,
    Delete,
}

/// Modificadores de un [`InputEvent::Combo`]. `Meta` es Cmd en Mac y la tecla Win
/// en Windows; `Primary` es Cmd en Mac y Ctrl en Windows, para copiar y pegar
/// sin que el celular sepa en qué sistema está el PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum KeyModifier {
    Ctrl,
    Alt,
    Shift,
    Meta,
    Primary,
}

/// La tecla de un [`InputEvent::Combo`]: una tecla con nombre o un solo carácter imprimible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ComboKey {
    Named { key: PcKey },
    Char { ch: String },
}

impl ComboKey {
    /// Una tecla con nombre vale; un carácter, uno solo imprimible.
    fn valid(&self) -> bool {
        match self {
            Self::Named { .. } => true,
            Self::Char { ch } => {
                let mut chars = ch.chars();
                matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_control())
            }
        }
    }
}

impl InputEvent {
    /// Texto no vacío y dentro del tope, en bytes; y combos con modificadores y una
    /// tecla que vale.
    pub fn valid(&self) -> bool {
        match self {
            Self::Text { text } => !text.is_empty() && text.len() <= MAX_INPUT_TEXT,
            Self::Combo { mods, key } => !mods.is_empty() && mods.len() <= MAX_COMBO_MODS && key.valid(),
            Self::Touch { id, x, y, pressure, .. } => {
                *id < 10 && en_el_cuadro(*x) && en_el_cuadro(*y) && (0.0..=1.0).contains(pressure)
            }
            _ => true,
        }
    }
}

/// Un valor de 0 a 1 sobre el cuadro compartido, con un margen chico por el
/// redondeo al tocar el borde. NaN e infinito no caen en el rango.
pub(crate) fn en_el_cuadro(v: f32) -> bool {
    (-0.001..=1.001).contains(&v)
}

/// Recorta al cuadro una coordenada que ya pasó [`en_el_cuadro`]: el margen
/// chico por el redondeo no llega a quien dibuja ni a quien toca.
pub(crate) fn en_el_cuadro_recortado(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

/// El cursor del PC entra o sale de la pantalla del celular ([`ToPhone::CursorIn`],
/// [`feature::CURSOR_IN`]). No es [`ToPhone::Cursor`]: ese es el puntero dibujado
/// sobre el video compartido ([`feature::SCREEN_CURSOR`]) y su JSON ya existe.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CursorAction {
    /// El cursor del PC aparece sobre la pantalla del celular, ya girada:
    /// `x`, `y` de 0 a 1 sobre el cuadro entero.
    Enter { x: f32, y: f32 },
    /// El cursor del PC sale de la pantalla del celular.
    Leave,
}

impl CursorAction {
    /// Coordenadas finitas y dentro del cuadro (con el margen de
    /// [`en_el_cuadro`]). `Leave` siempre vale.
    pub fn valid(&self) -> bool {
        match self {
            Self::Enter { x, y } => en_el_cuadro(*x) && en_el_cuadro(*y),
            Self::Leave => true,
        }
    }
}

/// Por qué el cursor del PC dejó el celular ([`ToDesktop::CursorLeft`]). Un
/// valor que este lado no conoce se lee como [`CursorLeft::Other`]: el que
/// avisa es nuevo y el que escucha no se entera de que hubo un motivo mejor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum CursorLeft {
    /// El usuario tocó el celular: tomó el control con el dedo.
    Local,
    /// La pantalla del celular se bloqueó.
    Locked,
    /// No hay permiso de accesibilidad, o la opción se apagó.
    Denied,
    #[default]
    #[serde(other)]
    Other,
}

/// Lados sanos de una pantalla de celular ([`ToDesktop::PhoneDisplay`], en
/// píxeles tal como está girada ahora): ni un punto ni una pared entera.
pub(crate) fn display_size_ok(width: u32, height: u32) -> bool {
    (64..=16384).contains(&width) && (64..=16384).contains(&height)
}

/// Cuántos modificadores trae un [`InputEvent::Combo`], como mucho: con los cinco
/// repetidos ya sobra.
pub const MAX_COMBO_MODS: usize = 4;

/// Tope de un [`InputEvent::Text`]: lo que se teclea de una vez.
pub const MAX_INPUT_TEXT: usize = 1024;

/// Una acción del PC que el celular puede mostrar y ejecutar ([`feature::ACTIONS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ActionInfo {
    pub id: String,
    pub title: String,
    pub description: String,
    /// `"read"`, `"act"`, `"send_out"` o `"sensitive"`.
    pub risk: String,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub reason: Option<String>,
    /// JSON Schema de la entrada, serializado como texto.
    #[serde(default)]
    pub input: String,
}

/// Topes de las acciones pedidas desde el celular ([`feature::ACTIONS`]).
pub const MAX_ACTIONS: usize = 500;
pub const MAX_ACTION_REQ_ID: usize = 128;
pub const MAX_ACTION_ID: usize = 128;
pub const MAX_ACTION_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_ACTION_RESULT_BYTES: usize = 1 << 20;

/// Un comando con «/» o una skill de un agente ([`feature::COMMANDS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SlashCommand {
    /// Sin la barra inicial: `review`, `compact`.
    pub name: String,
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = ""))]
    pub description: String,
}

/// La función con que un PC anuncia que atiende la operación `op` ([`feature::CODE_OPS`]).
pub fn op_feature(op: &str) -> String {
    format!("op:{op}")
}

/// Si `op` tiene forma de operación: `git.status`, `chat.queue.remove`.
pub fn op_name_ok(op: &str) -> bool {
    !op.is_empty() && op.len() <= MAX_CODE_OP && op.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_'))
}

/// Topes de [`ToDesktop::CodeOp`], [`ToPhone::CodeReply`] y [`ToPhone::CodePush`]. Como texto
/// dentro del JSON del mensaje cada comilla pesa doble: por eso quedan bajo `MAX_FRAME`.
pub const MAX_CODE_OP: usize = 64;
pub const MAX_CODE_REQ_ID: usize = 128;
pub const MAX_CODE_INPUT: usize = 1 << 20;
pub const MAX_CODE_RESULT: usize = 3 << 20;

/// La clave de una parte de una conversación ([`KeyedEntry`]): crece con la conversación
/// (`seq`, y `part` dentro de él) y no cambia mientras no cambie [`ChatPatch::epoch`]. Sus
/// números no significan nada para el celular: solo sirven para ordenar y reemplazar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EntryKey {
    pub seq: u64,
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = 0))]
    pub part: u32,
}

/// Una parte de la conversación con su clave.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct KeyedEntry {
    pub key: EntryKey,
    pub entry: AgentEntry,
}

/// Texto que se suma al final de una parte que el celular ya tiene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TextAppend {
    pub key: EntryKey,
    pub text: String,
}

/// Un mensaje que espera a que el agente termine el turno.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    /// Cuántas imágenes y archivos lleva.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = 0))]
    pub attachments: u32,
}

/// Lo que cambió en la conversación que mira el celular ([`ToPhone::ChatPatch`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ChatPatch {
    pub agent_id: String,
    /// De dónde salen las claves: si cambia (se abrió o cerró Atic Code, se volvió atrás…),
    /// lo que el celular tenía ya no calza. Solo cambia junto con `reset`.
    pub epoch: String,
    /// 1 en el que trae `reset` y uno más en cada parche. Un salto es un parche perdido: el
    /// celular vuelve a pedir mirar y llega todo de nuevo.
    pub rev: u64,
    /// Parte de cero: bota lo que hubiera de esa conversación.
    #[serde(default)]
    pub reset: bool,
    /// Partes nuevas, o que reemplazan a la que tenía esa clave.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<KeyedEntry>,
    /// Lo que creció de una parte que ya estaba (el texto que va escribiendo).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub appends: Vec<TextAppend>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<EntryKey>,
    /// Hay más antes de lo primero que se mandó. Solo cuenta con `reset`.
    #[serde(default)]
    pub older: bool,
    /// Los mensajes en cola; sin él, siguen los de antes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<Vec<QueuedPrompt>>,
}

/// Partes por página de [`ToDesktop::ChatHistory`].
pub const MAX_CHAT_PAGE: usize = 200;

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Topes de [`ToDesktop::ListCommands`] y [`ToPhone::Commands`].
pub const MAX_COMMANDS: usize = 500;
pub const MAX_COMMAND_NAME: usize = 128;
pub const MAX_COMMAND_DESCRIPTION: usize = 300;
/// Tope de la ruta de [`ToDesktop::FetchPath`], en bytes.
pub const MAX_FETCH_PATH: usize = 4096;

/// La lista de comandos como sale al celular: sin la barra inicial ni espacios, sin
/// nombres vacíos ni repetidos (sin distinguir mayúsculas; vale el primero), con los
/// textos a su tope y hasta [`MAX_COMMANDS`].
pub fn clean_commands(commands: Vec<SlashCommand>) -> Vec<SlashCommand> {
    fn cut(mut text: String, max: usize) -> String {
        if text.len() > max {
            let mut end = max;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        text
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for command in commands {
        let name = command.name.trim().trim_start_matches('/').trim().to_string();
        if name.is_empty() || !seen.insert(name.to_lowercase()) {
            continue;
        }
        out.push(SlashCommand { name: cut(name, MAX_COMMAND_NAME), description: cut(command.description.trim().to_string(), MAX_COMMAND_DESCRIPTION) });
        if out.len() == MAX_COMMANDS {
            break;
        }
    }
    out
}

/// Lo que cada lado anuncia al saludar ([`ToDesktop::Hello`], [`ToPhone::Welcome`]).
///
/// Un mensaje nuevo solo se manda a quien anunció su función: un equipo viejo
/// no conoce el mensaje, falla al leerlo y corta la sesión. Así cada función
/// se prende sola cuando los dos lados la tienen.
pub mod feature {
    /// Archivos en los dos sentidos, por una corriente aparte ([`super::FileHeader`]).
    pub const FILES: &str = "files";
    /// Las notificaciones del celular en el PC, y contestarlas desde ahí.
    pub const NOTICES: &str = "notices";
    /// Las llamadas del celular en el PC: quién llama, contestar o colgar.
    pub const CALLS: &str = "calls";
    /// Escribirle a un agente del PC desde el celular.
    pub const PROMPT: &str = "prompt";
    /// Ver en vivo lo que escribe un agente.
    pub const WATCH: &str = "watch";
    /// Volumen, bloquear y diapositivas ([`super::PcCommand`] más allá de la música).
    pub const CONTROL: &str = "control";
    /// Panel táctil, teclado, atajos y suspender ([`super::InputEvent`], [`super::PcCommand::Sleep`]).
    pub const REMOTE: &str = "remote";
    /// Atajos con modificadores (Ctrl, Cmd/Win, copiar y pegar) sobre
    /// [`super::InputEvent::Combo`]. Pide además [`REMOTE`]: lo anuncia el PC junto
    /// con él (mismo permiso) y el celular solo lo manda a quien lo anuncia.
    pub const KEY_COMBOS: &str = "key_combos";
    /// El PC hace sonar el celular para encontrarlo ([`super::ToPhone::Ring`]).
    pub const FIND: &str = "find";
    /// Abrir un enlace en el otro equipo ([`super::ToDesktop::OpenUrl`], [`super::ToPhone::OpenUrl`]).
    pub const LINKS: &str = "links";
    /// El PC pide una foto con la cámara del celular ([`super::ToPhone::TakePhoto`]).
    pub const PHOTO: &str = "photo";
    /// Tarjetas con título, «por revisar» y modelo, las acciones de
    /// [`super::AgentAction`] y mensajes con imágenes ([`super::ToDesktop::Prompt`]).
    pub const AGENTS: &str = "agents";
    /// Los permisos cambian sin reconectar ([`super::ToPhone::Features`]) y el
    /// celular puede pedir los que le faltan ([`super::ToDesktop::RequestAccess`]).
    pub const ACCESS: &str = "access";
    /// La pantalla del celular en el PC, por la conexión de video aparte
    /// ([`crate::video`], ALPN `atic/video/1`).
    pub const SCREEN: &str = "screen";
    /// La pantalla del PC en el celular (el mismo canal de video, al revés) y
    /// [`super::InputEvent::PointerTo`] para tocarla.
    pub const SCREEN_OUT: &str = "screen_out";
    /// Controlar la pantalla que comparte el celular.
    pub const SCREEN_CONTROL: &str = "screen_control";
    /// Tocar la pantalla del PC con dedos de verdad ([`super::InputEvent::Touch`]):
    /// lo anuncia el PC que sabe recibirlos y el celular que sabe mandarlos, y solo
    /// va si los dos lo tienen. Pide además [`REMOTE`] (y [`SCREEN_OUT`] para mirar),
    /// como [`KEY_COMBOS`].
    pub const TOUCH: &str = "touch";
    /// El celular dibuja el puntero del PC por su cuenta ([`super::ToPhone::Cursor`]):
    /// lo anuncia solo el celular que sabe dibujarlo. Con él, el PC captura su
    /// pantalla sin el puntero y lo manda aparte; sin él, el puntero va quemado en
    /// los cuadros como siempre.
    pub const SCREEN_CURSOR: &str = "screen_cursor";
    /// El PC le pide al celular que comparta su pantalla, y de paso que abra la app de
    /// una notificación ([`super::ToPhone::ShareScreen`]). El celular decide: Android
    /// pide su confirmación para grabar la pantalla en cada sesión.
    pub const SCREEN_REQUEST: &str = "screen_request";
    /// Los proyectos de Atic Code con sus conversaciones ([`super::ToDesktop::ListProjects`]),
    /// el modo, el modelo y el esfuerzo en cada tarjeta, los cambios del proyecto de un
    /// agente ([`super::ToDesktop::ListChanges`]) y, si además está [`PROMPT`], crear un chat
    /// y cambiarle el modelo o el modo ([`super::ToDesktop::NewChat`]).
    pub const PROJECTS: &str = "projects";
    /// Las herramientas con detalle en lo que se mira en vivo ([`super::ToolCall`]).
    pub const TOOLS: &str = "tools";
    /// Bajar archivos del proyecto de un agente ([`super::ToDesktop::FetchFile`]) y los
    /// avisos de artefactos nuevos ([`super::ToPhone::ArtifactReady`]). Pide además
    /// [`FILES`]; el PC lo deja apagado hasta que se prenda en sus ajustes.
    pub const PROJECT_FILES: &str = "project_files";
    /// Buscar archivos por nombre en el proyecto de un agente
    /// ([`super::ToDesktop::SearchFiles`]) y bajar lo encontrado con
    /// [`super::ToDesktop::FetchFile`]. Pide además [`PROJECTS`]; el PC lo deja
    /// apagado hasta que se prenda en sus ajustes (junto con [`PROJECT_FILES`]).
    pub const PROJECT_SEARCH: &str = "project_search";
    /// El PC le pide al celular que lo deje controlarlo ([`super::ToPhone::RequestControl`]).
    /// El celular lo anuncia siempre (no como [`SCREEN_CONTROL`], que solo va prendido): así
    /// el PC sabe que puede pedirlo aunque todavía no esté permitido.
    pub const CONTROL_REQUEST: &str = "control_request";
    /// Un archivo se ofrece antes de mandarlo: quien lo manda espera con solo el
    /// encabezado ([`super::FileHeader::offer`]) y quien lo recibe contesta si lo acepta
    /// ([`super::ToDesktop::FileAnswer`], [`super::ToPhone::FileAnswer`]) antes de que
    /// viaje un byte del contenido. Sin esto en los dos lados, el archivo va de corrido.
    pub const FILE_OFFER: &str = "file_offer";
    /// El celular cuenta si abrió el enlace que le mandó el PC ([`super::ToDesktop::UrlResult`]).
    pub const LINK_RESULT: &str = "link_result";
    /// El celular puede mandar su cámara al PC ([`super::ToPhone::ShareCamera`], el
    /// video con `VideoSource::Camera` en `atic/video/2`). Apagada por defecto en los
    /// dos lados: el PC la anuncia solo si el usuario la prendió en sus ajustes y el
    /// celular solo si la prendió en la app ([`crate::phone::Phone::set_camera_enabled`]).
    /// Por eso no va en [`all`].
    pub const CAMERA: &str = "camera";
    /// El micrófono del celular en el PC, por la conexión de audio aparte
    /// (`atic/audio/1`, ver [`crate::audio`]). Como [`CAMERA`]: apagada por defecto
    /// en los dos lados y no va en [`all`].
    pub const MIC: &str = "mic";
    /// El cursor del PC cruza al celular y maneja el suyo, sin compartir pantalla
    /// ([`super::ToPhone::CursorIn`], [`super::ToDesktop::PhoneDisplay`],
    /// [`super::ToDesktop::CursorLeft`]). Como [`CAMERA`] y [`MIC`]: apagada por
    /// defecto en los dos lados y no va en [`all`]: se anuncia solo prendida.
    pub const CURSOR_IN: &str = "cursor_in";
    /// El celular puede listar y ejecutar las acciones del PC
    /// ([`super::ToDesktop::ListActions`], [`super::ToDesktop::RunAction`],
    /// [`super::ToPhone::Actions`], [`super::ToPhone::ActionResult`]).
    /// El celular la anuncia en [`all`]; el PC la anuncia según Ajustes → Celular.
    pub const ACTIONS: &str = "actions";
    /// Bajar un archivo por su ruta en el PC, aunque esté fuera del proyecto
    /// ([`super::ToDesktop::FetchPath`]): solo uno de la carpeta del agente o que el
    /// agente nombró en la conversación, y nunca uno sensible. Lo anuncia el PC solo con
    /// los archivos prendidos en sus ajustes (junto con [`PROJECT_FILES`]); pide además
    /// [`FILES`]. El celular no necesita anunciarla: no va en [`all`].
    pub const CHAT_FILES: &str = "chat_files";
    /// La lista completa de skills y comandos con «/» de un agente
    /// ([`super::ToDesktop::ListCommands`], [`super::ToPhone::Commands`]). Lo anuncia el
    /// PC y también el celular (va en [`all`]): la respuesta solo sale si están los dos.
    pub const COMMANDS: &str = "commands";
    /// El celular entiende [`super::EntryKind::Notice`] y [`super::EntryKind::Error`] en
    /// lo que se mira en vivo. Lo anuncia solo el celular (va en [`all`]); sin él, el PC
    /// no manda esas partes. No es [`NOTICES`], que son las notificaciones del celular.
    pub const ENTRY_NOTICES: &str = "entry_notices";
    /// Operaciones de Atic Code con nombre ([`super::ToDesktop::CodeOp`],
    /// [`super::ToPhone::CodeReply`], [`super::ToPhone::CodePush`]): git, organizar
    /// conversaciones, uso… Va en los dos lados ([`all`]). Cuáles acepta el PC lo dice
    /// aparte, una función `op:<nombre>` por cada una ([`super::op_feature`]): así una
    /// operación nueva no cambia el protocolo y el celular no ofrece lo que ese PC no sabe.
    pub const CODE_OPS: &str = "code_ops";
    /// Lo que se mira en vivo llega por parches con clave ([`super::ToPhone::ChatPatch`])
    /// y lo anterior se pide por páginas ([`super::ToDesktop::ChatHistory`]). En los dos
    /// lados ([`all`]); sin ella, el PC manda [`super::ToPhone::AgentEntries`] como siempre.
    pub const CHAT_PATCH: &str = "chat_patch";
    /// Un archivo que se cortó sigue desde donde iba ([`super::FileHeader::key`],
    /// `offset` en [`super::ToDesktop::FileAnswer`] y [`super::ToPhone::FileAnswer`]).
    /// Pide además [`FILE_OFFER`]; en los dos lados ([`all`]).
    pub const FILE_RESUME: &str = "file_resume";
    /// El PC recibe adjuntos para un agente, de cualquier tipo y tamaño
    /// ([`super::FileKind::Attachment`]). Solo la anuncia el PC (pide además [`FILES`] y
    /// [`PROMPT`]): no va en [`all`].
    pub const ATTACH_FILES: &str = "attach_files";

    /// Todo lo que sabe hacer este lado; SCREEN_CONTROL se anuncia solo habilitado.
    /// CAMERA, MIC y CURSOR_IN no van: salen solo prendidas a propósito en cada lado.
    pub fn all() -> Vec<String> {
        [FILES, NOTICES, CALLS, PROMPT, WATCH, CONTROL, REMOTE, KEY_COMBOS, FIND, LINKS, PHOTO, ACCESS, AGENTS, SCREEN, SCREEN_OUT, SCREEN_CONTROL, TOUCH, SCREEN_CURSOR, SCREEN_REQUEST, PROJECTS, TOOLS, PROJECT_FILES, PROJECT_SEARCH, CONTROL_REQUEST, FILE_OFFER, LINK_RESULT, ACTIONS, COMMANDS, ENTRY_NOTICES, CODE_OPS, CHAT_PATCH, FILE_RESUME].iter().map(|f| f.to_string()).collect()
    }

    /// Lo que el celular puede pedir con [`super::ToDesktop::RequestAccess`]:
    /// lo que el PC deja apagado de entrada porque teclea en él.
    pub fn requestable(f: &str) -> bool {
        matches!(f, PROMPT | CONTROL | REMOTE)
    }
}

/// Una notificación del celular, para mostrarla en el PC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct PhoneNotice {
    /// La clave de Android: con ella se contesta o se descarta.
    pub key: String,
    /// El paquete de la app («com.whatsapp»).
    pub app: String,
    pub app_name: String,
    pub title: String,
    pub text: String,
    pub posted_at_ms: i64,
    /// La app deja contestar desde la notificación (respuesta rápida).
    pub can_reply: bool,
    /// Ícono chico en PNG.
    #[serde(default, with = "b64_opt", skip_serializing_if = "Option::is_none")]
    pub icon: Option<Vec<u8>>,
}

/// Una llamada en el celular, de cualquier app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CallState {
    /// Quién llama o con quién se habla.
    pub name: String,
    /// Sonando, todavía sin contestar.
    pub incoming: bool,
    /// Desde cuándo se habla (epoch en ms); `None` sonando.
    pub since_ms: Option<i64>,
    pub can_answer: bool,
    pub can_hang_up: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum CallAction {
    Answer,
    HangUp,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    #[default]
    File,
    /// Una reunión: el audio o su transcripción; `meta` trae el JSON de la reunión.
    Meeting,
    /// Un adjunto para un agente, solo a un PC con [`feature::ATTACH_FILES`]. El
    /// [`FileHeader::id`] es el que después nombra `chat.prompt` o `chat.new` en
    /// `attachments`. No es una descarga: no va a Descargas ni avisa.
    Attachment,
}

/// Lo primero de una corriente de archivo; detrás vienen `size` bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct FileHeader {
    pub id: String,
    /// Nombre para guardarlo (sin carpetas: quien recibe lo limpia igual).
    pub name: String,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub kind: FileKind,
    #[serde(default)]
    pub meta: Option<String>,
    /// Quien lo manda espera la respuesta ([`ToDesktop::FileAnswer`] o
    /// [`ToPhone::FileAnswer`]) antes de mandar el contenido ([`feature::FILE_OFFER`]).
    /// Sin esto (un equipo viejo), los bytes vienen detrás sin esperar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub offer: bool,
    /// Qué contenido es, para seguir uno que se cortó ([`feature::FILE_RESUME`]): el mismo
    /// texto mientras no cambie el archivo (sale de su ruta, tamaño y fecha). Solo
    /// `[0-9a-f]`, hasta [`MAX_FILE_KEY`]; otra cosa se ignora ([`file_key_ok`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub key: Option<String>,
}

/// Tope de [`FileHeader::key`].
pub const MAX_FILE_KEY: usize = 64;

/// Si `key` sirve de [`FileHeader::key`]: termina en un nombre de archivo de quien recibe.
pub fn file_key_ok(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_FILE_KEY && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Tope de un archivo. Va por su propia corriente, sin pasar por la memoria.
pub const MAX_FILE_BYTES: u64 = 1 << 40;

/// El nombre de un archivo recibido, sin carpetas ni caracteres raros: lo
/// manda el otro lado y no puede escribir fuera de la carpeta de entrada.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .filter(|c| !c.is_control() && !is_format_char(*c) && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    // Windows no deja terminar en punto o espacio (los come y el nombre cambia).
    let clean = clean.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if clean.is_empty() {
        return "archivo".to_string();
    }
    let clean: String = clean.chars().take(120).collect();
    // CON, NUL.txt, COM1… son dispositivos en Windows, no archivos.
    let stem = clean.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{clean}")
    } else {
        clean
    }
}

/// Caracteres invisibles que cambian cómo se lee un nombre: `foo\u{202E}gpj.exe`
/// se ve como `fooexe.jpg`.
fn is_format_char(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// En qué va la cámara del celular ([`CameraStateInfo::status`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum CameraStatus {
    /// Prendiendo la cámara; todavía no mandan cuadros.
    Starting,
    /// Mandando video.
    Live,
    /// El usuario (o el sistema) negó el permiso.
    Denied,
    #[default]
    Stopped,
}

/// Un lente del celular ([`CameraStateInfo::lenses`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum Lens {
    /// La frontal, la de las selfies.
    Front,
    #[default]
    Back,
}

/// Una resolución que ofrece la cámara: alto en píxeles y cuadros por segundo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CameraResolution {
    pub height: u32,
    pub fps: u32,
}

/// Lentes como mucho en un [`CameraStateInfo`].
pub const MAX_CAMERA_LENSES: usize = 4;
/// Resoluciones como mucho en un [`CameraStateInfo`].
pub const MAX_CAMERA_RESOLUTIONS: usize = 16;

/// Lo que el celular cuenta de su cámara y su micrófono ([`ToDesktop::CameraState`],
/// [`feature::CAMERA`]/[`feature::MIC`]): reemplaza al mensaje anterior.
/// Todo es opcional: un celular que no sabe un dato lo deja en su valor de siempre
/// (0, `false`, vacío) y el PC lo muestra como «no se sabe».
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CameraStateInfo {
    #[serde(default)]
    pub status: CameraStatus,
    /// Los lentes que tiene (frontal, trasera…).
    #[serde(default)]
    pub lenses: Vec<Lens>,
    /// El lente en uso, si se sabe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub lens: Option<Lens>,
    #[serde(default)]
    pub torch_available: bool,
    #[serde(default)]
    pub torch_on: bool,
    /// Zoom óptico-digital: mínimo, máximo y actual (1.0 = sin zoom). 0 si no se sabe.
    #[serde(default)]
    pub zoom_min: f32,
    #[serde(default)]
    pub zoom_max: f32,
    #[serde(default)]
    pub zoom: f32,
    /// Las resoluciones que ofrece (alto y fps).
    #[serde(default)]
    pub resolutions: Vec<CameraResolution>,
    /// La resolución en uso, si se sabe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default))]
    pub resolution: Option<CameraResolution>,
    /// Si el micrófono del celular está mandando audio ([`crate::audio`]).
    #[serde(default)]
    pub mic_active: bool,
    /// Si ese micrófono va silenciado.
    #[serde(default)]
    pub mic_muted: bool,
}

impl CameraStateInfo {
    /// Rangos sanos: listas con tope, zoom finito y dentro de su rango, y
    /// resoluciones posibles. Un mensaje que no pasa se descarta entero.
    pub fn valid(&self) -> bool {
        fn resolucion_ok(r: &CameraResolution) -> bool {
            (16..=8640).contains(&r.height) && (1..=240).contains(&r.fps)
        }
        self.lenses.len() <= MAX_CAMERA_LENSES
            && self.resolutions.len() <= MAX_CAMERA_RESOLUTIONS
            && self.resolutions.iter().all(resolucion_ok)
            && self.resolution.as_ref().is_none_or(resolucion_ok)
            && self.zoom_min.is_finite()
            && self.zoom_max.is_finite()
            && self.zoom.is_finite()
            && self.zoom_min >= 0.0
            && self.zoom_max >= self.zoom_min
            && (self.zoom == 0.0 || (self.zoom >= self.zoom_min && self.zoom <= self.zoom_max))
    }
}

/// Tope de un enlace para abrir en el otro equipo.
pub const MAX_URL_BYTES: usize = 8 * 1024;

/// Si `url` es un enlace web que se puede abrir en el otro equipo: solo
/// `http` y `https`, sin espacios ni caracteres de control. `file:`,
/// `javascript:` o el esquema de una app no pasan: el otro lado lo abriría
/// sin preguntar.
pub fn is_web_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    url.len() <= MAX_URL_BYTES
        && !rest.is_empty()
        && !rest.starts_with('/')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || is_format_char(c))
}

/// Tope de un texto copiado. Más que esto no es un «copiar y pegar» y no vale
/// la pena empujarlo sin que nadie lo pida.
pub const MAX_CLIP_BYTES: usize = 64 * 1024;

/// Del celular al escritorio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToDesktop {
    /// Funciones del celular actualizadas; solo con SCREEN_CONTROL.
    Features { features: Vec<String> },
    /// Primer mensaje de un equipo nuevo: el token del ticket que escaneó.
    #[serde(rename_all = "camelCase")]
    Pair {
        token: String,
        device_name: String,
        #[serde(default)]
        features: Vec<String>,
        /// Lo que identifica a esta instalación de la app en el celular aunque se
        /// reinstale (en Android, `ANDROID_ID`: distinto para cada app firmada con
        /// otra llave). Con él, el PC reemplaza al mismo celular en vez de sumarlo
        /// otra vez. Las versiones viejas no lo mandan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        install_id: Option<String>,
    },
    /// Primer mensaje de un equipo ya pareado.
    #[serde(rename_all = "camelCase")]
    Hello {
        device_name: String,
        #[serde(default)]
        features: Vec<String>,
        /// Como en [`ToDesktop::Pair`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        install_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Decide { agent_id: String, permission_id: String, decision: Decision },
    /// Respuestas a una pregunta del agente: una por pregunta, en orden (las
    /// opciones elegidas o lo que se escribió). Una vacía queda sin contestar.
    Answer { agent_id: String, permission_id: String, answers: Vec<String> },
    /// Lo que el usuario mandó desde el celular al portapapeles del PC.
    Clip { item: ClipItem },
    Command { command: PcCommand },
    /// Pide la imagen entera de un ítem del historial.
    FetchImage { id: String },
    /// Una imagen para el portapapeles del PC (PNG o JPEG).
    Image {
        mime: String,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    /// El historial que guarda el celular, al conectarse. El celular es el
    /// centro: lo que el PC no tiene se suma a su historial (sin tocar su
    /// portapapeles) y lo borrado en otro lado se borra acá. Las imágenes
    /// van sin bytes; el PC pide las que le faltan con [`ToPhone::ClipNeed`].
    ClipSync { items: Vec<ClipItem>, deleted: Vec<String> },
    /// Una imagen del historial del celular que el PC pidió.
    ClipImage {
        id: String,
        mime: String,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    /// El usuario borró ítems en el celular.
    ClipDelete { ids: Vec<String> },
    /// Lo que suena en el celular, para la pill del PC. `None`: nada.
    PhoneMedia {
        media: Option<MediaState>,
        /// Carátula chica en JPEG.
        #[serde(default, with = "b64_opt", skip_serializing_if = "Option::is_none")]
        art: Option<Vec<u8>>,
    },
    /// Una notificación nueva (o actualizada) del celular ([`feature::NOTICES`]).
    Notice { notice: PhoneNotice },
    /// Se fue la notificación en el celular.
    NoticeRemoved { key: String },
    /// La llamada del celular; `None`: ya no hay ([`feature::CALLS`]).
    Call { call: Option<CallState> },
    /// Texto para un agente, como si se escribiera en su consola ([`feature::PROMPT`]).
    ///
    /// Con [`feature::AGENTS`] puede llevar imágenes del celular y del historial
    /// del portapapeles del PC (`clip_ids`, los de [`ToPhone::ClipHistory`]).
    #[serde(rename_all = "camelCase")]
    Prompt {
        agent_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PromptImage>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clip_ids: Vec<String>,
    },
    /// Aceptar, abrir o detener un agente ([`feature::AGENTS`]).
    #[serde(rename_all = "camelCase")]
    AgentAction { agent_id: String, action: AgentAction },
    /// Mirar en vivo lo que escribe un agente; `None`: dejar de mirar ([`feature::WATCH`]).
    #[serde(rename_all = "camelCase")]
    Watch { agent_id: Option<String> },
    /// El puntero o el teclado del PC ([`feature::REMOTE`]).
    Input { event: InputEvent },
    /// Abrir este enlace en el navegador del PC ([`feature::LINKS`]).
    OpenUrl { url: String },
    /// Pedirle al PC que prenda estas funciones ([`feature::requestable`]); quien
    /// está en el PC acepta o rechaza y vuelve [`ToPhone::AccessAnswer`]
    /// ([`feature::ACCESS`]).
    RequestAccess { features: Vec<String> },
    /// La foto que pidió el PC con [`ToPhone::TakePhoto`] (JPEG o PNG, [`feature::PHOTO`]).
    Photo {
        mime: String,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    /// Los proyectos de Atic Code; vuelve [`ToPhone::Projects`] ([`feature::PROJECTS`]).
    ListProjects,
    /// Una conversación nueva en un proyecto, con su primer mensaje (sin mensaje no hay
    /// sesión ni tarjeta). Vuelve [`ToPhone::ChatCreated`] con el mismo `req_id`
    /// ([`feature::PROJECTS`] y [`feature::PROMPT`]).
    #[serde(rename_all = "camelCase")]
    NewChat {
        req_id: String,
        project_id: String,
        /// `claude` (o `None`) u otro agente de [`ToPhone::Projects`]`.agents`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PromptImage>,
    },
    /// El modelo (vacío: el predeterminado) y, si viene, el esfuerzo de una
    /// conversación ([`feature::PROJECTS`] y [`feature::PROMPT`]).
    #[serde(rename_all = "camelCase")]
    SetModel {
        agent_id: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// El modo de permisos (`default`, `acceptEdits`, `plan`, `bypassPermissions`) o el
    /// de un agente ACP. `bypassPermissions` solo si el PC lo permite
    /// ([`ToPhone::Projects`]`.bypass`); si no, vuelve [`ToPhone::CodeError`].
    #[serde(rename_all = "camelCase")]
    SetMode { agent_id: String, mode: String },
    /// Lo que cambió en el proyecto de un agente; vuelve [`ToPhone::Changes`] ([`feature::PROJECTS`]).
    #[serde(rename_all = "camelCase")]
    ListChanges { agent_id: String },
    /// Bajar un archivo del proyecto de un agente: solo una ruta relativa de la última
    /// [`ToPhone::Changes`], de un [`ToPhone::ArtifactReady`] o de un
    /// [`ToPhone::FileMatches`]. Vuelve
    /// [`ToPhone::FetchResult`] y, si se puede, el archivo por su corriente con
    /// [`FileHeader::id`] igual a `req_id` ([`feature::PROJECT_FILES`]).
    #[serde(rename_all = "camelCase")]
    FetchFile { agent_id: String, rel_path: String, req_id: String },
    /// Buscar archivos por nombre en el proyecto de un agente; vuelve
    /// [`ToPhone::FileMatches`]. La consulta trae palabras separadas por espacio (todas
    /// tienen que aparecer en la ruta) y un token que parte con `.` o `*.` filtra por
    /// extensión exacta (así, `.apk` solo trae instalables). Lo encontrado queda ofrecido
    /// y se baja con [`ToDesktop::FetchFile`] ([`feature::PROJECT_SEARCH`]).
    #[serde(rename_all = "camelCase")]
    SearchFiles { agent_id: String, query: String, req_id: String },
    /// La respuesta a un archivo que el PC ofreció ([`FileHeader::offer`], con su mismo
    /// `id`): si se acepta, el PC manda el contenido; si no, corta el envío. `too_large`:
    /// se rechazó por el tamaño del encabezado, sin preguntarle a nadie ([`feature::FILE_OFFER`]).
    #[serde(rename_all = "camelCase")]
    FileAnswer {
        id: String,
        accept: bool,
        #[serde(default)]
        too_large: bool,
        /// Cuántos bytes ya tiene quien recibe: el contenido parte ahí
        /// ([`feature::FILE_RESUME`]). 0, desde el principio.
        #[serde(default, skip_serializing_if = "is_zero")]
        offset: u64,
    },
    /// Qué pasó con el enlace que el PC mandó a abrir ([`ToPhone::OpenUrl`]): se abrió,
    /// o el usuario del celular dijo que no ([`feature::LINK_RESULT`]).
    UrlResult { url: String, opened: bool },
    /// Cámara y micrófono del celular: en qué van, qué lentes y resoluciones
    /// ofrecen y cómo van de zoom, linterna y silencio ([`feature::CAMERA`] o
    /// [`feature::MIC`]). Reemplaza al mensaje anterior.
    CameraState { state: CameraStateInfo },
    /// Tamaño en píxeles de la pantalla del celular tal como está girada ahora,
    /// para que el PC sepa dónde cruza su cursor ([`feature::CURSOR_IN`]). Se
    /// manda al conectarse y al girar; fuera de 64..=16384 se descarta.
    #[serde(rename_all = "camelCase")]
    PhoneDisplay { width: u32, height: u32 },
    /// El cursor del PC dejó el celular y por qué ([`feature::CURSOR_IN`]): el
    /// usuario tocó el celular, se bloqueó, se apagó la opción… Un `reason`
    /// desconocido se lee como [`CursorLeft::Other`].
    CursorLeft { reason: CursorLeft },
    /// Pide el catálogo de acciones del PC; vuelve [`ToPhone::Actions`] con el mismo
    /// `req_id` ([`feature::ACTIONS`]).
    #[serde(rename_all = "camelCase")]
    ListActions { req_id: String },
    /// Baja un archivo por su ruta en el PC, fuera del proyecto si hace falta: la ruta
    /// de una imagen o un archivo que el agente nombró en la conversación. El PC solo lo
    /// entrega si está en la carpeta de ese agente o el agente lo mencionó en lo que le
    /// mandó al celular, y nunca si es sensible (llaves, credenciales, `.env`…); también
    /// pone tope de tamaño (20 MB una imagen, 4 MB lo demás). Vuelve
    /// [`ToPhone::FetchResult`] y, si se puede, el archivo por su corriente con
    /// [`FileHeader::id`] igual a `req_id` ([`feature::CHAT_FILES`] y [`feature::FILES`]).
    #[serde(rename_all = "camelCase")]
    FetchPath { agent_id: String, path: String, req_id: String },
    /// Pide la lista completa de skills y comandos con «/» de un agente; vuelve
    /// [`ToPhone::Commands`] con el mismo `req_id` ([`feature::COMMANDS`]).
    #[serde(rename_all = "camelCase")]
    ListCommands { agent_id: String, req_id: String },
    /// Ejecuta una acción del PC; vuelve [`ToPhone::ActionResult`] con el mismo `req_id`
    /// ([`feature::ACTIONS`]). `input` es un objeto JSON serializado como texto (`""` o
    /// `"{}"` si la acción no pide entrada).
    #[serde(rename_all = "camelCase")]
    RunAction {
        req_id: String,
        id: String,
        #[serde(default)]
        input: String,
    },
    /// Una operación de Atic Code; vuelve [`ToPhone::CodeReply`] con el mismo `req_id`
    /// ([`feature::CODE_OPS`] y la función [`op_feature`] de `op`). `input` es un objeto
    /// JSON como texto, hasta [`MAX_CODE_INPUT`]. Qué operaciones hay y qué lleva cada
    /// una: `docs/CONTRATO_AGENTES_CELULAR.md`.
    #[serde(rename_all = "camelCase")]
    CodeOp {
        req_id: String,
        op: String,
        #[serde(default)]
        input: String,
    },
    /// Lo anterior a `before` en la conversación que se mira (sin `before`, lo último);
    /// vuelve [`ToPhone::ChatPage`] ([`feature::CHAT_PATCH`]). Hasta [`MAX_CHAT_PAGE`].
    #[serde(rename_all = "camelCase")]
    ChatHistory {
        agent_id: String,
        req_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<EntryKey>,
        #[serde(default)]
        limit: u32,
    },
}

/// Del escritorio al celular.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToPhone {
    /// Entrada sobre la pantalla del celular.
    Input { event: InputEvent },
    /// Dónde está el puntero del PC sobre el cuadro que se le muestra al celular (0..1; fuera del cuadro: visible = false).
    /// A ~60 Hz como mucho, solo a quien anunció [`feature::SCREEN_CURSOR`] y mientras mira la pantalla.
    Cursor { x: f32, y: f32, visible: bool },
    /// El cursor del PC entra o sale de la pantalla del celular, sin compartirla
    /// ([`feature::CURSOR_IN`]). Distinto de [`ToPhone::Cursor`], que dibuja el
    /// puntero sobre el video ya compartido: este no lleva video detrás.
    CursorIn { action: CursorAction },
    #[serde(rename_all = "camelCase")]
    Welcome {
        desktop_name: String,
        /// Lo que este PC sabe hacer (ver [`feature`]). Un PC viejo no manda nada.
        #[serde(default)]
        features: Vec<String>,
    },
    /// El token era bueno; falta que alguien acepte en el PC.
    AwaitingApproval,
    Rejected { reason: String },
    /// Foto completa: reemplaza la anterior.
    Agents { agents: Vec<AgentCard> },
    /// Algo que se copió en el PC.
    Clip { item: ClipItem },
    /// Estado completo de medios y grabación: reemplaza el anterior.
    Pc { pc: PcState },
    /// Los últimos textos del historial del PC, fijados primero. Vacío si el
    /// portapapeles compartido está apagado.
    ClipHistory { items: Vec<ClipItem> },
    /// Controlar la música del celular desde la pill del PC.
    MediaCommand { command: PcCommand },
    /// Imágenes del historial del celular que el PC no tiene y quiere.
    ClipNeed { ids: Vec<String> },
    /// Ítems borrados en el PC: el celular los borra y lo recuerda.
    ClipDeleted { ids: Vec<String> },
    /// Contestar una notificación del celular desde el PC.
    NoticeReply { key: String, text: String },
    /// Descartarla desde el PC.
    NoticeDismiss { key: String },
    /// Contestar o colgar la llamada del celular.
    CallAction { action: CallAction },
    /// Lo que escribió el agente que se mira, por partes: lo del usuario, la
    /// respuesta en Markdown y las herramientas, con imágenes. Reemplaza a
    /// [`ToPhone::AgentOutput`] con los celulares que tienen [`feature::AGENTS`].
    #[serde(rename_all = "camelCase")]
    AgentEntries {
        agent_id: String,
        entries: Vec<AgentEntry>,
        #[serde(default)]
        reset: bool,
    },
    /// Lo que escribió el agente que se mira: líneas nuevas, o todas si `reset`.
    #[serde(rename_all = "camelCase")]
    AgentOutput {
        agent_id: String,
        lines: Vec<String>,
        #[serde(default)]
        reset: bool,
    },
    /// Hacer sonar el celular para encontrarlo; `false`: que se calle ([`feature::FIND`]).
    Ring { on: bool },
    /// Abrir este enlace en el navegador del celular ([`feature::LINKS`]).
    OpenUrl { url: String },
    /// Lo que sabe hacer el PC cambió (se prendió o apagó algo en sus ajustes):
    /// reemplaza lo del [`ToPhone::Welcome`] ([`feature::ACCESS`]).
    Features { features: Vec<String> },
    /// La respuesta a [`ToDesktop::RequestAccess`]. Si se aceptó, antes llega
    /// [`ToPhone::Features`] con lo nuevo ([`feature::ACCESS`]).
    AccessAnswer { features: Vec<String>, granted: bool },
    /// Sacar una foto con la cámara del celular y mandarla con
    /// [`ToDesktop::Photo`] ([`feature::PHOTO`]). Si se cancela, no vuelve nada.
    TakePhoto,
    /// Pedirle al celular que deje controlarlo ([`feature::CONTROL_REQUEST`]). El usuario del
    /// celular decide; si acepta, el celular vuelve a anunciar [`feature::SCREEN_CONTROL`].
    RequestControl,
    /// Pedirle al celular que muestre su pantalla en este PC ([`feature::SCREEN_REQUEST`]).
    /// Con `open` (la clave de una notificación que el celular mandó), además abre la
    /// app de esa notificación en cuanto el usuario acepta compartir.
    ShareScreen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open: Option<String>,
    },
    /// Pedirle al celular su cámara y/o su micrófono ([`feature::CAMERA`] y
    /// [`feature::MIC`]): `open` en `true` pide prenderlos y en `false` pide parar
    /// (el celular no vuelve a abrirlos hasta otro pedido con `open`). `camera` y
    /// `mic` dicen qué se pide. El usuario del celular acepta en cada sesión
    /// (Android no deja prender salida cámara/micrófono escondido) y el celular
    /// decide antes de mostrar el aviso.
    #[serde(rename_all = "camelCase")]
    ShareCamera {
        open: bool,
        camera: bool,
        mic: bool,
    },
    /// Respuesta a [`ToDesktop::FetchImage`]. Sin `data`: ya no existe.
    Image {
        id: String,
        mime: String,
        #[serde(default, with = "b64_opt", skip_serializing_if = "Option::is_none")]
        data: Option<Vec<u8>>,
    },
    /// Respuesta a [`ToDesktop::ListProjects`] ([`feature::PROJECTS`]).
    Projects {
        projects: Vec<ProjectInfo>,
        /// Los agentes con que se puede crear un chat (`claude` primero).
        #[serde(default)]
        agents: Vec<Choice>,
        /// Los modelos de Claude (id vacío: el predeterminado).
        #[serde(default)]
        models: Vec<Choice>,
        #[serde(default)]
        efforts: Vec<Choice>,
        /// Los modos de permisos de Claude.
        #[serde(default)]
        modes: Vec<Choice>,
        /// Se puede pedir `bypassPermissions` desde el celular.
        #[serde(default)]
        bypass: bool,
    },
    /// Respuesta a [`ToDesktop::NewChat`]. `chat_key` es [`AgentCard::chat_key`] de la
    /// tarjeta que aparece cuando el agente abre su sesión.
    #[serde(rename_all = "camelCase")]
    ChatCreated {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_key: Option<String>,
    },
    /// Respuesta a [`ToDesktop::ListChanges`].
    #[serde(rename_all = "camelCase")]
    Changes {
        agent_id: String,
        /// El nombre de la carpeta raíz del proyecto.
        #[serde(default)]
        root_name: String,
        #[serde(default)]
        branch: Option<String>,
        files: Vec<ChangedFile>,
    },
    /// Respuesta a [`ToDesktop::FetchFile`]. Con `ok`, el archivo llega después por su
    /// corriente con [`FileHeader::id`] igual a `req_id`.
    #[serde(rename_all = "camelCase")]
    FetchResult {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        name: String,
        #[serde(default)]
        mime: String,
    },
    /// Un agente terminó un turno y dejó un archivo nuevo que se reconoce como
    /// artefacto (APK, video, imagen, zip, pdf o algo en `build/outputs`). Se baja con
    /// [`ToDesktop::FetchFile`] ([`feature::PROJECT_FILES`]).
    #[serde(rename_all = "camelCase")]
    ArtifactReady { agent_id: String, rel_path: String, size: u64, mime: String },
    /// Respuesta a [`ToDesktop::SearchFiles`]: lo que calzó, lo más parecido primero
    /// (hasta [`MAX_FILE_MATCHES`]). Cada ruta ya quedó ofrecida y se baja con
    /// [`ToDesktop::FetchFile`]. `truncated`: hay más, pero se cortó por los topes.
    #[serde(rename_all = "camelCase")]
    FileMatches {
        agent_id: String,
        req_id: String,
        #[serde(default)]
        files: Vec<FileMatch>,
        #[serde(default)]
        truncated: bool,
    },
    /// Lo que pidió el celular sobre un agente no se pudo hacer (el modo no está
    /// permitido, la conversación ya no está…).
    #[serde(rename_all = "camelCase")]
    CodeError {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        reason: String,
    },
    /// La respuesta a un archivo que el celular ofreció, como [`ToDesktop::FileAnswer`]
    /// ([`feature::FILE_OFFER`]).
    #[serde(rename_all = "camelCase")]
    FileAnswer {
        id: String,
        accept: bool,
        #[serde(default)]
        too_large: bool,
        /// Cuántos bytes ya tiene quien recibe: el contenido parte ahí
        /// ([`feature::FILE_RESUME`]). 0, desde el principio.
        #[serde(default, skip_serializing_if = "is_zero")]
        offset: u64,
    },
    /// Respuesta a [`ToDesktop::ListActions`] ([`feature::ACTIONS`]).
    #[serde(rename_all = "camelCase")]
    Actions {
        req_id: String,
        #[serde(default)]
        actions: Vec<ActionInfo>,
    },
    /// Respuesta a [`ToDesktop::ListCommands`] ([`feature::COMMANDS`]): sin repetidos, hasta
    /// [`MAX_COMMANDS`].
    #[serde(rename_all = "camelCase")]
    Commands {
        req_id: String,
        #[serde(default)]
        commands: Vec<SlashCommand>,
    },
    /// Respuesta a [`ToDesktop::RunAction`] ([`feature::ACTIONS`]).
    /// Con `ok`, `result` trae el JSON devuelto como texto; si no, `code` y `message`
    /// explican por qué falló.
    #[serde(rename_all = "camelCase")]
    ActionResult {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Respuesta a [`ToDesktop::CodeOp`] ([`feature::CODE_OPS`]). Con `ok`, `result` es JSON
    /// como texto (hasta [`MAX_CODE_RESULT`]; lo más grande se pide por páginas). Sin `ok`,
    /// `code` es estable (`not_allowed`, `closed`…) y `message` ya viene en el idioma del PC.
    #[serde(rename_all = "camelCase")]
    CodeReply {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Algo de Atic Code cambió en el PC sin que el celular lo pidiera
    /// ([`feature::CODE_OPS`]). `payload` es JSON como texto; un `topic` desconocido se ignora.
    CodePush { topic: String, payload: String },
    /// Lo que cambió en la conversación que se mira ([`feature::CHAT_PATCH`]).
    ChatPatch { patch: ChatPatch },
    /// Respuesta a [`ToDesktop::ChatHistory`]: lo más viejo primero ([`feature::CHAT_PATCH`]).
    #[serde(rename_all = "camelCase")]
    ChatPage {
        agent_id: String,
        req_id: String,
        /// El de [`ChatPatch::epoch`]: con otro, la página ya no calza y se bota.
        epoch: String,
        #[serde(default)]
        entries: Vec<KeyedEntry>,
        /// Queda más por pedir antes de lo que viene aquí.
        #[serde(default)]
        older: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// Bytes como base64 dentro del JSON (un arreglo de números pesaría 3–4 veces más).
mod b64 {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

mod b64_opt {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_some(&STANDARD.encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let text = Option::<String>::deserialize(d)?;
        text.map(|t| STANDARD.decode(t).map_err(serde::de::Error::custom)).transpose()
    }
}

pub async fn write_frame<W, T>(w: &mut W, msg: &T) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).context("mensaje demasiado grande")?;
    if len > MAX_FRAME {
        bail!("mensaje de {len} bytes supera el tope");
    }
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

/// Lee mensajes en una tarea propia y los entrega por un canal.
///
/// [`read_frame`] no se puede cancelar a medias: si se descarta cuando ya leyó
/// el largo (o parte del cuerpo), esos bytes se pierden y la lectura siguiente
/// arranca en medio de otro mensaje. Dentro de un `select!` eso pasa cada vez
/// que otra rama gana mientras llega algo grande (una imagen). El canal sí se
/// puede cancelar sin perder nada.
pub fn spawn_reader<R, T>(mut reader: R) -> (tokio::sync::mpsc::Receiver<Result<Option<T>>>, ReaderTask)
where
    R: AsyncRead + Unpin + Send + 'static,
    T: for<'de> Deserialize<'de> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(async move {
        loop {
            let frame = read_frame::<_, T>(&mut reader).await;
            let last = !matches!(frame, Ok(Some(_)));
            if tx.send(frame).await.is_err() || last {
                return;
            }
        }
    });
    (rx, ReaderTask(task))
}

/// La tarea de [`spawn_reader`]; se corta al soltarla.
pub struct ReaderTask(tokio::task::JoinHandle<()>);

impl Drop for ReaderTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `None` si el otro lado cerró la corriente limpio entre mensajes.
pub async fn read_frame<R, T>(r: &mut R) -> Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    read_frame_max(r, MAX_FRAME).await
}

/// Tope del saludo (`Hello`/`Pair`): se lee antes de saber quién es el otro,
/// así que un desconocido no alcanza a hacer reservar los 8 MB de un mensaje.
pub const MAX_GREETING: u32 = 16 * 1024;

/// Como [`read_frame`], con un tope propio para el largo.
pub async fn read_frame_max<R, T>(r: &mut R, max: u32) -> Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len);
    if len > max {
        bail!("mensaje de {len} bytes supera el tope");
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn un_mensaje_va_y_vuelve_igual() {
        let msg = ToDesktop::Decide {
            agent_id: "a".into(),
            permission_id: "p".into(),
            decision: Decision::AllowAlways,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        let back: Option<ToDesktop> = read_frame(&mut buf.as_slice()).await.unwrap();
        assert_eq!(back, Some(msg));
    }

    #[tokio::test]
    async fn entrada_a_la_pantalla_del_celular() {
        let events = vec![
            InputEvent::PointerTo { x: 0.25, y: 0.75 },
            InputEvent::Button { button: MouseButton::Left, down: true },
            InputEvent::Button { button: MouseButton::Left, down: false },
            InputEvent::Scroll { dx: -2., dy: 12. },
            InputEvent::Text { text: "Hola ñ 👋".into() },
            InputEvent::Key { key: PcKey::Home },
            InputEvent::Key { key: PcKey::Recents },
            InputEvent::Key { key: PcKey::Delete },
        ];
        for event in events {
            let msg = ToPhone::Input { event };
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let msg = ToDesktop::Features { features: vec![feature::SCREEN_CONTROL.into()] };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        assert!(!InputEvent::Text { text: String::new() }.valid());
        assert!(InputEvent::Text { text: "á".repeat(MAX_INPUT_TEXT / 2) }.valid());
        assert!(!InputEvent::Text { text: "á".repeat(MAX_INPUT_TEXT / 2 + 1) }.valid());
    }

    #[tokio::test]
    async fn los_combos_van_y_vuelven() {
        // El JSON que ve Kotlin: el combo, sus modificadores y su tecla.
        let json = serde_json::to_string(&InputEvent::Combo { mods: vec![KeyModifier::Primary], key: ComboKey::Char { ch: "c".into() } }).unwrap();
        assert_eq!(json, r#"{"kind":"combo","mods":["primary"],"key":{"kind":"char","ch":"c"}}"#);
        let events = vec![
            InputEvent::Combo { mods: vec![KeyModifier::Primary], key: ComboKey::Char { ch: "c".into() } },
            InputEvent::Combo { mods: vec![KeyModifier::Ctrl, KeyModifier::Shift], key: ComboKey::Named { key: PcKey::Tab } },
            InputEvent::Combo { mods: vec![KeyModifier::Meta], key: ComboKey::Char { ch: "ñ".into() } },
        ];
        for event in events {
            assert!(event.valid());
            let msg = ToDesktop::Input { event };
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        assert!(feature::all().iter().any(|f| f == feature::KEY_COMBOS));
        // Sin modificadores, con más de la cuenta o sin una tecla que valga, no sale.
        assert!(!InputEvent::Combo { mods: vec![], key: ComboKey::Char { ch: "c".into() } }.valid());
        assert!(!InputEvent::Combo { mods: vec![KeyModifier::Ctrl; MAX_COMBO_MODS + 1], key: ComboKey::Named { key: PcKey::Enter } }.valid());
        assert!(!InputEvent::Combo { mods: vec![KeyModifier::Ctrl], key: ComboKey::Char { ch: String::new() } }.valid());
        assert!(!InputEvent::Combo { mods: vec![KeyModifier::Ctrl], key: ComboKey::Char { ch: "ab".into() } }.valid());
        assert!(!InputEvent::Combo { mods: vec![KeyModifier::Ctrl], key: ComboKey::Char { ch: "\n".into() } }.valid());
        assert!(InputEvent::Combo { mods: vec![KeyModifier::Primary], key: ComboKey::Named { key: PcKey::Enter } }.valid());
    }

    #[tokio::test]
    async fn el_toque_y_el_puntero_van_y_vuelven() {
        // El JSON que ve Kotlin: el dedo, su fase y su presión.
        let touch = InputEvent::Touch { id: 2, phase: TouchPhase::Move, x: 0.5, y: 0.25, pressure: 0.75 };
        let json = serde_json::to_string(&touch).unwrap();
        assert_eq!(json, r#"{"kind":"touch","id":2,"phase":"move","x":0.5,"y":0.25,"pressure":0.75}"#);
        for phase in [TouchPhase::Down, TouchPhase::Move, TouchPhase::Up, TouchPhase::Cancel] {
            let event = InputEvent::Touch { id: 2, phase, x: 0.5, y: 0.25, pressure: 0.75 };
            assert!(event.valid(), "{event:?}");
            let msg = ToDesktop::Input { event };
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        for msg in [
            ToPhone::Cursor { x: 0.5, y: 0.25, visible: true },
            ToPhone::Cursor { x: 0.0, y: 1.0, visible: false },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let cursor: ToPhone = serde_json::from_str(r#"{"type":"cursor","x":0.5,"y":0.25,"visible":true}"#).unwrap();
        assert_eq!(cursor, ToPhone::Cursor { x: 0.5, y: 0.25, visible: true });
        assert!(feature::all().iter().any(|f| f == feature::TOUCH));
        assert!(feature::all().iter().any(|f| f == feature::SCREEN_CURSOR));
        // Una variante que este lado no conoce se rechaza al leer, como siempre:
        // por eso cada mensaje nuevo sale solo a quien anunció su función.
        assert!(serde_json::from_str::<ToPhone>(r#"{"type":"cursorX","x":0.5,"y":0.25,"visible":true}"#).is_err());
        assert!(serde_json::from_str::<ToDesktop>(r#"{"type":"input","event":{"kind":"touchX","id":0,"phase":"down","x":0.5,"y":0.5,"pressure":1}}"#).is_err());
    }

    #[test]
    fn el_toque_vale_solo_en_el_cuadro() {
        let toque = |id, x, y, pressure| InputEvent::Touch { id, phase: TouchPhase::Down, x, y, pressure };
        // Los bordes y el dedo más alto que vale; el margen chico también.
        assert!(toque(0, 0.0, 0.0, 0.0).valid());
        assert!(toque(9, 1.0, 1.0, 1.0).valid());
        assert!(toque(0, -0.001, 1.001, 0.5).valid());
        // Fuera del margen, sin número, con el dedo de más o presión fuera de rango.
        assert!(!toque(0, -0.002, 0.5, 0.5).valid());
        assert!(!toque(0, 0.5, 1.002, 0.5).valid());
        assert!(!toque(0, f32::NAN, 0.5, 0.5).valid());
        assert!(!toque(0, 0.5, f32::INFINITY, 0.5).valid());
        assert!(!toque(0, 0.5, 0.5, f32::NAN).valid());
        assert!(!toque(0, 0.5, 0.5, f32::NEG_INFINITY).valid());
        assert!(!toque(10, 0.5, 0.5, 0.5).valid());
        assert!(!toque(0, 0.5, 0.5, -0.1).valid());
        assert!(!toque(0, 0.5, 0.5, 1.1).valid());
    }

    #[test]
    fn solo_se_abren_enlaces_web() {
        assert!(is_web_url("https://atic.app/precios?x=1#y"));
        assert!(is_web_url("HTTP://192.168.1.4:8080"));
        for url in [
            "",
            "https://",
            "http:///etc/passwd",
            "file:///C:/Windows",
            "javascript:alert(1)",
            "intent://scan/#Intent;scheme=zxing;end",
            "https://a.com/ con espacio",
            "https://a.com/\u{202E}gpj",
            "www.atic.app",
        ] {
            assert!(!is_web_url(url), "{url}");
        }
        assert!(!is_web_url(&format!("https://a.com/{}", "a".repeat(MAX_URL_BYTES))));
    }

    #[tokio::test]
    async fn la_foto_y_el_enlace_van_y_vuelven() {
        for msg in [ToDesktop::OpenUrl { url: "https://atic.app".into() }, ToDesktop::Photo { mime: "image/jpeg".into(), data: vec![1, 2, 3] }] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        for msg in [
            ToPhone::TakePhoto,
            ToPhone::ShareScreen { open: None },
            ToPhone::ShareScreen { open: Some("0|com.whatsapp|1".into()) },
            ToPhone::OpenUrl { url: "https://atic.app".into() },
            ToPhone::Features { features: vec!["control".into()] },
            ToPhone::AccessAnswer { features: vec!["control".into()], granted: false },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
    }

    #[test]
    fn pedir_la_pantalla_sin_clave_y_con_ella() {
        let bare: ToPhone = serde_json::from_str(r#"{"type":"shareScreen"}"#).unwrap();
        assert_eq!(bare, ToPhone::ShareScreen { open: None });
        assert_eq!(serde_json::to_string(&bare).unwrap(), r#"{"type":"shareScreen"}"#);
        let with_key: ToPhone = serde_json::from_str(r#"{"type":"shareScreen","open":"k"}"#).unwrap();
        assert_eq!(with_key, ToPhone::ShareScreen { open: Some("k".into()) });
        assert!(feature::all().iter().any(|f| f == feature::SCREEN_REQUEST));
    }

    #[tokio::test]
    async fn cerrar_entre_mensajes_no_es_error() {
        let back: Option<ToPhone> = read_frame(&mut [].as_slice()).await.unwrap();
        assert_eq!(back, None);
    }

    #[tokio::test]
    async fn un_largo_absurdo_se_rechaza_sin_reservar_memoria() {
        let bytes = u32::MAX.to_be_bytes();
        let back: Result<Option<ToPhone>> = read_frame(&mut bytes.as_slice()).await;
        assert!(back.is_err());
    }

    #[test]
    fn la_instalacion_viaja_en_el_saludo_y_es_opcional() {
        let pair: ToDesktop =
            serde_json::from_str(r#"{"type":"pair","token":"t","deviceName":"S24","installId":"abc"}"#).unwrap();
        assert!(matches!(pair, ToDesktop::Pair { install_id: Some(ref id), .. } if id == "abc"));
        // Un celular viejo no lo manda; y sin él no se escribe (un PC viejo no lo extraña).
        let old: ToDesktop = serde_json::from_str(r#"{"type":"hello","deviceName":"S24"}"#).unwrap();
        assert!(matches!(old, ToDesktop::Hello { install_id: None, .. }));
        assert!(!serde_json::to_string(&old).unwrap().contains("installId"));
    }

    #[test]
    fn un_pc_viejo_entiende_el_saludo_nuevo_y_al_reves() {
        // El PC de antes ignora las funciones que anuncia el celular...
        let hello: ToDesktop =
            serde_json::from_str(r#"{"type":"hello","deviceName":"S24","features":["files"]}"#).unwrap();
        assert_eq!(hello, ToDesktop::Hello { device_name: "S24".into(), features: vec!["files".into()], install_id: None });
        // ...y un saludo sin funciones es un PC que no sabe ninguna.
        let welcome: ToPhone = serde_json::from_str(r#"{"type":"welcome","desktopName":"PC"}"#).unwrap();
        assert_eq!(welcome, ToPhone::Welcome { desktop_name: "PC".into(), features: vec![] });
    }

    #[test]
    fn el_nombre_de_un_archivo_no_sale_de_su_carpeta() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("C:\\Users\\x\\foto.png"), "foto.png");
        assert_eq!(safe_file_name(".."), "archivo");
        assert_eq!(safe_file_name("informe: final?.pdf"), "informe final.pdf");
        assert_eq!(safe_file_name("foto\u{202E}gpj.exe"), "fotogpj.exe");
        assert_eq!(safe_file_name("NUL.txt"), "_NUL.txt");
        assert_eq!(safe_file_name("com3"), "_com3");
        assert_eq!(safe_file_name("COMET.txt"), "COMET.txt");
        assert_eq!(safe_file_name("nota. "), "nota");
    }

    #[tokio::test]
    async fn un_saludo_grande_se_rechaza() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &ToDesktop::Hello { device_name: "x".repeat(MAX_GREETING as usize), features: vec![], install_id: None }).await.unwrap();
        let back: Result<Option<ToDesktop>> = read_frame_max(&mut buf.as_slice(), MAX_GREETING).await;
        assert!(back.is_err());
    }

    #[test]
    fn una_tarjeta_y_una_parte_de_antes_se_leen_igual() {
        // Lo que manda un PC viejo: sin modo, esfuerzo, clave ni proyecto.
        let card: AgentCard = serde_json::from_str(
            r#"{"id":"a","backendId":"claude","backendName":"Claude","project":"atic","status":"idle","activity":null,"preview":null,"permission":null}"#,
        )
        .unwrap();
        assert_eq!((card.permission_mode, card.chat_key, card.project_id), (None, None, None));
        // Sin herramienta estructurada, y lo nuevo no sale si no hay nada.
        let entry: AgentEntry = serde_json::from_str(r#"{"kind":"tool","text":"Editando main.rs"}"#).unwrap();
        assert_eq!(entry.tool, None);
        assert_eq!(serde_json::to_string(&entry).unwrap(), r#"{"kind":"tool","text":"Editando main.rs"}"#);
    }

    #[tokio::test]
    async fn los_mensajes_de_proyectos_van_y_vuelven() {
        let to_desktop = [
            ToDesktop::ListProjects,
            ToDesktop::NewChat {
                req_id: "r1".into(),
                project_id: "7".into(),
                agent: None,
                model: Some("opus".into()),
                text: "hola".into(),
                images: vec![],
            },
            ToDesktop::SetModel { agent_id: "a".into(), model: String::new(), effort: Some("high".into()) },
            ToDesktop::SetMode { agent_id: "a".into(), mode: "plan".into() },
            ToDesktop::ListChanges { agent_id: "a".into() },
            ToDesktop::FetchFile { agent_id: "a".into(), rel_path: "app/build/outputs/apk/app.apk".into(), req_id: "r2".into() },
            ToDesktop::SearchFiles { agent_id: "a".into(), query: ".apk debug".into(), req_id: "r3".into() },
        ];
        for msg in to_desktop {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let file = ChangedFile {
            rel_path: "src/main.rs".into(),
            status: "M".into(),
            added: 3,
            removed: 1,
            size: 120,
            mime: "text/plain".into(),
            binary: false,
            ignored: false,
            blocked: false,
        };
        let to_phone = [
            ToPhone::Projects {
                projects: vec![ProjectInfo {
                    id: "7".into(),
                    name: "atic".into(),
                    root: "C:/repos/atic".into(),
                    branch: Some("dev".into()),
                    sessions: vec![ProjectSession {
                        id: "s".into(),
                        title: "Arreglar".into(),
                        updated_ms: Some(1),
                        branch: None,
                        open: true,
                        busy: false,
                        unread: true,
                        agent: Some("claude".into()),
                    }],
                }],
                agents: vec![Choice { id: "claude".into(), name: "Claude".into() }],
                models: vec![],
                efforts: vec![],
                modes: vec![],
                bypass: false,
            },
            ToPhone::ChatCreated { req_id: "r1".into(), ok: true, reason: None, chat_key: Some("c1".into()) },
            ToPhone::Changes { agent_id: "a".into(), root_name: "atic".into(), branch: None, files: vec![file] },
            ToPhone::FetchResult { req_id: "r2".into(), ok: false, reason: Some("no".into()), size: 0, name: String::new(), mime: String::new() },
            ToPhone::ArtifactReady { agent_id: "a".into(), rel_path: "app.apk".into(), size: 9, mime: "application/vnd.android.package-archive".into() },
            ToPhone::FileMatches {
                req_id: "r3".into(),
                agent_id: "a".into(),
                files: vec![FileMatch { rel_path: "app/build/outputs/apk/app-debug.apk".into(), size: 9, mime: "application/vnd.android.package-archive".into(), modified_ms: 7 }],
                truncated: true,
            },
            ToPhone::CodeError { agent_id: Some("a".into()), reason: "no".into() },
        ];
        for msg in to_phone {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
    }

    #[test]
    fn buscar_archivos_va_y_vuelve_y_lo_viejo_se_lee() {
        // Lo nuevo sale con sus nombres de siempre…
        let json = serde_json::to_string(&ToDesktop::SearchFiles { agent_id: "a".into(), query: ".apk".into(), req_id: "r".into() }).unwrap();
        assert_eq!(json, r#"{"type":"searchFiles","agentId":"a","query":".apk","reqId":"r"}"#);
        let back: ToDesktop = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ToDesktop::SearchFiles { agent_id: "a".into(), query: ".apk".into(), req_id: "r".into() });
        // …y lo que manda un PC viejo (o sin nada que mostrar) se lee igual.
        let bare: ToPhone = serde_json::from_str(r#"{"type":"fileMatches","agentId":"a","reqId":"r"}"#).unwrap();
        assert_eq!(bare, ToPhone::FileMatches { agent_id: "a".into(), req_id: "r".into(), files: vec![], truncated: false });
        assert!(feature::all().iter().any(|f| f == feature::PROJECT_SEARCH));
    }

    #[test]
    fn el_encabezado_de_un_archivo_lo_entiende_un_equipo_viejo() {
        let header = FileHeader { id: "f".into(), name: "a.txt".into(), mime: "text/plain".into(), size: 3, kind: FileKind::File, meta: None, offer: false, key: None };
        // Sin ofrecer, sale igual que antes: un equipo viejo no ve nada nuevo...
        assert_eq!(serde_json::to_string(&header).unwrap(), r#"{"id":"f","name":"a.txt","mime":"text/plain","size":3,"kind":"file","meta":null}"#);
        // ...y lo que manda uno viejo se lee sin ofrecimiento.
        let old: FileHeader = serde_json::from_str(r#"{"id":"f","name":"a.txt","mime":"text/plain","size":3}"#).unwrap();
        assert!(!old.offer);
        let offered: FileHeader = serde_json::from_str(&serde_json::to_string(&FileHeader { offer: true, ..header }).unwrap()).unwrap();
        assert!(offered.offer);
    }

    #[tokio::test]
    async fn la_respuesta_a_un_archivo_y_el_resultado_de_un_enlace_van_y_vuelven() {
        for msg in [
            ToDesktop::FileAnswer { id: "f".into(), accept: false, too_large: true, offset: 0 },
            ToDesktop::UrlResult { url: "https://atic.app".into(), opened: true },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let msg = ToPhone::FileAnswer { id: "f".into(), accept: true, too_large: false, offset: 0 };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        // Sin `tooLarge` es un rechazo (o un sí) común.
        let bare: ToDesktop = serde_json::from_str(r#"{"type":"fileAnswer","id":"f","accept":false}"#).unwrap();
        assert_eq!(bare, ToDesktop::FileAnswer { id: "f".into(), accept: false, too_large: false, offset: 0 });
        assert!(feature::all().iter().any(|f| f == feature::FILE_OFFER));
        assert!(feature::all().iter().any(|f| f == feature::LINK_RESULT));
    }

    #[test]
    fn el_detalle_de_una_herramienta_se_corta_en_su_tope() {
        let mut tool = ToolCall {
            id: "t".into(),
            verb: "Bash".into(),
            target: "cargo test".into(),
            status: ToolStatus::Done,
            detail: Some("á".repeat(MAX_TOOL_DETAIL)),
            diff: Some("+ok".into()),
            truncated: false,
        };
        tool.cap();
        assert!(tool.truncated);
        assert!(tool.detail.as_ref().unwrap().len() <= MAX_TOOL_DETAIL + '…'.len_utf8());
        assert_eq!(tool.diff.as_deref(), Some("+ok"));
        let mut small = ToolCall { detail: Some("ok".into()), truncated: false, ..tool.clone() };
        small.diff = None;
        small.cap();
        assert!(!small.truncated);
    }

    #[tokio::test]
    async fn el_pedido_de_camara_y_el_estado_van_y_vuelven() {
        for msg in [
            ToPhone::ShareCamera { open: true, camera: true, mic: true },
            ToPhone::ShareCamera { open: true, camera: false, mic: true },
            ToPhone::ShareCamera { open: false, camera: false, mic: false },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let json = serde_json::to_string(&ToPhone::ShareCamera { open: true, camera: true, mic: false }).unwrap();
        assert_eq!(json, r#"{"type":"shareCamera","open":true,"camera":true,"mic":false}"#);

        let state = CameraStateInfo {
            status: CameraStatus::Live,
            lenses: vec![Lens::Front, Lens::Back],
            lens: Some(Lens::Back),
            torch_available: true,
            torch_on: true,
            zoom_min: 1.0,
            zoom_max: 10.0,
            zoom: 2.5,
            resolutions: vec![CameraResolution { height: 720, fps: 30 }, CameraResolution { height: 1080, fps: 30 }],
            resolution: Some(CameraResolution { height: 720, fps: 30 }),
            mic_active: true,
            mic_muted: true,
        };
        assert!(state.valid());
        let msg = ToDesktop::CameraState { state: state.clone() };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains(r#""status":"live""#), "{json}");
        assert!(json.contains(r#""zoomMin":1.0"#), "{json}");
        assert!(json.contains(r#""micMuted":true"#), "{json}");

        // Lo que manda un celular que no sabe nada: sin campos, y se lee igual.
        let bare: CameraStateInfo = serde_json::from_str("{}").unwrap();
        assert_eq!(bare, CameraStateInfo::default());
        assert!(bare.valid());
        let bare_msg: ToDesktop = serde_json::from_str(r#"{"type":"cameraState","state":{}}"#).unwrap();
        assert_eq!(bare_msg, ToDesktop::CameraState { state: CameraStateInfo::default() });

        // Fuera de rango no vale: zoom infinito o fuera de su rango, listas largas o fps imposible.
        assert!(!CameraStateInfo { zoom: f32::INFINITY, ..state.clone() }.valid());
        assert!(!CameraStateInfo { zoom: 11.0, ..state.clone() }.valid());
        assert!(!CameraStateInfo { lenses: vec![Lens::Front; MAX_CAMERA_LENSES + 1], ..state.clone() }.valid());
        assert!(!CameraStateInfo { resolutions: vec![CameraResolution { height: 720, fps: 0 }], resolution: None, ..state }.valid());

        // Van apagadas por defecto: no salen en `all` y el celular las anuncia solo prendidas.
        assert!(!feature::all().iter().any(|f| f == feature::CAMERA || f == feature::MIC));
    }

    #[tokio::test]
    async fn el_cursor_que_cruza_va_y_vuelve_con_su_json() {
        // El JSON que ve el otro lado: entrar, salir, el tamaño girado y el porqué.
        let enter = ToPhone::CursorIn { action: CursorAction::Enter { x: 0.25, y: 0.75 } };
        assert_eq!(serde_json::to_string(&enter).unwrap(), r#"{"type":"cursorIn","action":{"kind":"enter","x":0.25,"y":0.75}}"#);
        let leave = ToPhone::CursorIn { action: CursorAction::Leave };
        assert_eq!(serde_json::to_string(&leave).unwrap(), r#"{"type":"cursorIn","action":{"kind":"leave"}}"#);
        for msg in [enter, leave] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        // El puntero sobre el video compartido sigue siendo el mensaje de antes.
        let cursor: ToPhone = serde_json::from_str(r#"{"type":"cursor","x":0.5,"y":0.25,"visible":true}"#).unwrap();
        assert_eq!(cursor, ToPhone::Cursor { x: 0.5, y: 0.25, visible: true });

        let display = ToDesktop::PhoneDisplay { width: 1080, height: 2400 };
        assert_eq!(serde_json::to_string(&display).unwrap(), r#"{"type":"phoneDisplay","width":1080,"height":2400}"#);
        let mut buf = Vec::new();
        write_frame(&mut buf, &display).await.unwrap();
        assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(display));

        for (reason, json) in [
            (CursorLeft::Local, r#"{"type":"cursorLeft","reason":"local"}"#),
            (CursorLeft::Locked, r#"{"type":"cursorLeft","reason":"locked"}"#),
            (CursorLeft::Denied, r#"{"type":"cursorLeft","reason":"denied"}"#),
            (CursorLeft::Other, r#"{"type":"cursorLeft","reason":"other"}"#),
        ] {
            let msg = ToDesktop::CursorLeft { reason };
            assert_eq!(serde_json::to_string(&msg).unwrap(), json);
            let back: ToDesktop = serde_json::from_str(json).unwrap();
            assert_eq!(back, msg);
        }
        // Un motivo nuevo se lee como `Other`, sin cortar la sesión.
        let future: ToDesktop = serde_json::from_str(r#"{"type":"cursorLeft","reason":"algoNuevo"}"#).unwrap();
        assert_eq!(future, ToDesktop::CursorLeft { reason: CursorLeft::Other });

        // Entrar vale en el cuadro (con su margen) y no fuera ni sin número.
        assert!(CursorAction::Enter { x: 0.0, y: 1.0 }.valid());
        assert!(CursorAction::Enter { x: -0.001, y: 1.001 }.valid());
        assert!(!CursorAction::Enter { x: -0.002, y: 0.5 }.valid());
        assert!(!CursorAction::Enter { x: f32::NAN, y: 0.5 }.valid());
        assert!(!CursorAction::Enter { x: 0.5, y: f32::INFINITY }.valid());
        assert!(CursorAction::Leave.valid());
        assert_eq!(en_el_cuadro_recortado(-0.001), 0.0);
        assert_eq!(en_el_cuadro_recortado(1.001), 1.0);
        // Tamaños sanos: los bordes valen, lo demás no.
        assert!(display_size_ok(64, 16384));
        assert!(!display_size_ok(63, 1080));
        assert!(!display_size_ok(1080, 16385));
        assert!(!display_size_ok(0, 0));

        // Apagada por defecto: no sale en `all`, como cámara y micrófono.
        assert_eq!(feature::CURSOR_IN, "cursor_in");
        assert!(!feature::all().iter().any(|f| f == feature::CURSOR_IN));
    }

    #[tokio::test]
    async fn las_acciones_van_y_vuelven_con_su_json() {
        let list = ToDesktop::ListActions { req_id: "r1".into() };
        assert_eq!(serde_json::to_string(&list).unwrap(), r#"{"type":"listActions","reqId":"r1"}"#);
        let run = ToDesktop::RunAction { req_id: "r2".into(), id: "tasks.add".into(), input: r#"{"text":"probar"}"#.into() };
        assert_eq!(serde_json::to_string(&run).unwrap(), r#"{"type":"runAction","reqId":"r2","id":"tasks.add","input":"{\"text\":\"probar\"}"}"#);
        for msg in [list, run] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        // Sin `input`, vale cadena vacía.
        let bare: ToDesktop = serde_json::from_str(r#"{"type":"runAction","reqId":"r3","id":"pomodoro.status"}"#).unwrap();
        assert_eq!(bare, ToDesktop::RunAction { req_id: "r3".into(), id: "pomodoro.status".into(), input: String::new() });

        let actions = ToPhone::Actions {
            req_id: "r1".into(),
            actions: vec![ActionInfo {
                id: "tasks.add".into(),
                title: "Agregar tarea".into(),
                description: "Crea una tarea nueva".into(),
                risk: "act".into(),
                available: true,
                reason: None,
                input: r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#.into(),
            }],
        };
        let ok = ToPhone::ActionResult {
            req_id: "r2".into(),
            ok: true,
            result: Some(r#"{"id":1}"#.into()),
            code: None,
            message: None,
        };
        let err = ToPhone::ActionResult {
            req_id: "r3".into(),
            ok: false,
            result: None,
            code: Some("bad_request".into()),
            message: Some("falta «text»".into()),
        };
        assert!(!serde_json::to_string(&ok).unwrap().contains("code"));
        assert!(!serde_json::to_string(&err).unwrap().contains("result"));
        for msg in [actions, ok, err] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        assert_eq!(feature::ACTIONS, "actions");
        assert!(feature::all().iter().any(|f| f == feature::ACTIONS));
    }

    #[tokio::test]
    async fn bajar_por_ruta_y_listar_comandos_van_y_vuelven() {
        let fetch = ToDesktop::FetchPath { agent_id: "a".into(), path: "/tmp/captura.png".into(), req_id: "r1".into() };
        assert_eq!(serde_json::to_string(&fetch).unwrap(), r#"{"type":"fetchPath","agentId":"a","path":"/tmp/captura.png","reqId":"r1"}"#);
        let list = ToDesktop::ListCommands { agent_id: "a".into(), req_id: "r2".into() };
        assert_eq!(serde_json::to_string(&list).unwrap(), r#"{"type":"listCommands","agentId":"a","reqId":"r2"}"#);
        let commands = ToPhone::Commands {
            req_id: "r2".into(),
            commands: vec![SlashCommand { name: "review".into(), description: "Revisa el diff".into() }],
        };
        assert_eq!(serde_json::to_string(&commands).unwrap(), r#"{"type":"commands","reqId":"r2","commands":[{"name":"review","description":"Revisa el diff"}]}"#);
        for msg in [fetch, list] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &msg).await.unwrap();
            assert_eq!(read_frame::<_, ToDesktop>(&mut buf.as_slice()).await.unwrap(), Some(msg));
        }
        let mut buf = Vec::new();
        write_frame(&mut buf, &commands).await.unwrap();
        assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(commands));
        // Sin descripción ni lista, vale vacío.
        let bare: ToPhone = serde_json::from_str(r#"{"type":"commands","reqId":"r3"}"#).unwrap();
        assert_eq!(bare, ToPhone::Commands { req_id: "r3".into(), commands: vec![] });
        let nameless: SlashCommand = serde_json::from_str(r#"{"name":"compact"}"#).unwrap();
        assert_eq!(nameless.description, "");
        // El PC anuncia lo suyo; el celular, lo que entiende.
        assert_eq!((feature::CHAT_FILES, feature::COMMANDS, feature::ENTRY_NOTICES), ("chat_files", "commands", "entry_notices"));
        assert!(feature::all().iter().any(|f| f == feature::COMMANDS));
        assert!(feature::all().iter().any(|f| f == feature::ENTRY_NOTICES));
        assert!(!feature::all().iter().any(|f| f == feature::CHAT_FILES));
    }

    #[test]
    fn los_comandos_salen_limpios_y_sin_repetir() {
        let command = |name: &str, description: &str| SlashCommand { name: name.into(), description: description.into() };
        let clean = clean_commands(vec![
            command("/review", " Revisa "),
            command("Review", "otro"),
            command("", "sin nombre"),
            command("  ", "en blanco"),
            command("compact", ""),
            command(&"x".repeat(300), &"á".repeat(400)),
        ]);
        let names: Vec<&str> = clean.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names[..2], ["review", "compact"]);
        assert_eq!(clean[0].description, "Revisa");
        assert_eq!(clean[2].name.len(), MAX_COMMAND_NAME);
        assert!(clean[2].description.len() <= MAX_COMMAND_DESCRIPTION);
        assert!(clean[2].description.chars().all(|c| c == 'á'));
        let many = (0..MAX_COMMANDS + 10).map(|i| command(&format!("c{i}"), "")).collect();
        assert_eq!(clean_commands(many).len(), MAX_COMMANDS);
    }

    #[tokio::test]
    async fn los_avisos_y_errores_del_agente_van_con_su_nombre() {
        let entry = |kind, text: &str| AgentEntry { kind, text: text.into(), images: vec![], tool: None };
        assert_eq!(serde_json::to_string(&entry(EntryKind::Notice, "Cambiado a Opus")).unwrap(), r#"{"kind":"notice","text":"Cambiado a Opus"}"#);
        assert_eq!(serde_json::to_string(&entry(EntryKind::Error, "Sin sesión")).unwrap(), r#"{"kind":"error","text":"Sin sesión"}"#);
        let msg = ToPhone::AgentEntries { agent_id: "a".into(), entries: vec![entry(EntryKind::Notice, "n"), entry(EntryKind::Error, "e")], reset: false };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        assert_eq!(read_frame::<_, ToPhone>(&mut buf.as_slice()).await.unwrap(), Some(msg));
    }

    #[test]
    fn lo_nuevo_de_archivos_y_parches_lo_entiende_un_equipo_viejo() {
        // Sin nada que seguir, la respuesta sale igual que antes; una vieja se lee desde 0.
        assert_eq!(
            serde_json::to_string(&ToPhone::FileAnswer { id: "f".into(), accept: true, too_large: false, offset: 0 }).unwrap(),
            r#"{"type":"fileAnswer","id":"f","accept":true,"tooLarge":false}"#
        );
        let old: ToDesktop = serde_json::from_str(r#"{"type":"fileAnswer","id":"f","accept":true}"#).unwrap();
        assert_eq!(old, ToDesktop::FileAnswer { id: "f".into(), accept: true, too_large: false, offset: 0 });
        assert!(file_key_ok("0a9f") && !file_key_ok("") && !file_key_ok("../a") && !file_key_ok("0A") && !file_key_ok(&"a".repeat(MAX_FILE_KEY + 1)));
        assert!(op_name_ok("chat.queue.remove") && !op_name_ok("") && !op_name_ok("git status") && !op_name_ok("a/b"));
        // Un parche con lo justo.
        let patch: ChatPatch = serde_json::from_str(r#"{"agentId":"a","epoch":"e","rev":2,"appends":[{"key":{"seq":7},"text":"más"}]}"#).unwrap();
        assert_eq!(patch.appends, vec![TextAppend { key: EntryKey { seq: 7, part: 0 }, text: "más".into() }]);
        assert!(!patch.reset && patch.queued.is_none());
        // Los adjuntos solo los anuncia el PC.
        assert!(!feature::all().iter().any(|f| f == feature::ATTACH_FILES));
    }

    #[test]
    fn el_json_usa_los_nombres_del_desktop() {
        let json = serde_json::to_string(&ToDesktop::Decide {
            agent_id: "a".into(),
            permission_id: "p".into(),
            decision: Decision::AllowAlways,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"decide","agentId":"a","permissionId":"p","decision":"allowAlways"}"#);
    }
}
