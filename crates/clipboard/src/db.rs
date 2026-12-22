//! El historial en SQLite (`history.db3`, en la misma carpeta de los PNG).
//!
//! Sin tope de ítems, copiar algo toca una sola fila y quien muestra el
//! historial pide solo lo que va a pintar. Cada quien abre su conexión: en WAL
//! se lee mientras el watcher escribe.
//!
//! `history.json`, el formato anterior, no se borra: queda de respaldo y una
//! versión anterior de Atic lo sigue usando (`import_legacy`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, TransactionBehavior};

use crate::{fold, now_ms, parse_css_color, ClipboardItem, ClipboardKind, HISTORY_FILE};

pub const DB_FILE: &str = "history.db3";
/// Cuánto se recuerda lo borrado, para que el celular no lo traiga de vuelta.
const TOMBSTONE_MS: u64 = 90 * DAY_MS;
/// Un PNG sin dueño se borra recién pasado esto: puede estar recién escrito.
const ORPHAN_AGE: Duration = Duration::from_secs(24 * 3600);

pub const DAY_MS: u64 = 24 * 3600 * 1000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS items (
    id          TEXT PRIMARY KEY,
    image       INTEGER NOT NULL,
    strip       INTEGER NOT NULL,
    preview     TEXT NOT NULL,
    text        TEXT,
    image_path  TEXT,
    created_at  INTEGER NOT NULL,
    pinned      INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,
    source      TEXT NOT NULL,
    source_app  TEXT,
    folded      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS items_date ON items (created_at);
CREATE INDEX IF NOT EXISTS items_strip ON items (strip, created_at);
CREATE INDEX IF NOT EXISTS items_shelf ON items (strip, pinned, created_at);
CREATE INDEX IF NOT EXISTS items_pinned ON items (pinned, created_at);
CREATE INDEX IF NOT EXISTS items_fingerprint ON items (fingerprint);
CREATE TABLE IF NOT EXISTS deleted (key TEXT PRIMARY KEY, at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

const COLUMNS: &str =
    "id, image, preview, text, image_path, created_at, pinned, fingerprint, source, source_app";

/// Qué se pide del historial. Vacío: todo, del más nuevo al más viejo.
#[derive(Debug, Default, Clone, Copy)]
pub struct Query<'a> {
    /// `true`: la tira (imágenes y colores). `false`: la lista (textos).
    pub strip: Option<bool>,
    pub pinned: Option<bool>,
    pub image: Option<bool>,
    /// Palabras ya plegadas (`fold`) que el texto tiene que traer todas. Las
    /// imágenes pasan igual: lo que dicen lo sabe quien leyó su texto.
    pub words: &'a [String],
    pub pinned_first: bool,
}

/// Cuánto hay guardado.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub items: u64,
    pub pinned: u64,
    /// Lo que ocupa la carpeta del historial: la base y las imágenes.
    pub bytes: u64,
}

/// Lo que se sacó del historial, para que quien guarda cosas aparte de cada
/// ítem (miniaturas, texto leído) las borre también.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub id: String,
    pub image_path: Option<String>,
    pub fingerprint: String,
}

pub struct Store {
    conn: Connection,
    dir: PathBuf,
}

impl Store {
    /// La base de `dir`, creada si falta y con lo que haya en `history.json`.
    pub fn open(dir: &Path) -> rusqlite::Result<Self> {
        let _ = std::fs::create_dir_all(dir);
        Self::init(Connection::open(dir.join(DB_FILE))?, dir)
    }

