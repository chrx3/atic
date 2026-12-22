use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::db::{Query, Removed, Stats, Store, DAY_MS, DB_FILE};
use crate::{now_ms, ClipboardItem};

/// Una captura recién copiada al portapapeles, esperando que el watcher la vea.
///
/// No se puede resolver esto con `suppress_until`: la imagen se queda en el
/// portapapeles indefinidamente, así que una ventana de tiempo solo retrasa el
/// duplicado hasta que expira. Y tampoco sirve precalcular el fingerprint de
/// contenido: el round-trip por el DIB de Windows no garantiza los mismos
/// bytes. Lo que sí sabemos con certeza son las dimensiones.
pub struct PendingCapture {
    /// `capture:<id>` — la identidad que ya quedó en el historial.
    pub fingerprint: String,
    pub width: usize,
    pub height: usize,
    pub at: SystemTime,
}

/// Cuánto vale la pena esperar a que el watcher vea nuestra propia captura.
const PENDING_CAPTURE_TTL: Duration = Duration::from_secs(10);

impl PendingCapture {
    pub fn is_fresh(&self) -> bool {
        self.at
            .elapsed()
            .is_ok_and(|age| age < PENDING_CAPTURE_TTL)
    }

    /// ¿El watcher acaba de ver la imagen que nosotros mismos pusimos?
    pub fn matches(&self, width: usize, height: usize) -> bool {
        self.is_fresh() && self.width == width && self.height == height
    }
}

/// El historial del watcher y del celular: la base y lo que solo vale mientras
/// la app corre. Quien solo muestra abre su propio `Store`.
pub struct History {
    store: Store,
    pub last_fingerprint: Option<String>,
    /// Evita re-capturar lo que nosotros mismos pegamos.
    pub suppress_until: Option<SystemTime>,
    /// Ítems borrados a mano: el SO puede seguir teniendo el mismo contenido
    /// en el portapapeles; sin esto el watcher los re-ingiere al instante.
    pub deleted_fingerprints: HashSet<String>,
    /// La captura que acabamos de poner en el portapapeles, para que el watcher
    /// la reconozca como tal en vez de grabar una copia paralela.
    pub pending_capture: Option<PendingCapture>,
    /// El plazo vigente (0: nunca), para no traer del celular lo ya vencido.
    retention_days: u32,
    on_removed: Option<OnRemoved>,
}

type OnRemoved = Box<dyn Fn(&[Removed]) + Send>;

impl History {
    /// El historial guardado en `dir`.
    pub fn load(dir: &Path) -> Self {
        let store = open_or_recover(dir);
        let last = store.latest().map(|item| item.fingerprint);
        Self {
            store,
            last_fingerprint: last,
            suppress_until: None,
            // Las capturas descartadas sí sobreviven al reinicio: el PNG sigue en
            // la carpeta de capturas, así que sin esto el backfill las resucita
            // en cada arranque.
            deleted_fingerprints: load_dismissed_captures(dir),
            pending_capture: None,
            retention_days: 0,
            on_removed: None,
        }
    }

    /// Avisa de cada ítem que sale del historial (borrado, vencido o vaciado).
    pub fn on_removed(&mut self, hook: impl Fn(&[Removed]) + Send + 'static) {
        self.on_removed = Some(Box::new(hook));
    }

    /// El más nuevo.
    pub fn latest(&self) -> Option<ClipboardItem> {
        self.store.latest()
    }

    /// El ítem con ese id o, si no está, con ese contenido.
    pub fn find(&self, id: &str, fingerprint: Option<&str>) -> Option<ClipboardItem> {
        self.store.get(id).or_else(|| self.store.by_fingerprint(fingerprint?))
    }

    pub fn stats(&self) -> Stats {
        self.store.stats()
    }

