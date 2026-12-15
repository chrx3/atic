//! El portapapeles compartido: lo que se copia en un equipo queda listo para
//! pegar en el otro (texto e imágenes).
//!
//! Los archivos copiados (en el Finder o el Explorador) también: se mandan
//! aparte ([`crate::files`]) y en el otro quedan en su portapapeles.
//!
//! Un hilo mira el número de cambios del portapapeles (`changeCount` en
//! macOS, `GetClipboardSequenceNumber` en Windows), que no abre el
//! portapapeles; solo cuando cambia lee lo nuevo. No se comparte lo que el
//! sistema marca como sensible (contraseñas de los gestores) ni lo que llegó
//! del otro equipo (no rebota).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use atic_clipboard::encode_png_rgba;
use base64::{engine::general_purpose::STANDARD, Engine};
use tokio::sync::mpsc::UnboundedSender;

use crate::board::{Board, Content};
use crate::proto::{Msg, MAX_CLIP_PNG, MAX_CLIP_TEXT};

const POLL: Duration = Duration::from_millis(350);

/// Lo que se copió en este equipo.
#[derive(Clone, Debug, PartialEq)]
pub enum Copied {
    /// Texto o imagen: va como mensaje.
    Msg(Msg),
    /// Archivos o carpetas: van por su propia corriente.
    Files(Vec<PathBuf>),
}

/// De qué era lo copiado que quedó sobre el tope y no se manda.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Image,
}

/// Lo que se encontró al mirar el portapapeles.
#[derive(Clone, Debug, PartialEq)]
pub enum Noticed {
    /// Texto, imagen o archivos listos para mandar.
    Copied(Copied),
    /// Se copió algo que pasa del tope: no se manda, pero hay que avisar.
    TooBig { kind: ClipKind, size: usize },
}

pub struct Clip {
    /// El número del portapapeles después de escribir lo que llegó del otro: ese cambio no se manda.
    own: Mutex<Option<u64>>,
    /// El portapapeles de verdad o uno en memoria (tests y equipo simulado).
    board: Board,
}

impl Default for Clip {
    fn default() -> Self {
        Self { own: Mutex::new(None), board: Board::for_clip() }
    }
}

impl Clip {
    /// Empieza a mirar el portapapeles; lo que se copie aquí sale por `tx`.
    pub fn watch(self: &Arc<Self>, tx: UnboundedSender<Noticed>) {
        let clip = self.clone();
        let spawned = std::thread::Builder::new().name("atic-kvm-clip".into()).spawn(move || {
            // Lo que ya estaba copiado al empezar no se manda.
            let mut last = clip.board.sequence();
            loop {
                std::thread::sleep(POLL);
                if tx.is_closed() {
                    return;
                }
                let seq = clip.board.sequence();
                if seq.is_none() || seq == last {
                    continue;
                }
                if *clip.own.lock().unwrap_or_else(|e| e.into_inner()) == seq {
                    last = seq;
                    continue;
                }
                // En el sistema esto pasa por la compuerta del portapapeles, como el
                // historial: `NSPasteboard` no aguanta que dos hilos pidan sus tipos a
                // la vez (cerraba la app con un SIGSEGV en `_updateTypeCacheIfNeeded`).
                // Si hay una escritura en curso, esta vuelta se salta y el cambio se
                // reintenta en la siguiente.
                let Some(sensitive) = clip.board.sensitive() else {
                    continue;
                };
                last = seq;
                if sensitive {
                    continue;
                }
                if let Some(noticed) = clip.read() {
                    let _ = tx.send(noticed);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("no se pudo mirar el portapapeles: {e}");
        }
    }

    /// Escribe aquí lo que se copió en el otro equipo. Bloquea (decodifica la imagen).
    pub fn apply(&self, msg: &Msg) -> Result<()> {
        match msg {
            Msg::ClipText { text } => self.board.write_text(text.clone())?,
            Msg::ClipImage { png } => {
                let bytes = STANDARD.decode(png).context("imagen ilegible")?;
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).context("imagen ilegible")?.to_rgba8();
                let (w, h) = (image.width() as usize, image.height() as usize);
                self.board.write_image(w, h, image.into_raw())?;
            }
            _ => return Ok(()),
        }
        self.mark_own();
        Ok(())
    }

    /// Deja en el portapapeles de aquí los archivos que llegaron del otro.
    pub fn set_files(&self, paths: &[PathBuf]) -> Result<()> {
        self.board.write_files(paths)?;
        self.mark_own();
        Ok(())
    }

    /// Lo que hay copiado: los archivos si hay, si no el texto, si no la
    /// imagen. `None` si no hay nada que mandar; un [`Noticed::TooBig`] si
    /// lo que hay pasa del tope.
    fn read(&self) -> Option<Noticed> {
        match self.board.read()? {
            Content::Files(files) => Some(Noticed::Copied(Copied::Files(files))),
            Content::Text(text) => {
                if text.len() <= MAX_CLIP_TEXT {
                    Some(Noticed::Copied(Copied::Msg(Msg::ClipText { text })))
                } else {
                    Some(Noticed::TooBig { kind: ClipKind::Text, size: text.len() })
                }
            }
            Content::Image { bytes, width, height } => {
                let png = encode_png_rgba(&bytes, width, height).ok()?;
                if png.len() <= MAX_CLIP_PNG {
                    Some(Noticed::Copied(Copied::Msg(Msg::ClipImage { png: STANDARD.encode(png) })))
                } else {
                    Some(Noticed::TooBig { kind: ClipKind::Image, size: png.len() })
                }
            }
        }
    }

    /// Lo que hay ahora lo escribió este módulo: no se manda de vuelta.
    fn mark_own(&self) {
        *self.own.lock().unwrap_or_else(|e| e.into_inner()) = self.board.sequence();
    }

    // --- Solo para el equipo simulado (feature `simulado`): su portapapeles
    // es en memoria por construcción; escribir aquí sale por `watch` como
    // una copia cualquiera de este equipo.

    /// Pone texto en el portapapeles virtual, como si lo hubieras copiado aquí.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_texto(&self, text: String) -> Result<()> {
        self.board.write_text(text)
    }

    /// Pone una imagen (RGBA) en el portapapeles virtual.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_imagen(&self, width: usize, height: usize, rgba: Vec<u8>) -> Result<()> {
        self.board.write_image(width, height, rgba)
    }

    /// Pone archivos en el portapapeles virtual, como si los hubieras copiado aquí.
    #[cfg(feature = "simulado")]
    pub(crate) fn escribir_archivos(&self, paths: &[PathBuf]) -> Result<()> {
        self.board.write_files(paths)
    }

    /// Lo que hay en el portapapeles virtual ahora (para «pegar»).
    #[cfg(feature = "simulado")]
    pub(crate) fn contenido(&self) -> Option<Content> {
        self.board.read()
    }
}
