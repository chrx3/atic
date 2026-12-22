//! Backend Ollama local (HTTP `/api/chat` con streaming NDJSON).

use std::io::{BufRead, BufReader};

use atic_core::{Summary, Transcript};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::chunk;
use crate::claude::{build_summary, push_truncated_notice};
use crate::error::{Result, SummarizeError};
use crate::prompts::{self, SummaryTemplate};
use crate::thinking::{strip_thinking_blocks, ThinkingFilter};
use crate::{SummarizeProgress, Summarizer};

/// Sin `num_ctx` el servidor usa su contexto por omisión y recorta en silencio
/// lo que no cabe. Se pide según el largo, en múltiplos de este tamaño.
const CTX_STEP: u32 = 4096;
/// Tope: con un modelo de 3B, 16k de contexto son cerca de 2 GB de memoria.
/// Más que esto va por partes.
const MAX_CTX: u32 = 16_384;
/// Tokens que se dejan libres para la respuesta.
const ANSWER_TOKENS: u32 = 2048;
/// Rondas de unir notas antes de rendirse.
const MAX_REDUCE_DEPTH: u8 = 4;

/// Una petición: el mensaje del usuario, el `num_ctx` y adónde va el texto.
/// Devuelve la respuesta y si quedó cortada.
type Chat<'a> = dyn FnMut(&str, u32, &mut dyn FnMut(&str)) -> Result<(String, bool)> + 'a;

/// El `num_ctx` para que `system` y `user` entren enteros y quede sitio para
/// responder; `None` si ni con el tope caben. Se estiman 2,5 caracteres por
/// token, como en `chunk`.
fn num_ctx_for(system: &str, user: &str) -> Option<u32> {
    let chars = system.chars().count() + user.chars().count();
    let needed = u32::try_from(chars * 2 / 5).ok()?.checked_add(ANSWER_TOKENS + 64)?;
    (needed <= MAX_CTX).then(|| needed.div_ceil(CTX_STEP) * CTX_STEP)
}

pub struct OllamaSummarizer {
    base_url: String,
    model: String,
    client: Client,
    english: bool,
    instructions: Option<String>,
}