    /// Suma lo recién copiado; si ya estaba, lo sube. `true` si quedó arriba
    /// como algo nuevo. El PNG que el watcher escribió para algo que no entra
    /// se borra (nunca el del ítem que ya estaba).
    pub fn push_item(&mut self, dir: &Path, mut item: ClipboardItem) -> bool {
        let existing = self.store.by_fingerprint(&item.fingerprint);
        let kept = existing.as_ref().and_then(|existing| existing.image_path.as_deref());
        if self.deleted_fingerprints.contains(&item.fingerprint)
            || self.last_fingerprint.as_ref() == Some(&item.fingerprint)
        {
            discard_image(dir, &item, kept);
            return false;
        }
        // Contenido nuevo distinto al borrado: ya se puede volver a capturar
        // el mismo fingerprint si el usuario lo copia otra vez más adelante.
        //
        // Las capturas se salvan de la limpieza. El razonamiento de arriba es «el
        // usuario lo volvió a copiar a propósito», y para una captura eso no
        // aplica: nadie la vuelve a copiar, la relee el listado desde el
        // directorio. Sin esta excepción, borrar una captura duraba hasta la
        // siguiente copia de cualquier cosa y después reaparecía sola.
        self.deleted_fingerprints
            .retain(|f| f.starts_with("capture:"));
        let was_on_top = self.store.latest().is_some_and(|top| top.fingerprint == item.fingerprint);
        let stored = match &existing {
            Some(existing) => {
                // Si el archivo del que ya estaba se perdió, sirve el recién escrito.
                let lost = existing.image_path.as_deref().is_some_and(|path| !Path::new(path).is_file());
                let replacement = item.image_path.as_deref().filter(|_| lost);
                if !lost {
                    discard_image(dir, &item, kept);
                }
                self.store.bump(&existing.id, item.created_at_ms, existing.pinned || item.pinned, replacement)
            }
            None => {
                if item.source.is_empty() {
                    item.source = "watcher".into();
                }
                self.store.insert(&item).map(|_| ())
            }
        };
        if let Err(error) = stored {
            tracing::warn!(%error, "portapapeles: no se pudo guardar lo copiado");
            if existing.is_none() {
                discard_image(dir, &item, None);
            }
            return false;
        }
        self.last_fingerprint = Some(item.fingerprint);
        !was_on_top
    }

    /// Fija o suelta un ítem. `false` si no está.
    pub fn set_pinned(&mut self, _dir: &Path, id: &str, pinned: bool) -> bool {
        self.store.set_pinned(id, pinned).unwrap_or_else(|error| {
            tracing::warn!(%error, "portapapeles: no se pudo fijar");
            false
        })
    }

    /// Saca un ítem: no vuelve aunque siga en el portapapeles, y su PNG (si es
    /// del historial) se borra. `None` si no está.
    pub fn delete(&mut self, dir: &Path, id: &str) -> Option<ClipboardItem> {
        let item = self.store.get(id)?;
        self.forget_by_hand(dir, std::slice::from_ref(&item));
        Some(item)
    }

    /// Borra por id lo que se borró en el celular. Devuelve cuántos.
    pub fn delete_ids(&mut self, dir: &Path, ids: &[String]) -> usize {
        let items: Vec<_> = ids.iter().filter_map(|id| self.store.get(id)).collect();
        self.forget_by_hand(dir, &items)
    }

    fn forget_by_hand(&mut self, dir: &Path, items: &[ClipboardItem]) -> usize {
        if items.is_empty() {
            return 0;
        }
        let mut captures = false;
        for item in items {
            self.deleted_fingerprints.insert(item.fingerprint.clone());
            captures |= item.fingerprint.starts_with("capture:");
        }
        if captures {
            save_dismissed_captures(dir, &self.deleted_fingerprints);
        }
        // Evita carrera con la vuelta inmediata del watcher.
        self.suppress_until = Some(SystemTime::now() + Duration::from_millis(1200));
        let count = self.remove(
            dir,
            items
                .iter()
                .map(|item| Removed {
                    id: item.id.clone(),
                    image_path: item.image_path.clone(),
                    fingerprint: item.fingerprint.clone(),
                })
                .collect(),
        );
        if items.iter().any(|item| self.last_fingerprint.as_ref() == Some(&item.fingerprint)) {
            self.last_fingerprint = self.store.latest().map(|item| item.fingerprint);
        }
        count
    }