    /// Sin archivo, para no dejar la app sin portapapeles si la base no abre.
    pub(crate) fn memory(dir: &Path) -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?, dir)
    }

    fn init(conn: Connection, dir: &Path) -> rusqlite::Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Lo borrado se pisa con ceros en vez de quedar en páginas libres.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(SCHEMA)?;
        let mut store = Self { conn, dir: dir.to_path_buf() };
        if let Err(error) = store.import_legacy() {
            tracing::warn!(%error, "portapapeles: no se pudo traer history.json");
        }
        Ok(store)
    }

    fn meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0))
            .optional()
    }

    fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
        conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)", [key, value])?;
        Ok(())
    }

    /// Trae lo de `history.json`: la primera vez, todo; después, solo lo más
    /// nuevo que lo ya traído (una versión anterior de Atic sigue escribiendo
    /// ahí), así lo que se borró aquí no vuelve. Si el archivo no se puede
    /// leer, se reintenta en la próxima apertura. Devuelve cuántos entraron.
    pub fn import_legacy(&mut self) -> rusqlite::Result<usize> {
        let path = self.dir.join(HISTORY_FILE);
        let Some(stamp) = file_stamp(&path) else {
            return Ok(0);
        };
        if self.meta("json_stamp")?.as_deref() == Some(stamp.as_str()) {
            return Ok(0);
        }
        let Some(items) = read_legacy(&path) else {
            tracing::warn!(archivo = %path.display(), "portapapeles: history.json ilegible");
            return Ok(0);
        };
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seen: Option<u64> = tx
            .query_row("SELECT value FROM meta WHERE key = 'json_newest'", [], |row| row.get::<_, String>(0))
            .optional()?
            .and_then(|value| value.parse().ok());
        let mut newest = seen.unwrap_or(0);
        let mut added = 0;
        // De atrás hacia adelante: con la misma fecha queda primero lo que el
        // JSON ponía primero.
        for item in items.iter().rev() {
            newest = newest.max(item.created_at_ms);
            if seen.is_some_and(|seen| item.created_at_ms <= seen) {
                continue;
            }
            // Lo que la versión anterior volvió a copiar solo sube.
            if seen.is_some()
                && tx.execute(
                    "UPDATE items SET created_at = ?2 WHERE fingerprint = ?1",
                    params![item.fingerprint, as_sql(item.created_at_ms)],
                )? > 0
            {
                continue;
            }
            added += insert(&tx, item)?;
        }
        Self::set_meta(&tx, "json_newest", &newest.to_string())?;
        Self::set_meta(&tx, "json_stamp", &stamp)?;
        tx.commit()?;
        Ok(added)
    }

    /// Saca de `history.json` lo que se borró: el respaldo no puede quedarse con
    /// lo que la persona quiso eliminar.
    fn scrub_legacy(&mut self, ids: &HashSet<&str>) -> rusqlite::Result<()> {
        // Primero lo nuevo que tenga, para no darlo por visto al reescribirlo.
        self.import_legacy()?;
        let path = self.dir.join(HISTORY_FILE);
        let Some(mut items) = read_legacy(&path) else {
            return Ok(());
        };
        let before = items.len();
        items.retain(|item| !ids.contains(item.id.as_str()));
        if items.len() == before {
            return Ok(());
        }
        let Ok(raw) = serde_json::to_string_pretty(&items) else {
            return Ok(());
        };
        if let Err(error) = atic_core::write_atomic_str(&path, &raw) {
            tracing::warn!(%error, "portapapeles: no se pudo actualizar history.json");
            return Ok(());
        }
        if let Some(stamp) = file_stamp(&path) {
            Self::set_meta(&self.conn, "json_stamp", &stamp)?;
        }
        Ok(())
    }

    /// Recorre lo que calza con `query` hasta que `each` diga que basta.
    pub fn scan(&self, query: &Query, mut each: impl FnMut(ClipboardItem) -> bool) -> rusqlite::Result<()> {
        let mut sql = format!("SELECT {COLUMNS} FROM items WHERE 1");
        let mut args: Vec<Value> = Vec::new();
        for (column, wanted) in [("strip", query.strip), ("pinned", query.pinned), ("image", query.image)] {
            if let Some(wanted) = wanted {
                sql.push_str(&format!(" AND {column} = ?"));
                args.push(Value::Integer(i64::from(wanted)));
            }
        }
        if !query.words.is_empty() {
            let all = vec!["instr(folded, ?) > 0"; query.words.len()].join(" AND ");
            sql.push_str(&format!(" AND (image = 1 OR ({all}))"));
            args.extend(query.words.iter().map(|word| Value::Text(word.clone())));
        }
        if query.pinned_first {
            sql.push_str(" ORDER BY pinned DESC, created_at DESC, rowid DESC");
        } else {
            sql.push_str(" ORDER BY created_at DESC, rowid DESC");
        }
        let mut statement = self.conn.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(args))?;
        while let Some(row) = rows.next()? {
            if !each(item_of(row)?) {
                break;
            }
        }
        Ok(())
    }

    /// Hasta `limit` ítems de `query`; vacío si la base no se puede leer.
    pub fn list(&self, query: &Query, limit: usize) -> Vec<ClipboardItem> {
        let mut items = Vec::new();
        if limit > 0 {
            let read = self.scan(query, |item| {
                items.push(item);
                items.len() < limit
            });
            if let Err(error) = read {
                tracing::warn!(%error, "portapapeles: no se pudo leer el historial");
            }
        }
        items
    }

    fn one(&self, filter: &str, value: &str) -> Option<ClipboardItem> {
        let sql = format!(
            "SELECT {COLUMNS} FROM items WHERE {filter} = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1"
        );
        self.conn
            .query_row(&sql, [value], item_of)
            .optional()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "portapapeles: no se pudo leer el historial");
                None
            })
    }

    pub fn get(&self, id: &str) -> Option<ClipboardItem> {
        self.one("id", id)
    }

    pub fn by_fingerprint(&self, fingerprint: &str) -> Option<ClipboardItem> {
        self.one("fingerprint", fingerprint)
    }

    /// El más nuevo.
    pub fn latest(&self) -> Option<ClipboardItem> {
        self.list(&Query::default(), 1).pop()
    }

    fn number(&self, sql: &str, args: impl rusqlite::Params) -> u64 {
        self.conn
            .query_row(sql, args, |row| row.get::<_, i64>(0))
            .map_or(0, |n| n.max(0) as u64)
    }

    pub fn stats(&self) -> Stats {
        let bytes = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.metadata().ok())
            .filter(|meta| meta.is_file())
            .map(|meta| meta.len())
            .sum();
        Stats {
            items: self.number("SELECT COUNT(*) FROM items", []),
            pinned: self.number("SELECT COUNT(*) FROM items WHERE pinned = 1", []),
            bytes,
        }
    }

    /// Cuántos se borrarían con un plazo: lo sin fijar copiado antes de `before`.
    pub fn count_unpinned_before(&self, before: u64) -> u64 {
        self.number("SELECT COUNT(*) FROM items WHERE pinned = 0 AND created_at < ?1", [as_sql(before)])
    }

    pub(crate) fn unpinned_before(&self, before: u64) -> rusqlite::Result<Vec<Removed>> {
        let mut statement = self
            .conn
            .prepare("SELECT id, image_path, fingerprint FROM items WHERE pinned = 0 AND created_at < ?1")?;
        let rows = statement.query_map([as_sql(before)], |row| {
            Ok(Removed { id: row.get(0)?, image_path: row.get(1)?, fingerprint: row.get(2)? })
        })?;
        rows.collect()
    }

    /// Las imágenes del historial: su archivo y su huella.
    pub fn images(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT image_path, fingerprint FROM items WHERE image_path IS NOT NULL")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// Suma un ítem. `false` si su id ya estaba.
    pub fn insert(&self, item: &ClipboardItem) -> rusqlite::Result<bool> {
        Ok(insert(&self.conn, item)? > 0)
    }

    /// Muchos de una sola vez (datos de prueba).
    pub fn insert_all(&mut self, items: impl IntoIterator<Item = ClipboardItem>) -> rusqlite::Result<usize> {
        let tx = self.conn.transaction()?;
        let mut added = 0;
        for item in items {
            added += insert(&tx, &item)?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Sube un ítem que se volvió a copiar.
    pub(crate) fn bump(&self, id: &str, created_at: u64, pinned: bool, image_path: Option<&str>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE items SET created_at = ?2, pinned = ?3, image_path = COALESCE(?4, image_path) WHERE id = ?1",
            params![id, as_sql(created_at), pinned, image_path],
        )?;
        Ok(())
    }

    pub(crate) fn set_pinned(&self, id: &str, pinned: bool) -> rusqlite::Result<bool> {
        Ok(self.conn.execute("UPDATE items SET pinned = ?2 WHERE id = ?1", params![id, pinned])? > 0)
    }

    /// Saca las filas (y lo que diga de ellas `history.json`) y recuerda que se
    /// borraron. Los archivos son de quien llama.
    pub(crate) fn remove(&mut self, removed: &[Removed]) -> rusqlite::Result<()> {
        let now = now_ms();
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut delete = tx.prepare("DELETE FROM items WHERE id = ?1")?;
            let mut remember = tx.prepare("INSERT OR REPLACE INTO deleted (key, at) VALUES (?1, ?2)")?;
            for item in removed {
                delete.execute([&item.id])?;
                remember.execute(params![format!("id:{}", item.id), as_sql(now)])?;
                remember.execute(params![format!("fp:{}", item.fingerprint), as_sql(now)])?;
            }
            tx.execute("DELETE FROM deleted WHERE at < ?1", [as_sql(now.saturating_sub(TOMBSTONE_MS))])?;
        }
        tx.commit()?;
        let ids = removed.iter().map(|item| item.id.as_str()).collect();
        // Las filas ya salieron: si falla el respaldo, igual hay que borrar los archivos.
        if let Err(error) = self.scrub_legacy(&ids) {
            tracing::warn!(%error, "portapapeles: no se pudo actualizar history.json");
        }
        Ok(())
    }

    /// ¿Se borró aquí después de copiado? Entonces quien lo trae viene atrasado.
    pub(crate) fn was_deleted(&self, item: &ClipboardItem) -> bool {
        self.number(
            "SELECT COUNT(*) FROM deleted WHERE key IN (?1, ?2) AND at >= ?3",
            params![format!("id:{}", item.id), format!("fp:{}", item.fingerprint), as_sql(item.created_at_ms)],
        ) > 0
    }

    /// Borra los `img-*.png` de la carpeta que ya nadie apunta (ni la base ni
    /// `history.json`) y tienen más de un día. Ante la duda no borra nada.
    pub fn sweep_orphans(&self) -> usize {
        let json = self.dir.join(HISTORY_FILE);
        let legacy = match (json.is_file(), read_legacy(&json)) {
            (false, _) => Vec::new(),
            (true, Some(items)) => items,
            (true, None) => return 0,
        };
        let Ok(images) = self.images() else {
            return 0;
        };
        // Una base vacía puede ser una base recién creada sobre una carpeta con
        // historia: no es motivo para borrar.
        if self.number("SELECT COUNT(*) FROM items", []) == 0 {
            return 0;
        }
        let name = |path: &str| Path::new(path).file_name().map(|name| name.to_os_string());
        let used: HashSet<_> = images
            .iter()
            .filter_map(|(path, _)| name(path))
            .chain(legacy.iter().filter_map(|item| item.image_path.as_deref().and_then(name)))
            .collect();
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let file = entry.file_name();
            let Some(text) = file.to_str() else {
                continue;
            };
            if !(text.starts_with("img-") && text.ends_with(".png")) || used.contains(&file) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > ORPHAN_AGE);
            if old && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        removed
    }
}