impl OllamaSummarizer {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>, english: bool) -> Self {
        let base = base_url.into().trim_end_matches('/').to_string();
        Self {
            base_url: base,
            model: model.into(),
            client: Client::builder()
                // Sin GPU, leer 12.000 tokens antes del primero puede pasar de cinco minutos.
                .timeout(std::time::Duration::from_secs(900))
                .build()
                .expect("cliente HTTP"),
            english,
            instructions: None,
        }
    }

    /// Instrucciones propias en vez de las de la plantilla (un prompt que
    /// escribió la persona). `None`: las de la plantilla.
    pub fn with_instructions(mut self, instructions: Option<String>) -> Self {
        self.instructions = instructions.filter(|i| !i.trim().is_empty());
        self
    }

    /// El resumen de `plain`: de una vez si cabe en el contexto; si no, por
    /// partes (notas de cada una y después el documento).
    fn generate(
        &self,
        plain: &str,
        template: SummaryTemplate,
        meeting_title: &str,
        chat: &mut Chat<'_>,
        on_delta: &mut dyn FnMut(&str),
        on_progress: &mut dyn FnMut(&SummarizeProgress),
    ) -> Result<(String, bool)> {
        let system = prompts::system_prompt_for(self.english);
        let user = prompts::user_prompt_custom(template, self.instructions.as_deref(), meeting_title, plain, self.english);
        if let Some(num_ctx) = num_ctx_for(system, &user) {
            return chat(&user, num_ctx, on_delta);
        }

        let parts = chunk::split_plain(plain, chunk::chunk_char_budget(MAX_CTX, ANSWER_TOKENS));
        let n = parts.len() as u32;
        tracing::info!(parts = n, chars = plain.chars().count(), "resumen: no cabe en el contexto de Ollama; va por partes");
        let mut notes = Vec::with_capacity(parts.len());
        for (i, part) in parts.iter().enumerate() {
            on_progress(&SummarizeProgress { stage: "map", part: i as u32 + 1, of: n, wait_secs: 0 });
            let prompt = prompts::map_chunk_prompt(i + 1, parts.len(), part, self.english);
            // El mismo contexto en todas: cambiarlo obliga a Ollama a recargar el modelo.
            let (note, truncated) = chat(&prompt, MAX_CTX, &mut |_| {})?;
            if truncated {
                tracing::warn!(part = i + 1, "resumen: las notas de una parte quedaron cortadas");
            }
            notes.push(note);
        }
        on_progress(&SummarizeProgress { stage: "reduce", part: n, of: n, wait_secs: 0 });
        self.reduce_notes(&notes, template, meeting_title, 0, chat, on_delta)
    }

    fn reduce_notes(
        &self,
        notes: &[String],
        template: SummaryTemplate,
        meeting_title: &str,
        depth: u8,
        chat: &mut Chat<'_>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<(String, bool)> {
        let system = prompts::system_prompt_for(self.english);
        let source = prompts::reduce_source(notes, self.english);
        let user = prompts::user_prompt_custom(template, self.instructions.as_deref(), meeting_title, &source, self.english);
        if num_ctx_for(system, &user).is_some() {
            return chat(&user, MAX_CTX, on_delta);
        }
        // Las notas juntas tampoco caben: se resume cada mitad y se unen.
        if notes.len() < 2 || depth >= MAX_REDUCE_DEPTH {
            return Err(SummarizeError::RequestTooLarge { limit: Some(MAX_CTX), retry_secs: None });
        }
        let (left, right) = notes.split_at(notes.len() / 2);
        let (left, _) = self.reduce_notes(left, template, meeting_title, depth + 1, chat, &mut |_| {})?;
        let (right, _) = self.reduce_notes(right, template, meeting_title, depth + 1, chat, &mut |_| {})?;
        self.reduce_notes(&[left, right], template, meeting_title, depth + 1, chat, on_delta)
    }

    fn chat_once(&self, user: &str, num_ctx: u32, on_delta: &mut dyn FnMut(&str)) -> Result<(String, bool)> {
        let url = format!("{}/api/chat", self.base_url);
        let body = ChatRequest {
            model: &self.model,
            stream: true,
            options: ChatOptions { num_ctx },
            messages: vec![
                ChatMessage {
                    role: "system",
                    content: prompts::system_prompt_for(self.english).to_string(),
                },
                ChatMessage {
                    role: "user",
                    content: user.to_string(),
                },
            ],
        };

        let response = self.client.post(&url).json(&body).send()?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let text = response.text().unwrap_or_default();
            return Err(SummarizeError::Api {
                status,
                body: text.chars().take(500).collect(),
            });
        }

        let (raw, truncated) = read_stream(BufReader::new(response), on_delta)?;
        let raw = strip_thinking_blocks(&raw);
        if raw.is_empty() {
            return Err(SummarizeError::BadResponse(if self.english {
                "Ollama returned no text".into()
            } else {
                "Ollama no devolvió texto".into()
            }));
        }
        Ok((raw, truncated))
    }
}

/// El NDJSON de `/api/chat`: el texto visible y si quedó cortado por largo.
fn read_stream(reader: impl BufRead, on_delta: &mut dyn FnMut(&str)) -> Result<(String, bool)> {
    let mut raw = String::new();
    let mut truncated = false;
    let mut filter = ThinkingFilter::new();
    for line in reader.lines() {
        let line = line.map_err(|e| SummarizeError::BadResponse(e.to_string()))?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<ChatStreamChunk>(&line) else {
            continue;
        };
        // Quedarse sin memoria a mitad de la respuesta llega así, no como estado HTTP.
        if let Some(error) = chunk.error {
            return Err(SummarizeError::BadResponse(error));
        }
        if let Some(msg) = chunk.message {
            if !msg.content.is_empty() {
                let visible = filter.push(&msg.content);
                if !visible.is_empty() {
                    raw.push_str(&visible);
                    on_delta(&visible);
                }
            }
        }
        if chunk.done {
            truncated = chunk.done_reason.as_deref() == Some("length");
            break;
        }
    }
    let tail = filter.finish();
    if !tail.is_empty() {
        raw.push_str(&tail);
        on_delta(&tail);
    }
    Ok((raw, truncated))
}

impl Summarizer for OllamaSummarizer {
    fn name(&self) -> &str {
        "ollama"
    }

