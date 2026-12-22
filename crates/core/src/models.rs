use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::Error;

/// Estado del ciclo de vida de una grabación.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    /// Audio capturado, todavía sin transcribir.
    Recorded,
    /// Transcripción en curso.
    Transcribing,
    /// Transcripción lista.
    Transcribed,
    /// Generación de resumen en curso.
    Summarizing,
    /// Resumen listo.
    Summarized,
    /// Falló algún paso; requiere atención del usuario.
    Error,
}

impl RecordingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordingStatus::Recorded => "recorded",
            RecordingStatus::Transcribing => "transcribing",
            RecordingStatus::Transcribed => "transcribed",
            RecordingStatus::Summarizing => "summarizing",
            RecordingStatus::Summarized => "summarized",
            RecordingStatus::Error => "error",
        }
    }

    pub fn parse(value: &str) -> Result<Self, Error> {
        Ok(match value {
            "recorded" => RecordingStatus::Recorded,
            "transcribing" => RecordingStatus::Transcribing,
            "transcribed" => RecordingStatus::Transcribed,
            "summarizing" => RecordingStatus::Summarizing,
            "summarized" => RecordingStatus::Summarized,
            "error" => RecordingStatus::Error,
            other => {
                return Err(Error::InvalidValue {
                    field: "status",
                    value: other.to_string(),
                })
            }
        })
    }
}

/// Una sesión de grabación con sus dos pistas (micrófono y sistema).
///
/// `mic_path` y `system_path` son rutas relativas a la carpeta de la
/// grabación (`recordings/<id>/`), por ejemplo `"mic.wav"`. Dicen que la pista
/// existe, no en qué formato está: después de transcribir puede quedar como
/// `mic.flac` sin que la fila cambie (ver `atic_transcribe::track::track_path`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recording {
    pub id: String,
    pub title: String,
    pub started_at: DateTime<Utc>,
    /// Cuándo entró a Atic: en una importada, el día en que se agregó y no el del
    /// audio. `None` en filas anteriores a este dato (ver [`Recording::added`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<DateTime<Utc>>,
    pub duration_secs: i64,
    pub mic_path: Option<String>,
    pub system_path: Option<String>,
    pub status: RecordingStatus,
}

impl Recording {
    /// Crea una grabación nueva con un id aleatorio y un título por defecto.
    pub fn new(started_at: DateTime<Utc>) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        let title = format!("Grabación {}", started_at.format("%Y-%m-%d %H:%M"));
        Self {
            id,
            title,
            started_at,
            added_at: Some(started_at),
            duration_secs: 0,
            mic_path: None,
            system_path: None,
            status: RecordingStatus::Recorded,
        }
    }

    /// Cuándo se agregó; si no se sabe, cuándo fue.
    pub fn added(&self) -> DateTime<Utc> {
        self.added_at.unwrap_or(self.started_at)
    }

    /// ¿Llegó después de grabarse (importada, del celular)? Las grabadas aquí
    /// se agregan en el mismo momento en que empiezan.
    pub fn arrived_later(&self) -> bool {
        self.added() - self.started_at > chrono::Duration::minutes(1)
    }

    /// Desde cuándo cuenta la limpieza por antigüedad: un audio viejo recién
    /// importado no está vencido.
    pub fn kept_since(&self) -> DateTime<Utc> {
        self.added().max(self.started_at)
    }
}
