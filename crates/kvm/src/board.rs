//! El portapapeles detrás de [`crate::clip::Clip`], con dos variantes:
//!
//! - La del sistema: lo que siempre usó `clip.rs` (arboard y
//!   `atic_clipboard`), con su compuerta de hilos tal cual.
//! - La en memoria: una por instancia de `Clip`, para los tests y para el
//!   equipo simulado (feature `simulado`). Nunca toca el portapapeles real
//!   de quien corre el proceso, y dos servicios en un mismo proceso de
//!   prueba no se pisan.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use arboard::Clipboard;
use atic_clipboard::{clipboard_is_sensitive, clipboard_sequence, set_system_image, set_system_text, try_clipboard_read, with_clipboard_write};

/// Lo que hay copiado en el portapapeles, ya leído.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Text(String),
    /// Píxeles RGBA y sus medidas, como los entrega arboard.
    Image { bytes: Vec<u8>, width: usize, height: usize },
    Files(Vec<PathBuf>),
}

struct Memory {
    seq: u64,
    sensitive: bool,
    content: Option<Content>,
}

enum Inner {
    System,
    Memory(Mutex<Memory>),
}

/// Un portapapeles: el del sistema o uno en memoria.
pub struct Board {
    inner: Arc<Inner>,
}

impl Default for Board {
    fn default() -> Self {
        Self::for_clip()
    }
}

impl Board {
    /// La variante que usa `Clip` por defecto: en memoria cuando hay tests
    /// o el equipo simulado, el sistema en el resto.
    pub fn for_clip() -> Self {
        #[cfg(any(test, feature = "simulado"))]
        {
            Self::memory()
        }
        #[cfg(not(any(test, feature = "simulado")))]
        {
            Self::system()
        }
    }

    pub fn system() -> Self {
        Self { inner: Arc::new(Inner::System) }
    }

    pub fn memory() -> Self {
        Self {
            inner: Arc::new(Inner::Memory(Mutex::new(Memory { seq: 0, sensitive: false, content: None }))),
        }
    }

    /// El número de secuencia del portapapeles, como lo lee `clipboard_sequence`.
    pub fn sequence(&self) -> Option<u64> {
        match self.inner.as_ref() {
            Inner::System => clipboard_sequence(),
            Inner::Memory(state) => Some(lock(state).seq),
        }
    }

    /// Si lo copiado es sensible (no se comparte). `None` si esta vuelta se
    /// salta: en el sistema, porque una escritura tiene la compuerta tomada.
    pub fn sensitive(&self) -> Option<bool> {
        match self.inner.as_ref() {
            Inner::System => try_clipboard_read(clipboard_is_sensitive),
            Inner::Memory(state) => Some(lock(state).sensitive),
        }
    }

    /// Lo que hay copiado ahora, si hay algo que leer.
    pub fn read(&self) -> Option<Content> {
        match self.inner.as_ref() {
            Inner::System => try_clipboard_read(read_system).flatten(),
            Inner::Memory(state) => lock(state).content.clone(),
        }
    }

    pub fn write_text(&self, text: String) -> Result<()> {
        match self.inner.as_ref() {
            Inner::System => set_system_text(text).map_err(|e| anyhow!(e)),
            Inner::Memory(state) => {
                let mut state = lock(state);
                state.seq = state.seq.wrapping_add(1).max(1);
                state.sensitive = false;
                state.content = Some(Content::Text(text));
                Ok(())
            }
        }
    }

    pub fn write_image(&self, width: usize, height: usize, bytes: Vec<u8>) -> Result<()> {
        match self.inner.as_ref() {
            Inner::System => set_system_image(width, height, bytes).map_err(|e| anyhow!(e)),
            Inner::Memory(state) => {
                let mut state = lock(state);
                state.seq = state.seq.wrapping_add(1).max(1);
                state.sensitive = false;
                state.content = Some(Content::Image { bytes, width, height });
                Ok(())
            }
        }
    }

    pub fn write_files(&self, paths: &[PathBuf]) -> Result<()> {
        match self.inner.as_ref() {
            Inner::System => with_clipboard_write(|| {
                let mut clipboard = Clipboard::new().map_err(|e| e.to_string())?;
                clipboard.set().file_list(paths).map_err(|e| e.to_string())
            })
            .map_err(|e| anyhow!(e)),
            Inner::Memory(state) => {
                let mut state = lock(state);
                state.seq = state.seq.wrapping_add(1).max(1);
                state.sensitive = false;
                state.content = Some(Content::Files(paths.to_vec()));
                Ok(())
            }
        }
    }

    /// Marca lo copiado como sensible (solo en memoria; en el sistema no
    /// hay forma de marcarlo y no hace nada).
    #[cfg(any(test, feature = "simulado"))]
    pub fn set_sensitive(&self, sensitive: bool) {
        if let Inner::Memory(state) = self.inner.as_ref() {
            let mut state = lock(state);
            state.seq = state.seq.wrapping_add(1).max(1);
            state.sensitive = sensitive;
        }
    }
}

fn lock<T>(state: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lo que hay copiado en el sistema: los archivos si hay (el Finder también
/// pone su nombre como texto), si no el texto, si no la imagen.
fn read_system() -> Option<Content> {
    let mut clipboard = Clipboard::new().ok()?;
    if let Ok(files) = clipboard.get().file_list() {
        if !files.is_empty() {
            return Some(Content::Files(files));
        }
    }
    if let Ok(text) = clipboard.get_text() {
        if !text.is_empty() {
            return Some(Content::Text(text));
        }
    }
    let image = clipboard.get_image().ok()?;
    Some(Content::Image { bytes: image.bytes.to_vec(), width: image.width, height: image.height })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_memoria_guarda_y_lee_texto_imagen_y_archivos() {
        let board = Board::memory();
        assert_eq!(board.sequence(), Some(0));
        assert_eq!(board.read(), None);

        board.write_text("hola ñ".into()).unwrap();
        assert_eq!(board.sequence(), Some(1));
        assert_eq!(board.read(), Some(Content::Text("hola ñ".into())));
        assert_eq!(board.sensitive(), Some(false));

        board.write_image(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
        assert_eq!(board.sequence(), Some(2));
        assert_eq!(board.read(), Some(Content::Image { bytes: vec![255, 0, 0, 255, 0, 255, 0, 255], width: 2, height: 1 }));

        let paths = vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/carpeta")];
        board.write_files(&paths).unwrap();
        assert_eq!(board.sequence(), Some(3));
        assert_eq!(board.read(), Some(Content::Files(paths)));
    }

    #[test]
    fn dos_boards_en_memoria_no_se_pisan() {
        let a = Board::memory();
        let b = Board::memory();
        a.write_text("del a".into()).unwrap();
        b.write_text("del b".into()).unwrap();
        a.write_text("del a otra vez".into()).unwrap();
        assert_eq!(a.read(), Some(Content::Text("del a otra vez".into())));
        assert_eq!(b.read(), Some(Content::Text("del b".into())));
        assert_eq!((a.sequence(), b.sequence()), (Some(2), Some(1)));
    }

    #[test]
    fn lo_sensible_en_memoria_se_puede_marcar() {
        let board = Board::memory();
        board.write_text("secreto".into()).unwrap();
        board.set_sensitive(true);
        assert_eq!(board.sensitive(), Some(true));
        // Escribir de nuevo lo deja de marcar.
        board.write_text("otro".into()).unwrap();
        assert_eq!(board.sensitive(), Some(false));
    }
}
