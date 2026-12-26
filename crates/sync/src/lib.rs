//! Canal entre Atic de escritorio y el celular.
//!
//! El escritorio publica la foto de sus agentes; el celular la muestra en la
//! isla y contesta permisos. Va sobre [iroh]: QUIC cifrado de punta a punta,
//! directo en la LAN y por relay cuando no hay camino directo. No hay cuentas:
//! cada lado se identifica por su clave pública y el pareo se hace con un
//! ticket de un solo uso (QR).
//!
//! - [`desktop::Desktop`] escucha, acepta solo equipos pareados y publica.
//! - [`phone::Phone`] se conecta, reconecta solo y manda decisiones.
//! - [`peer::Peers`] habla con otros celulares vinculados (texto y zumbidos).

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

pub mod audio;
mod congestion;
pub mod desktop;
pub mod files;
mod lock;
pub mod peer;
pub mod phone;
pub mod project;
pub mod proto;
pub mod ticket;
pub mod video;

pub use proto::{
    feature, is_web_url, prompt_images_ok, ActivityKind, AgentAction, AgentEntry, EntryImage, EntryKind, AgentActivity, AgentCard, AgentQuestion, AgentStatus, CallAction, CallState, ClipItem, ClipKind,
    Decision, FileHeader, FileKind, FileMatch, InputEvent, KeyModifier, ComboKey, MediaState, MouseButton, PcCommand, PcKey, PcState, PermissionAsk, PhoneNotice, QuestionOption, TouchPhase,
    RecordingState, MAX_CLIP_BYTES, MAX_FILE_BYTES, MAX_INPUT_TEXT, MAX_COMBO_MODS, MAX_HISTORY_ITEMS, MAX_HISTORY_ITEM_BYTES, MAX_IMAGE_BYTES,
    MAX_THUMB_BYTES, MAX_URL_BYTES, PromptImage, MAX_PROMPT_IMAGES, MAX_PROMPT_IMAGE_BYTES, ChangedFile, Choice, ProjectInfo,
    ProjectSession, ToolCall, ToolStatus, MAX_CHANGED_FILES, MAX_FILE_MATCHES, MAX_PROJECTS, MAX_PROJECT_SESSIONS, MAX_TOOL_DETAIL, MAX_TOOL_DIFF,
    CameraResolution, CameraStateInfo, CameraStatus, CursorAction, CursorLeft, Lens, MAX_CAMERA_LENSES, MAX_CAMERA_RESOLUTIONS,
    ActionInfo, MAX_ACTIONS, MAX_ACTION_ID, MAX_ACTION_INPUT_BYTES, MAX_ACTION_REQ_ID, MAX_ACTION_RESULT_BYTES,
    file_key_ok, op_feature, op_name_ok, ChatPatch, EntryKey, KeyedEntry, QueuedPrompt, TextAppend, MAX_CHAT_PAGE, MAX_CODE_INPUT, MAX_CODE_OP, MAX_CODE_REQ_ID,
    MAX_CODE_RESULT, MAX_FILE_KEY,
    clean_commands, SlashCommand, MAX_COMMANDS, MAX_COMMAND_DESCRIPTION, MAX_COMMAND_NAME, MAX_FETCH_PATH,
};

pub use files::SendRefused;

/// Clave nueva para un equipo. Quien la crea la guarda (llavero, archivo
/// privado de la app) y la pasa en cada arranque: es su identidad.
pub fn generate_secret_key() -> [u8; 32] {
    iroh::SecretKey::generate().to_bytes()
}

/// Suma la búsqueda por mDNS: en la misma red, el celular y el PC se encuentran
/// sin internet ni relay. Si la red no deja (sin multicast), se sigue sin ella.
pub(crate) fn add_mdns(endpoint: &iroh::Endpoint) {
    let added = iroh_mdns_address_lookup::MdnsAddressLookup::builder()
        .service_name(MDNS_SERVICE)
        .build(endpoint.id())
        .map_err(|e| anyhow::anyhow!("{e}"))
        .and_then(|mdns| {
            endpoint.address_lookup().map_err(|e| anyhow::anyhow!("{e}"))?.add(mdns);
            Ok(())
        });
    if let Err(e) = added {
        tracing::debug!("sin mDNS: {e:#}");
    }
}

/// El nombre del servicio en la red local; los dos lados tienen que usar el mismo.
const MDNS_SERVICE: &str = "atic";
