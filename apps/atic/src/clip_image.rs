//! Una imagen al portapapeles como la entienden todas las apps.
//!
//! GPUI la escribe solo como PNG y Paint, Word y compañía esperan un bitmap
//! (`CF_DIB`). Aquí van los dos: el DIB para esas y el PNG (formato registrado
//! «PNG», con alfa) para las que lo prefieren, como Chrome o Slack.

use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const CF_UNICODETEXT: u32 = 13;

pub fn write(width: u32, height: u32, bgra: &[u8], png: &[u8]) -> Result<(), String> {
    let stride = width as usize * 4;
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        // Positivo: el DIB va de abajo hacia arriba.
        biHeight: height as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: (stride * height as usize) as u32,
        ..Default::default()
    };
    let mut dib = Vec::with_capacity(header.biSize as usize + bgra.len());
    // SAFETY: BITMAPINFOHEADER es `repr(C)` sin relleno.
    dib.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            &header as *const BITMAPINFOHEADER as *const u8,
            std::mem::size_of::<BITMAPINFOHEADER>(),
        )
    });
    for row in bgra.chunks_exact(stride).rev() {
        dib.extend_from_slice(row);
    }

    with_clipboard(|| unsafe {
        set(CF_DIB, &dib)?;
        set(RegisterClipboardFormatW(w!("PNG")), png)
    })?;
    atic_clipboard::copied_own_image(width as usize, height as usize, bgra);
    Ok(())
}

/// Archivos al portapapeles (`CF_HDROP`): pegarlos en una carpeta, un chat o
/// un correo los adjunta.
pub fn write_files(paths: &[String]) -> Result<(), String> {
    let bytes = crate::drag::hdrop_bytes(paths);
    with_clipboard(|| unsafe { set(CF_HDROP, &bytes) })
}

/// Texto y su versión HTML a la vez (una tabla leída de la pantalla): cada
/// app pega la que entiende. El texto va como `CF_UNICODETEXT` y el HTML en el
/// formato registrado «HTML Format» (`CF_HTML`), que lleva su encabezado.
pub fn write_text_and_html(text: &str, html: &str) -> Result<(), String> {
    let unicode: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
    let rich = cf_html(html);
    with_clipboard(|| unsafe {
        set(CF_UNICODETEXT, &unicode)?;
        set(RegisterClipboardFormatW(w!("HTML Format")), &rich)
    })
}

/// El HTML con el encabezado de `CF_HTML`: posiciones en bytes (UTF-8),
/// contadas desde el inicio, de dónde empieza y termina el documento y el
/// fragmento que se pega. Los números van con ancho fijo para que el largo
/// del encabezado no dependa de ellos.
fn cf_html(fragment: &str) -> Vec<u8> {
    const BEFORE: &str = "<html><body>\r\n<!--StartFragment-->";
    const AFTER: &str = "<!--EndFragment-->\r\n</body></html>";
    let header = |start_html: usize, end_html: usize, start_fragment: usize, end_fragment: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n"
        )
    };
    let start_html = header(0, 0, 0, 0).len();
    let start_fragment = start_html + BEFORE.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + AFTER.len();
    let header = header(start_html, end_html, start_fragment, end_fragment);
    let mut out = Vec::with_capacity(end_html + 1);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(BEFORE.as_bytes());
    out.extend_from_slice(fragment.as_bytes());
    out.extend_from_slice(AFTER.as_bytes());
    out.push(0);
    out
}

/// Los archivos copiados en el Explorador (`CF_HDROP`), si los hay. GPUI solo
/// lee texto e imágenes del portapapeles.
pub fn read_files() -> Vec<std::path::PathBuf> {
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() || OpenClipboard(None).is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Ok(handle) = GetClipboardData(CF_HDROP) {
            let drop = HDROP(handle.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            for index in 0..count {
                let len = DragQueryFileW(drop, index, None) as usize;
                let mut buffer = vec![0u16; len + 1];
                let got = DragQueryFileW(drop, index, Some(&mut buffer)) as usize;
                if got > 0 {
                    out.push(std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..got])));
                }
            }
        }
        let _ = CloseClipboard();
        out
    }
}

/// Abre el portapapeles, lo vacía, corre `fill` y lo cierra.
fn with_clipboard(fill: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    unsafe {
        // Otra app puede tenerlo abierto un instante.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return Err("el portapapeles está ocupado".into());
        }
        let result = EmptyClipboard().map_err(|error| error.to_string()).and_then(|()| fill());
        let _ = CloseClipboard();
        result
    }
}

/// Copia `bytes` a memoria global y se la entrega al portapapeles, que pasa a
/// ser su dueño.
unsafe fn set(format: u32, bytes: &[u8]) -> Result<(), String> {
    let memory: HGLOBAL =
        GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|error| error.to_string())?;
    let target = GlobalLock(memory) as *mut u8;
    if target.is_null() {
        return Err("GlobalLock falló".into());
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
    let _ = GlobalUnlock(memory);
    SetClipboardData(format, Some(HANDLE(memory.0)))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::cf_html;

    #[test]
    fn cf_html_apunta_al_fragmento_y_al_documento() {
        let fragment = "<table><tr><td>Región</td><td>Año</td></tr></table>";
        let bytes = cf_html(fragment);
        assert_eq!(bytes.last(), Some(&0));
        let text = std::str::from_utf8(&bytes[..bytes.len() - 1]).unwrap();
        let field = |name: &str| -> usize {
            let at = text.find(name).unwrap() + name.len();
            text[at..at + 10].parse().unwrap()
        };
        let (start_html, end_html) = (field("StartHTML:"), field("EndHTML:"));
        let (start_fragment, end_fragment) = (field("StartFragment:"), field("EndFragment:"));
        assert_eq!(&text[start_fragment..end_fragment], fragment);
        assert!(text[start_html..].starts_with("<html>"));
        assert_eq!(end_html, text.len());
        assert!(text[..end_html].ends_with("</html>"));
    }
}
