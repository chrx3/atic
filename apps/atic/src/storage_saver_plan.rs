//! Las decisiones del ahorro de espacio (`storage_saver.rs`), sin tocar disco:
//! en qué binario corre, qué reunión está lista, qué miniatura sobra y cuándo
//! vale la pena contarlo.

use std::collections::HashSet;
use std::time::Duration;

const MB: u64 = 1024 * 1024;

/// Un archivo que cambió hace menos que esto puede estar escribiéndose.
pub const SETTLED: Duration = Duration::from_secs(10 * 60);
/// Una reunión sin transcribir espera esto antes de pasar a FLAC.
pub const UNTRANSCRIBED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Las miniaturas más nuevas que esto no se miran: pueden ser de algo que recién llega.
pub const THUMB_GRACE: Duration = Duration::from_secs(60 * 60);
/// Con menos disco libre que esto no se escribe nada de más.
pub const MIN_FREE: u64 = 1024 * MB;
/// Desde cuánto se muestra la línea de avance: por unas pocas imágenes no.
pub const SHOW_PROGRESS: u64 = 100 * MB;
/// Lo mínimo para el primer anuncio, con la tanda terminada.
const FIRST_CARD: u64 = 10 * MB;
/// Con esto ahorrado, el anuncio sale sin esperar a que termine la tanda.
const EARLY_CARD: u64 = 100 * MB;
/// Cerrado el anuncio, vuelve recién con esto de ahorro nuevo.
const NEXT_CARD: u64 = 500 * MB;

/// ¿Corre el ahorro en este binario? En desarrollo (debug o la .app de
/// desarrollo) comparte los datos con la Atic instalada, que puede no leer FLAC:
/// solo con `PILL_COMPRESS=1`.
pub fn allowed(debug: bool, dev: bool, env: Option<&str>) -> bool {
    match env {
        Some("1") => true,
        Some("0") => false,
        _ => !debug && !dev,
    }
}

/// En qué va una reunión para el ahorro.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meeting {
    /// Transcrita o resumida.
    Done,
    /// Sin transcribir (o la transcripción falló).
    Pending,
    /// Transcribiéndose o resumiéndose.
    Busy,
}

/// ¿Se puede comprimir ya? `ended`: hace cuánto terminó; `file_age`: hace
/// cuánto no cambia la pista.
pub fn meeting_ready(stage: Meeting, ended: Duration, file_age: Duration) -> bool {
    file_age >= SETTLED
        && match stage {
            Meeting::Done => true,
            Meeting::Pending => ended >= UNTRANSCRIBED_AFTER,
            Meeting::Busy => false,
        }
}

/// ¿Sobra la miniatura `<nombre>-<largo>.png`? Sobra si ninguna imagen se llama
/// así con ese largo. Lo que no tiene esa forma no es nuestro: se deja.
pub fn orphan_thumb(name: &str, age: Duration, live: &HashSet<(String, u64)>) -> bool {
    let parsed = name
        .strip_suffix(".png")
        .and_then(|rest| rest.rsplit_once('-'))
        .and_then(|(stem, size)| Some((stem, size.parse::<u64>().ok()?)));
    match parsed {
        Some((stem, size)) => age >= THUMB_GRACE && !live.contains(&(stem.to_string(), size)),
        None => false,
    }
}

/// ¿Se muestra la tarjeta «Ahorraste…»? `saved`: todo lo ahorrado;
/// `announced`: lo que ya se contó (con «Listo»).
pub fn show_card(saved: u64, announced: u64, running: bool) -> bool {
    let new = saved.saturating_sub(announced);
    if announced > 0 {
        new >= NEXT_CARD
    } else {
        new >= EARLY_CARD || (!running && new >= FIRST_CARD)
    }
}

/// Cuánto va, de 0 a 1.
pub fn fraction(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.
    } else {
        (done as f64 / total as f64).clamp(0., 1.) as f32
    }
}

/// El número que sube hasta `target` mientras `t` va de 0 a 1, frenando al llegar.
pub fn count_up(target: u64, t: f32) -> u64 {
    if t >= 1. {
        return target;
    }
    let left = 1. - f64::from(t.max(0.));
    (target as f64 * (1. - left * left * left)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn en_desarrollo_solo_si_se_pide() {
        assert!(allowed(false, false, None));
        assert!(!allowed(true, false, None));
        assert!(!allowed(false, true, None));
        assert!(allowed(true, true, Some("1")));
        assert!(!allowed(false, false, Some("0")));
    }

    #[test]
    fn que_reunion_esta_lista() {
        assert!(meeting_ready(Meeting::Done, HOUR, HOUR));
        assert!(!meeting_ready(Meeting::Done, HOUR, Duration::from_secs(60)), "recién escrita");
        assert!(!meeting_ready(Meeting::Pending, HOUR, HOUR), "sin transcribir y de hoy");
        assert!(meeting_ready(Meeting::Pending, 25 * HOUR, HOUR));
        assert!(!meeting_ready(Meeting::Busy, 48 * HOUR, 48 * HOUR));
    }

    #[test]
    fn que_miniatura_sobra() {
        let live = HashSet::from([("img-a-b".to_string(), 10), ("Captura 2026".to_string(), 20)]);
        assert!(!orphan_thumb("img-a-b-10.png", 2 * HOUR, &live));
        assert!(!orphan_thumb("Captura 2026-20.png", 2 * HOUR, &live));
        assert!(orphan_thumb("img-a-b-11.png", 2 * HOUR, &live), "la imagen cambió de largo");
        assert!(orphan_thumb("otra-5.png", 2 * HOUR, &live));
        assert!(!orphan_thumb("otra-5.png", Duration::from_secs(60), &live), "muy nueva");
        assert!(!orphan_thumb("sin-numero.png", 2 * HOUR, &live));
        assert!(!orphan_thumb("notas.txt", 2 * HOUR, &live));
    }

    #[test]
    fn cuando_se_cuenta() {
        assert!(!show_card(0, 0, false));
        assert!(!show_card(2 * MB, 0, false), "muy poco");
        assert!(show_card(20 * MB, 0, false));
        assert!(!show_card(20 * MB, 0, true), "con la tanda en curso se espera");
        assert!(show_card(200 * MB, 0, true));
        // Ya contado: vuelve recién con 500 MB nuevos.
        assert!(!show_card(1000 * MB, 1000 * MB, false));
        assert!(!show_card(1400 * MB, 1000 * MB, false));
        assert!(show_card(1500 * MB, 1000 * MB, false));
    }

    #[test]
    fn el_numero_sube_y_llega() {
        assert_eq!(count_up(1000, 0.), 0);
        assert!(count_up(1000, 0.5) > 500);
        assert_eq!(count_up(1000, 1.), 1000);
        assert_eq!(count_up(1000, 3.), 1000);
        assert_eq!(fraction(1, 4), 0.25);
        assert_eq!(fraction(9, 0), 0.);
    }
}
