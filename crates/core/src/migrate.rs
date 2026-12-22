//! Stub de los tipos del traspaso de reuniones: solo lo que necesita atic-kvm
//! para compilar. El módulo de verdad lo reemplaza al juntar las ramas.

use serde::{Deserialize, Serialize};

use crate::models::Recording;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Item {
    pub recording: Recording,
    pub files: Vec<FileInfo>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Want {
    pub id: String,
    pub files: Vec<String>,
}
