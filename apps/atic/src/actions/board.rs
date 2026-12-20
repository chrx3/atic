//! Acciones de Pizarra (dominio `board`): ninguna, a propósito.
//!
//! Lo que se pensó para este dominio era `board.redact` en lectura: las
//! zonas sensibles de una imagen, con `redact::sensitive_areas` sobre el OCR.
//! Pero eso ya lo hace `capture.ocr` con «detect_sensitive»: true (ver
//! `actions::capture`): lee la imagen, corre el OCR por líneas y devuelve
//! «sensitive_areas» con los recuadros {x, y, w, h} en píxeles. Publicar
//! `board.redact` sería el mismo resultado con otro nombre, así que no se
//! duplica.
//!
//! Queda fuera, para otra vuelta si se pide, aplicar el tapado: componer una
//! copia con los recuadros pixelados (`board::compose` con la herramienta de
//! pixelar sobre el `Frame`). Eso escribe un archivo nuevo, es otra acción
//! (de actuación, no de lectura) y no es lo que pedía esta fase.

use super::Action;

pub(super) fn actions() -> Vec<Action> {
    Vec::new()
}
