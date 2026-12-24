//! Aviso de poco espacio: mide cada 10 minutos el disco de los datos y, al cruzar un
//! nivel, deja una fila en la bandeja (`tray.rs`) que lleva a Liberar espacio. No borra
//! nada. Lo último avisado se guarda en `low_disk.json`, así abrir Atic de nuevo no
//! repite el aviso.
//!
//! `PILL_LOW_DISK_DEMO=<GB>` hace como que queda eso libre, sin guardar nada.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const GB: u64 = 1 << 30;
const EVERY: Duration = Duration::from_secs(10 * 60);
/// Bajo este total, el disco es chico y avisa más tarde.
const SMALL_DISK: u64 = 128 * GB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum Level {
    Low,
    Critical,
}

/// Una medición del disco.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Room {
    /// Lo libre contando lo que el sistema puede purgar, como lo muestra Sistema.
    pub free: u64,
    /// Lo que se puede escribir ahora mismo. En Windows es lo mismo que `free`.
    pub available: u64,
    pub total: u64,
}

impl Room {
    pub(crate) fn same(free: u64, total: u64) -> Self {
        Self { free, available: free, total }
    }

    /// Lo que mira cada nivel: el crítico, solo lo que hay de verdad.
    fn left(&self, level: Level) -> u64 {
        match level {
            Level::Low => self.free,
            Level::Critical => self.available,
        }
    }
}

/// El aviso que espera respuesta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Warning {
    pub level: Level,
    pub free: u64,
}

impl Warning {
    pub(crate) fn title(&self) -> &'static str {
        match self.level {
            Level::Low => crate::i18n::t("pill.tray.diskLowTitle"),
            Level::Critical => crate::i18n::t("pill.tray.diskCriticalTitle"),
        }
    }

    pub(crate) fn detail(&self) -> String {
        crate::i18n::tf("pill.tray.diskDetail", &[("free", &super::bytes(self.free))])
    }
}

/// Bajo cuánto libre se avisa y desde cuánto se da por recuperado.
fn limits(level: Level, total: u64) -> (u64, u64) {
    match level {
        Level::Critical => (3 * GB, 5 * GB),
        Level::Low if total < SMALL_DISK => (5 * GB, 15 * GB / 2),
        Level::Low => (10 * GB, 15 * GB),
    }
}

/// Con lo último avisado y lo que queda: lo que queda como avisado y, si se cruzó un
/// nivel, de cuál avisar.
fn decide(announced: Option<Level>, room: Room) -> (Option<Level>, Option<Level>) {
    let recovered = |level| room.left(level) >= limits(level, room.total).1;
    let mut kept = announced;
    if kept == Some(Level::Critical) && recovered(Level::Critical) {
        kept = Some(Level::Low);
    }
    if kept == Some(Level::Low) && recovered(Level::Low) {
        kept = None;
    }
    let level = [Level::Critical, Level::Low].into_iter().find(|&level| room.left(level) < limits(level, room.total).0);
    if level > kept {
        (level, level)
    } else {
        (kept, None)
    }
}

/// Una vuelta del vigilante. Sin medición no cambia nada.
fn check(announced: Option<Level>, pending: Option<Warning>, room: Option<Room>) -> (Option<Level>, Option<Warning>) {
    let Some(room) = room else {
        return (announced, pending);
    };
    let (next, warn) = decide(announced, room);
    let warning = |level| Warning { level, free: room.left(level) };
    let pending = match warn {
        Some(level) => Some(warning(level)),
        // Sin contestar: sigue al día, y se va al recuperarse.
        None => pending.and_then(|old| next.map(|level| warning(level.min(old.level)))),
    };
    (next, pending)
}

fn load(path: &Path) -> Option<Level> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()?
}

fn save(path: &Path, announced: Option<Level>) {
    let written = serde_json::to_vec(&announced).map_err(std::io::Error::other).and_then(|body| std::fs::write(path, body));
    if let Err(error) = written {
        tracing::warn!(%error, "poco disco: no se pudo guardar lo avisado");
    }
}

static PENDING: Mutex<Option<Warning>> = Mutex::new(None);

/// El aviso que la bandeja tiene que mostrar, si hay.
pub(crate) fn pending() -> Option<Warning> {
    PENDING.lock().ok().and_then(|pending| *pending)
}

/// «Ahora no», o ya se fue a liberar espacio: no vuelve hasta cruzar otro nivel.
pub(crate) fn dismiss() {
    if let Ok(mut pending) = PENDING.lock() {
        *pending = None;
    }
}

fn demo_free() -> Option<u64> {
    let gb: f64 = std::env::var("PILL_LOW_DISK_DEMO").ok()?.trim().replace(',', ".").parse().ok()?;
    Some((gb.max(0.0) * GB as f64) as u64)
}