    fn remove(&mut self, dir: &Path, removed: Vec<Removed>) -> usize {
        if removed.is_empty() {
            return 0;
        }
        if let Err(error) = self.store.remove(&removed) {
            tracing::warn!(%error, "portapapeles: no se pudo borrar del historial");
            return 0;
        }
        for path in removed.iter().filter_map(|item| item.image_path.as_deref()) {
            let path = Path::new(path);
            if path.starts_with(dir) {
                let _ = std::fs::remove_file(path);
            }
        }
        if let Some(hook) = &self.on_removed {
            hook(&removed);
        }
        removed.len()
    }

    /// Aplica «borrar lo copiado después de `days` días» (0: nunca). Lo fijado
    /// se queda. Devuelve cuántos se borraron.
    pub fn apply_retention(&mut self, dir: &Path, days: u32) -> usize {
        self.retention_days = days;
        if days == 0 {
            return 0;
        }
        self.purge(dir, retention_cutoff(days, now_ms()))
    }

    /// Vacía el historial; lo fijado se queda. Devuelve cuántos se borraron.
    pub fn clear(&mut self, dir: &Path) -> usize {
        self.purge(dir, u64::MAX)
    }

    /// `last_fingerprint` no se toca: lo vencido o vaciado que siga en el
    /// portapapeles no vuelve a entrar.
    fn purge(&mut self, dir: &Path, before: u64) -> usize {
        match self.store.unpinned_before(before) {
            Ok(removed) => self.remove(dir, removed),
            Err(error) => {
                tracing::warn!(%error, "portapapeles: no se pudo mirar lo vencido");
                0
            }
        }
    }

    /// Textos e imágenes, fijados primero y después del más nuevo al más
    /// viejo (lo que se le muestra al celular).
    pub fn recent(&self, limit: usize) -> Vec<ClipboardItem> {
        let query = Query { pinned_first: true, ..Query::default() };
        let mut items = Vec::new();
        if limit == 0 {
            return items;
        }
        let read = self.store.scan(&query, |item| {
            let usable = match item.kind {
                crate::ClipboardKind::Text => item.text.is_some(),
                crate::ClipboardKind::Image => item.image_path.is_some(),
            };
            if usable {
                items.push(item);
            }
            items.len() < limit
        });
        if let Err(error) = read {
            tracing::warn!(%error, "portapapeles: no se pudo leer el historial");
        }
        items
    }

    /// Un texto que trae el celular, con su id. `false` si ya estaba.
    pub fn import_text(&mut self, _dir: &Path, id: &str, text: &str, created_at_ms: u64, pinned: bool) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.insert_imported(ClipboardItem {
            id: id.to_string(),
            kind: crate::ClipboardKind::Text,
            preview: trimmed.chars().take(120).collect(),
            text: Some(trimmed.to_string()),
            image_path: None,
            created_at_ms,
            pinned,
            fingerprint: crate::fingerprint_text(trimmed),
            source: "phone".into(),
            source_app: None,
        })
    }

    /// Una imagen que trae el celular (PNG o JPEG), guardada como PNG en
    /// `dir`. `Ok(false)` si ya estaba.
    pub fn import_image(
        &mut self,
        dir: &Path,
        id: &str,
        data: &[u8],
        created_at_ms: u64,
        pinned: bool,
        label: fn(usize, usize) -> String,
    ) -> Result<bool, String> {
        let rgba = image::load_from_memory(data).map_err(|e| e.to_string())?.to_rgba8();
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        let fingerprint = crate::fingerprint_image(rgba.as_raw(), w, h);
        if self.find(id, Some(&fingerprint)).is_some() {
            return Ok(false);
        }
        let png = crate::encode_png_rgba(rgba.as_raw(), w, h)?;
        if png.len() > crate::MAX_IMAGE_BYTES {
            return Err("PNG demasiado grande".into());
        }
        let path = dir.join(format!("img-{id}.png"));
        std::fs::write(&path, &png).map_err(|e| e.to_string())?;
        let added = self.insert_imported(ClipboardItem {
            id: id.to_string(),
            kind: crate::ClipboardKind::Image,
            preview: label(w, h),
            text: None,
            image_path: Some(path.to_string_lossy().into_owned()),
            created_at_ms,
            pinned,
            fingerprint,
            source: "phone".into(),
            source_app: None,
        });
        if !added {
            let _ = std::fs::remove_file(&path);
        }
        Ok(added)
    }

    /// Suma al historial un ítem que trae el celular (de otro PC o del propio
    /// celular) con su id, sin tocar el portapapeles del sistema. Va en su lugar
    /// por fecha, no arriba de todo. `false` si ya estaba (por id o por
    /// contenido), si aquí se borró o si ya venció.
    fn insert_imported(&mut self, item: ClipboardItem) -> bool {
        let expired = !item.pinned
            && self.retention_days > 0
            && item.created_at_ms < retention_cutoff(self.retention_days, now_ms());
        if expired
            || self.deleted_fingerprints.contains(&item.fingerprint)
            || self.find(&item.id, Some(&item.fingerprint)).is_some()
            || self.store.was_deleted(&item)
        {
            return false;
        }
        self.store.insert(&item).unwrap_or_else(|error| {
            tracing::warn!(%error, "portapapeles: no se pudo sumar lo del celular");
            false
        })
    }
}