    fn summarize(
        &self,
        transcript: &Transcript,
        template: SummaryTemplate,
        meeting_title: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<Summary> {
        self.summarize_with_progress(transcript, template, meeting_title, on_delta, &mut |_| {})
    }

    fn summarize_with_progress(
        &self,
        transcript: &Transcript,
        template: SummaryTemplate,
        meeting_title: &str,
        on_delta: &mut dyn FnMut(&str),
        on_progress: &mut dyn FnMut(&SummarizeProgress),
    ) -> Result<Summary> {
        let plain = transcript.to_plain_text();
        if plain.trim().is_empty() {
            return Err(SummarizeError::EmptyTranscript);
        }

        if !ping(&self.base_url) {
            return Err(SummarizeError::OllamaUnavailable(self.base_url.clone()));
        }

        let (raw, truncated) = self.generate(
            &plain,
            template,
            meeting_title,
            &mut |user, num_ctx, on_delta| self.chat_once(user, num_ctx, on_delta),
            on_delta,
            on_progress,
        )?;

        let mut summary = build_summary(
            template,
            meeting_title,
            "ollama",
            &raw,
            self.english,
        );
        if truncated {
            push_truncated_notice(&mut summary, self.english);
        }
        Ok(summary)
    }
}

/// ¿Responde Ollama en `base_url`?
pub fn ping(base_url: &str) -> bool {
    let base = base_url.trim_end_matches('/');
    let client = match Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    client
        .get(format!("{base}/api/tags"))
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    stream: bool,
    options: ChatOptions,
    messages: Vec<ChatMessage>,
}

#[derive(Serialize)]
struct ChatOptions {
    num_ctx: u32,
}

#[derive(Serialize)]
struct ChatMessage {
    role: &'static str,
    content: String,
}

#[derive(Deserialize)]
struct ChatStreamChunk {
    message: Option<ChatMessageOut>,
    #[serde(default)]
    done: bool,
    done_reason: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ChatMessageOut {
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(i: usize) -> String {
        format!("Yo: punto {i:05} de la reunión, con sus cifras y acuerdos.")
    }

    #[test]
    fn el_contexto_crece_con_el_largo_y_tiene_tope() {
        assert_eq!(num_ctx_for("sistema", "hola"), Some(4096));
        assert_eq!(num_ctx_for("", &"a".repeat(22_000)), Some(12_288));
        assert_eq!(num_ctx_for("", &"a".repeat(35_000)), Some(MAX_CTX));
        assert_eq!(num_ctx_for("", &"a".repeat(36_000)), None);
    }

    /// Corre `generate` con un Ollama de mentira: devuelve cada mensaje enviado
    /// con su `num_ctx`.
    fn run(plain: &str, note_chars: usize) -> (Result<(String, bool)>, Vec<(String, u32)>) {
        let summarizer = OllamaSummarizer::new("http://127.0.0.1:1", "m", false);
        let mut sent: Vec<(String, u32)> = Vec::new();
        let result = summarizer.generate(
            plain,
            SummaryTemplate::SummaryKeyPoints,
            "Reunión",
            &mut |user, num_ctx, _| {
                sent.push((user.to_string(), num_ctx));
                Ok(("n".repeat(note_chars), false))
            },
            &mut |_| {},
            &mut |_| {},
        );
        (result, sent)
    }

    #[test]
    fn una_reunion_larga_va_por_partes_sin_perder_lineas() {
        let plain = (0..2_000).map(line).collect::<Vec<_>>().join("\n");
        let (result, sent) = run(&plain, 500);
        assert!(result.is_ok());
        assert!(sent.len() > 2);
        let system = prompts::system_prompt_for(false);
        for (user, num_ctx) in &sent {
            assert_eq!(*num_ctx, MAX_CTX);
            assert!(num_ctx_for(system, user).is_some(), "una petición no cabe");
        }
        for i in [0, 700, 1_300, 1_999] {
            assert!(sent.iter().any(|(user, _)| user.contains(&line(i))), "falta la línea {i}");
        }
    }

    #[test]
    fn si_las_notas_no_caben_juntas_se_unen_por_mitades() {
        let plain = (0..2_000).map(line).collect::<Vec<_>>().join("\n");
        let (result, sent) = run(&plain, 14_000);
        assert!(result.is_ok());
        let system = prompts::system_prompt_for(false);
        assert!(sent.iter().all(|(user, _)| num_ctx_for(system, user).is_some()));
    }

    #[test]
    fn una_corta_va_de_una_vez() {
        let (_, sent) = run("Yo: hola", 10);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, CTX_STEP);
    }

    #[test]
    fn lee_el_corte_por_largo_y_los_errores() {
        let done = |reason: &str| {
            format!(
                "{{\"message\":{{\"content\":\"Hola\"}},\"done\":false}}\n{{\"done\":true,\"done_reason\":\"{reason}\"}}\n"
            )
        };
        assert_eq!(read_stream(done("length").as_bytes(), &mut |_| {}).unwrap(), ("Hola".into(), true));
        assert_eq!(read_stream(done("stop").as_bytes(), &mut |_| {}).unwrap(), ("Hola".into(), false));
        let failed = "{\"error\":\"out of memory\"}\n";
        assert!(read_stream(failed.as_bytes(), &mut |_| {}).is_err());
    }
}