/// SQLite guarda enteros con signo.
fn as_sql(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

fn insert(conn: &Connection, item: &ClipboardItem) -> rusqlite::Result<usize> {
    let image = item.kind == ClipboardKind::Image;
    let body = item.text.as_deref().unwrap_or(&item.preview);
    let strip = image || parse_css_color(body).is_some();
    let mut statement = conn.prepare_cached(
        "INSERT OR IGNORE INTO items (id, image, strip, preview, text, image_path, created_at, pinned,
             fingerprint, source, source_app, folded)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?;
    statement.execute(params![
        item.id,
        image,
        strip,
        item.preview,
        item.text,
        item.image_path,
        as_sql(item.created_at_ms),
        item.pinned,
        item.fingerprint,
        item.source,
        item.source_app,
        fold(body),
    ])
}

fn item_of(row: &Row) -> rusqlite::Result<ClipboardItem> {
    Ok(ClipboardItem {
        id: row.get(0)?,
        kind: if row.get(1)? { ClipboardKind::Image } else { ClipboardKind::Text },
        preview: row.get(2)?,
        text: row.get(3)?,
        image_path: row.get(4)?,
        created_at_ms: row.get::<_, i64>(5)?.max(0) as u64,
        pinned: row.get(6)?,
        fingerprint: row.get(7)?,
        source: row.get(8)?,
        source_app: row.get(9)?,
    })
}

fn file_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok().and_then(|at: SystemTime| at.duration_since(UNIX_EPOCH).ok())?;
    Some(format!("{}:{}", modified.as_nanos(), meta.len()))
}

fn read_legacy(path: &Path) -> Option<Vec<ClipboardItem>> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}