/// Lo copiado antes de este momento vence con un plazo de `days` días.
pub fn retention_cutoff(days: u32, now: u64) -> u64 {
    now.saturating_sub(u64::from(days) * DAY_MS)
}

/// El PNG recién escrito de algo que no entra al historial; `keep` es el del
/// ítem que ya estaba y no se toca.
fn discard_image(dir: &Path, item: &ClipboardItem, keep: Option<&str>) {
    let Some(path) = item.image_path.as_deref().filter(|path| keep != Some(path)) else {
        return;
    };
    let path = Path::new(path);
    let ours = path.starts_with(dir)
        && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("img-"));
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

/// La base de `dir`. Una dañada se aparta (no se borra) y se parte de nuevo con
/// lo que haya en `history.json`; si ni así, en memoria hasta el próximo arranque.
fn open_or_recover(dir: &Path) -> Store {
    let error = match Store::open(dir) {
        Ok(store) => return store,
        Err(error) => error,
    };
    tracing::error!(%error, "portapapeles: no se pudo abrir el historial");
    let damaged = matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    );
    if damaged {
        let db = dir.join(DB_FILE);
        if std::fs::rename(&db, dir.join(format!("{DB_FILE}.roto-{}", now_ms()))).is_ok() {
            let _ = std::fs::remove_file(dir.join(format!("{DB_FILE}-wal")));
            let _ = std::fs::remove_file(dir.join(format!("{DB_FILE}-shm")));
            if let Ok(store) = Store::open(dir) {
                return store;
            }
        }
    }
    Store::memory(dir).expect("una base en memoria siempre abre")
}

fn dismissed_path(dir: &Path) -> PathBuf {
    dir.join("dismissed-captures.json")
}

/// Capturas que el usuario sacó del historial, entre arranques.
///
/// Va aparte porque no es una lista de ítems sino de ausencias: el PNG sigue
/// existiendo en la carpeta de capturas —es del gestor de capturas, el
/// clipboard no debe borrarlo— y el backfill lo encontraría de nuevo en cada
/// listado.
pub fn load_dismissed_captures(dir: &Path) -> HashSet<String> {
    std::fs::read_to_string(dismissed_path(dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<HashSet<String>>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_dismissed_captures(dir: &Path, fingerprints: &HashSet<String>) {
    let captures: HashSet<&String> = fingerprints
        .iter()
        .filter(|f| f.starts_with("capture:"))
        .collect();
    if let Ok(raw) = serde_json::to_string(&captures) {
        let _ = atic_core::write_atomic_str(&dismissed_path(dir), &raw);
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
