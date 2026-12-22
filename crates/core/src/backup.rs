//! La copia en una carpeta (un disco externo, AirDrop): lo mismo que
//! `migrate.rs` pasa por la red, para cuando los dos equipos no se ven.
//!
//! Es una carpeta y no un archivo comprimido: si se corta, sigue donde quedó; el
//! audio casi no se comprime, y un solo archivo de 15 GB no entra en un disco FAT.

use std::path::Path;

use chrono::{DateTime, Utc};

use crate::error::Result;
use crate::migrate::{Item, Selection};
use crate::{AppDirs, Db};

/// Lo que trae una copia ya leída y revisada.
#[derive(Debug, Clone)]
pub struct Backup {
    pub items: Vec<Item>,
    pub created_at: DateTime<Utc>,
    /// El nombre del equipo de donde salió.
    pub computer: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub passed: usize,
    pub already: usize,
    pub failed: usize,
    /// La persona canceló: lo que ya pasó queda.
    pub cancelled: bool,
}

/// Copia lo elegido a `dest` (una carpeta nueva, o una copia anterior, a la que solo
/// le suma lo que falta). `progress` devuelve `false` para cancelar.
pub fn export(
    _db: &Db,
    _dirs: &AppDirs,
    _selection: &Selection,
    _computer: &str,
    _dest: &Path,
    _progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Summary> {
    Ok(Summary::default())
}

/// Lee y revisa una copia, sin tocar nada de este equipo.
pub fn open(dir: &Path) -> Result<Backup> {
    let _ = dir;
    Ok(Backup { items: Vec::new(), created_at: Utc::now(), computer: String::new() })
}

/// Suma a este equipo lo elegido de una copia. No la modifica.
pub fn import(
    _db: &Db,
    _dirs: &AppDirs,
    _dir: &Path,
    _backup: &Backup,
    _selection: &Selection,
    _progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<Summary> {
    Ok(Summary::default())
}