/// Vigila en un hilo propio; la primera medición es al abrir.
pub(crate) fn spawn() {
    let started = std::thread::Builder::new().name("poco-disco".into()).spawn(|| {
        let demo = demo_free();
        let path = if demo.is_none() { crate::paths::file("low_disk.json") } else { None };
        let mut announced = path.as_deref().and_then(load);
        loop {
            let disk = match demo {
                Some(free) => Some(Room::same(free, 512 * GB)),
                None => crate::paths::atic_data_dir().and_then(|dir| super::disk_space(&dir)),
            };
            let mut next = announced;
            if let Ok(mut pending) = PENDING.lock() {
                (next, *pending) = check(announced, *pending, disk);
            }
            if next != announced {
                announced = next;
                if let Some(path) = &path {
                    save(path, announced);
                }
            }
            std::thread::sleep(EVERY);
        }
    });
    if let Err(error) = started {
        tracing::warn!(%error, "no arrancó el vigilante del disco");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: u64 = 500 * GB;

    fn run(free_gb: &[u64], total: u64) -> Vec<Option<Level>> {
        let mut announced = None;
        free_gb
            .iter()
            .map(|&gb| {
                let (next, warn) = decide(announced, Room::same(gb * GB, total));
                announced = next;
                warn
            })
            .collect()
    }

    #[test]
    fn avisa_una_vez_al_cruzar_cada_nivel() {
        use Level::{Critical, Low};
        assert_eq!(run(&[40, 9, 8, 2, 1], BIG), [None, Some(Low), None, Some(Critical), None]);
        // Directo a crítico: un solo aviso.
        assert_eq!(run(&[40, 1, 8], BIG), [None, Some(Critical), None]);
    }

    #[test]
    fn solo_repite_tras_recuperarse_con_holgura() {
        use Level::{Critical, Low};
        assert_eq!(run(&[9, 12, 9, 15, 9], BIG), [Some(Low), None, None, None, Some(Low)]);
        assert_eq!(run(&[2, 4, 2, 5, 2], BIG), [Some(Critical), None, None, None, Some(Critical)]);
    }

    #[test]
    fn en_un_disco_chico_avisa_mas_tarde() {
        use Level::{Critical, Low};
        assert_eq!(run(&[9, 5, 4, 2], 64 * GB), [None, None, Some(Low), Some(Critical)]);
        assert_eq!(run(&[4, 8, 4], 64 * GB), [Some(Low), None, Some(Low)]);
    }

    fn big(free_gb: u64) -> Option<Room> {
        Some(Room::same(free_gb * GB, BIG))
    }

    #[test]
    fn una_medicion_fallida_no_avisa_ni_olvida() {
        assert_eq!(check(None, None, None), (None, None));
        let pending = Some(Warning { level: Level::Low, free: 9 * GB });
        assert_eq!(check(Some(Level::Low), pending, None), (Some(Level::Low), pending));
    }

    #[test]
    fn el_aviso_pendiente_sigue_lo_que_queda() {
        let (announced, pending) = check(None, None, big(2));
        assert_eq!(pending, Some(Warning { level: Level::Critical, free: 2 * GB }));
        let (announced, pending) = check(announced, pending, big(8));
        assert_eq!(pending, Some(Warning { level: Level::Low, free: 8 * GB }));
        assert_eq!(check(announced, pending, big(20)), (None, None));
        // Contestado, no vuelve solo.
        assert_eq!(check(Some(Level::Low), None, big(8)), (Some(Level::Low), None));
    }

    #[test]
    fn lo_purgable_no_tapa_el_nivel_critico() {
        let room = Room { free: 6 * GB, available: 2 * GB, total: BIG };
        let (announced, pending) = check(None, None, Some(room));
        assert_eq!(announced, Some(Level::Critical));
        assert_eq!(pending, Some(Warning { level: Level::Critical, free: 2 * GB }));
    }

    #[test]
    fn con_mucho_purgable_no_hay_falso_aviso() {
        let room = Room { free: 60 * GB, available: 8 * GB, total: BIG };
        assert_eq!(check(None, None, Some(room)), (None, None));
    }

    #[test]
    fn al_abrir_de_nuevo_no_repite_el_aviso() {
        let dir = std::env::temp_dir().join(format!("atic-low-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("low_disk.json");
        assert_eq!(load(&path), None);
        save(&path, Some(Level::Low));
        assert_eq!(decide(load(&path), Room::same(8 * GB, BIG)), (Some(Level::Low), None));
        save(&path, None);
        assert_eq!(load(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
