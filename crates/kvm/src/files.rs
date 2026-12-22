//! Archivos y carpetas entre los dos equipos, cada envío por su propia
//! corriente de un solo sentido: un archivo grande no frena el mouse ni el
//! teclado, que van por la corriente de mensajes.
//!
//! La corriente lleva un [`Offer`] encuadrado como cualquier mensaje y detrás
//! los bytes de cada archivo, en el orden de la lista. Las rutas viajan
//! relativas y con `/`; quien recibe las revisa (nada de `..`, de rutas
//! absolutas ni de nombres que su sistema no acepte) antes de escribir.

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use iroh::endpoint::{Connection, RecvStream};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::proto::{read_frame, write_frame};

/// Para qué se mandan: decide dónde quedan en el otro equipo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Se copiaron: quedan en una carpeta de Atic y en el portapapeles del otro, listos para pegar.
    Clipboard,
    /// Se arrastraron al borde (o se mandaron): quedan en Descargas.
    Drop,
    /// Los archivos de una reunión que se pasa a este equipo: quedan en una
    /// carpeta nueva dentro de la que abrió quien recibe
    /// ([`crate::Service::migrate_accept`]), sin marca de descarga (son datos de
    /// Atic). Solo a quien anunció [`CAP_MIGRATE`](crate::proto::CAP_MIGRATE).
    Migration,
}

/// De qué traspaso y de qué reunión son los archivos de un envío.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrateRef {
    pub session: u64,
    /// El id de la reunión: solo se devuelve en los avisos, jamás es una ruta.
    pub item: String,
}

/// Lo más largo del id de reunión que se acepta.
pub(crate) const MAX_ITEM_ID: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Relativa a la carpeta de destino, con `/`. La primera parte es el nombre de lo que se mandó.
    pub path: String,
    /// Las carpetas van solas (también las vacías); sus archivos, aparte.
    pub dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub purpose: Purpose,
    pub entries: Vec<Entry>,
    /// El identificador del envío en el protocolo `xfer2` (aleatorio, distinto
    /// de cero): con él el receptor reconoce un envío a medias del mismo
    /// equipo y contesta con el avance que ya tiene. Un `Offer` de una versión
    /// anterior llega sin este campo, con `id` 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id: u64,
    /// El `seq` del portapapeles de que trata este envío (solo los copiados):
    /// viaja aquí adentro en vez de en un `ClipMeta` aparte, para que un
    /// archivo que no se manda no deje un aviso huérfano que se le pegue al
    /// envío siguiente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_seq: Option<u64>,
    /// Solo con [`Purpose::Migration`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrate: Option<MigrateRef>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Lo que el receptor contesta por la otra mitad de la corriente bidi de un
/// envío `xfer2` ([`CAP_XFER2`](crate::proto::CAP_XFER2)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum XferMsg {
    /// Lo primero: desde qué byte global (sobre la concatenación de los
    /// archivos, en orden) hay que seguir mandando; 0 si es un envío nuevo.
    Resume { offset: u64 },
    /// El avance del receptor, cada ~250 ms.
    Progress { have: u64 },
    /// Todo recibido y guardado (con flush): el emisor recién ahí da el envío
    /// por terminado.
    Ack { have: u64 },
    /// El receptor cancela el envío (y cierra su lectura con [`XFER_CANCELLED`]).
    Cancel,
    /// El que manda esto no puede seguir (disco lleno, el archivo de origen
    /// cambió…): el otro termina al tiro, borra lo parcial y avisa la falla
    /// en vez de esperar como si se hubiera cortado el enlace.
    Failed { reason: String },
    /// De una versión más nueva: no se entiende y se ignora.
    #[serde(other)]
    Other,
}

/// El código con que se resetea/cierra una corriente de envío cancelada: así
/// el otro lado distingue «cancelado» de «se cortó».
pub const XFER_CANCELLED: u32 = 20;
/// El código con que se para la lectura de una corriente que falló de verdad
/// ([`XferMsg::Failed`]): el otro lado no debe tratarlo como un corte a
/// reintentar.
pub const XFER_FAILED: u32 = 21;

impl Offer {
    pub fn total(&self) -> u64 {
        // Saturada: con tamaños ajenos enormes la suma común desborda (y en
        // release se escaparía del tope `MAX_TOTAL`).
        self.entries.iter().fold(0u64, |acc, e| acc.saturating_add(e.size))
    }
}

/// Los tramos que faltan mandar desde el byte global `offset` (sobre la
/// concatenación de los archivos, en el orden de la lista): por cada archivo
/// que sigue, su índice en `entries`, desde qué byte de ese archivo y cuántos
/// bytes. Es lo que el emisor manda tras un `Resume` de `xfer2` (y lo que el
/// receptor espera recibir, en el mismo orden).
pub fn tramos_desde(entries: &[Entry], offset: u64) -> Vec<(usize, u64, u64)> {
    let mut tramos = Vec::new();
    let mut global: u64 = 0;
    for (i, entry) in entries.iter().enumerate() {
        if entry.dir || entry.size == 0 {
            continue;
        }
        let start = global;
        global = global.saturating_add(entry.size);
        if global <= offset {
            continue;
        }
        let from = offset.saturating_sub(start).min(entry.size);
        tramos.push((i, from, entry.size - from));
    }
    tramos
}

/// Lo más que se manda de una vez.
pub const MAX_TOTAL: u64 = 20 * 1024 * 1024 * 1024;
pub(crate) const MAX_ENTRIES: usize = 20_000;
pub(crate) const CHUNK: usize = 256 * 1024;

/// La lista de lo que se manda: cada raíz con su nombre y, si es carpeta, todo lo de dentro.
pub fn collect(roots: &[PathBuf], purpose: Purpose) -> Result<(Offer, Vec<PathBuf>)> {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for root in roots {
        let name = root.file_name().and_then(|n| n.to_str()).context("un archivo sin nombre")?.to_string();
        walk(root, &name, &mut entries, &mut sources)?;
    }
    let offer = Offer { purpose, entries, id: 0, clip_seq: None, migrate: None };
    if offer.entries.len() > MAX_ENTRIES {
        bail!("son más de {MAX_ENTRIES} archivos");
    }
    if offer.total() > MAX_TOTAL {
        bail!("pasa de {} GB", MAX_TOTAL >> 30);
    }
    Ok((offer, sources))
}

fn walk(path: &Path, rel: &str, entries: &mut Vec<Entry>, sources: &mut Vec<PathBuf>) -> Result<()> {
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("no se pudo leer {}", path.display()))?;
    if meta.file_type().is_symlink() {
        // Los enlaces no se siguen: podrían apuntar fuera o en círculo.
        return Ok(());
    }
    if meta.is_dir() {
        entries.push(Entry { path: rel.to_string(), dir: true, size: 0 });
        let mut children: Vec<_> = std::fs::read_dir(path)?.filter_map(|e| e.ok()).collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let Some(name) = child.file_name().to_str().map(str::to_string) else { continue };
            // Lo que el sistema deja de recuerdo (.DS_Store, Thumbs.db) no vale la pena.
            if name == ".DS_Store" || name.eq_ignore_ascii_case("Thumbs.db") {
                continue;
            }
            walk(&child.path(), &format!("{rel}/{name}"), entries, sources)?;
            if entries.len() > MAX_ENTRIES {
                bail!("son más de {MAX_ENTRIES} archivos");
            }
        }
    } else {
        entries.push(Entry { path: rel.to_string(), dir: false, size: meta.len() });
        sources.push(path.to_path_buf());
    }
    Ok(())
}

/// La huella de un archivo de origen al momento de listarlo: tamaño y fecha
/// de modificación. Un envío `xfer2` la compara antes de cada intento (y al
/// leer): si el archivo cambió entre el comienzo y la reanudación, no se
/// mezclan versiones ni se rellena con ceros, se falla.
pub(crate) fn source_fingerprint(path: &Path) -> (u64, Option<std::time::SystemTime>) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => (meta.len(), meta.modified().ok()),
        Err(_) => (0, None),
    }
}

/// Reserva una raíz en `dir` creándola de forma exclusiva: devuelve el nombre
/// elegido y su ruta ya creada (una carpeta vacía o un archivo vacío). Dos
/// envíos simultáneos con el mismo nombre no pueden quedarse con el mismo:
/// el que llega segundo prueba el siguiente nombre. Lo que este envío borre
/// al cancelar son solo raíces que él mismo creó aquí.
pub(crate) fn reserve_root(dir: &Path, name: &str, is_dir: bool) -> std::io::Result<(String, PathBuf)> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let candidatos = std::iter::once(name.to_string()).chain((2u64..).map(|n| format!("{stem} ({n}){ext}")));
    for candidate in candidatos {
        let path = dir.join(&candidate);
        let created = if is_dir {
            std::fs::create_dir(&path).map(|()| ())
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map(|_| ())
        };
        match created {
            Ok(()) => return Ok((candidate, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("siempre hay un nombre libre")
}

/// Manda lo de [`collect`] por una corriente nueva de `conn`.
pub async fn send(conn: &Connection, offer: &Offer, sources: &[PathBuf]) -> Result<()> {
    let mut stream = conn.open_uni().await.context("no se pudo abrir la corriente")?;
    write_frame(&mut stream, offer).await?;
    let mut buf = vec![0u8; CHUNK];
    let files = offer.entries.iter().filter(|e| !e.dir);
    for (entry, source) in files.zip(sources) {
        let mut file = tokio::fs::File::open(source).await.with_context(|| format!("no se pudo abrir {}", source.display()))?;
        // Se manda lo que se anunció, ni más ni menos, aunque el archivo cambie mientras tanto.
        let mut left = entry.size;
        while left > 0 {
            let want = (left as usize).min(CHUNK);
            let n = file.read(&mut buf[..want]).await?;
            if n == 0 {
                buf[..want].fill(0);
                stream.write_all(&buf[..want]).await?;
                left -= want as u64;
                continue;
            }
            stream.write_all(&buf[..n]).await?;
            left -= n as u64;
        }
    }
    stream.finish().context("no se pudo cerrar la corriente")?;
    let _ = stream.stopped().await;
    Ok(())
}

/// Recibe un envío. `dest` decide la carpeta según el propósito. Devuelve el
/// propósito y las raíces escritas (lo que se mandó, ya en este equipo).
pub async fn receive(mut stream: RecvStream, dest: impl FnOnce(Purpose) -> Result<PathBuf>) -> Result<(Purpose, Vec<PathBuf>)> {
    let offer: Offer = read_frame(&mut stream).await?.context("envío vacío")?;
    receive_offer(stream, offer, dest).await
}

/// Como [`receive`], con el [`Offer`] ya leído: para cuando hay que mirar la
/// corriente antes de saber si es de archivos.
pub async fn receive_offer(mut stream: RecvStream, offer: Offer, dest: impl FnOnce(Purpose) -> Result<PathBuf>) -> Result<(Purpose, Vec<PathBuf>)> {
    let mut roots = Vec::new();
    if offer.entries.len() > MAX_ENTRIES || offer.total() > MAX_TOTAL {
        bail!("envío demasiado grande");
    }
    let received = write_received(&mut stream, offer, dest, &mut roots).await;
    // También si se cortó a medias: lo que alcanzó a llegar queda marcado.
    quarantine(&roots).await;
    Ok((received?, roots))
}

async fn write_received(stream: &mut RecvStream, offer: Offer, dest: impl FnOnce(Purpose) -> Result<PathBuf>, roots: &mut Vec<PathBuf>) -> Result<Purpose> {
    let base = dest(offer.purpose)?;
    std::fs::create_dir_all(&base)?;
    // Cada raíz con un nombre libre en el destino («foto (2).png» si ya hay una).
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    for entry in &offer.entries {
        let parts = safe_parts(&entry.path).with_context(|| format!("ruta inválida: {}", entry.path))?;
        let first = &parts[0];
        let root_name = match renames.iter().find(|(from, _)| from == first) {
            Some((_, to)) => to.clone(),
            None => {
                // Reserva exclusiva: otro envío simultáneo con el mismo
                // nombre prueba el siguiente, no comparte este.
                let (free, reserved) = reserve_root(&base, first, entry.dir || parts.len() > 1).with_context(|| format!("no se pudo crear {}", base.join(first).display()))?;
                renames.push((first.clone(), free.clone()));
                roots.push(reserved);
                free
            }
        };
        let mut path = base.join(root_name);
        for part in &parts[1..] {
            path.push(part);
        }
        if entry.dir {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = tokio::fs::File::create(&path).await.with_context(|| format!("no se pudo crear {}", path.display()))?;
        mark_downloaded(&path);
        let mut left = entry.size;
        while left > 0 {
            let want = (left as usize).min(CHUNK);
            stream.read_exact(&mut buf[..want]).await.context("el envío se cortó")?;
            file.write_all(&buf[..want]).await?;
            left -= want as u64;
        }
        file.flush().await?;
    }
    Ok(offer.purpose)
}

/// Lo que llega del otro equipo viene de afuera: Windows (SmartScreen) avisa
/// antes de abrirlo, como con lo que baja el navegador. Va apenas se crea el
/// archivo, para que también quede marcado uno que llegó a medias.
pub(crate) fn mark_downloaded(file: &Path) {
    #[cfg(windows)]
    {
        let mut zone = file.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        let _ = std::fs::write(zone, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    let _ = file;
}

/// Lo mismo en macOS (Gatekeeper): la cuarentena de todo lo recibido, de una
/// vez por cada raíz (un `xattr` por archivo sería muy lento con miles).
pub(crate) async fn quarantine(roots: &[PathBuf]) {
    #[cfg(target_os = "macos")]
    {
        if roots.is_empty() {
            return;
        }
        let roots = roots.to_vec();
        let _ = tokio::task::spawn_blocking(move || {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let _ = std::process::Command::new("/usr/bin/xattr")
                .args(["-r", "-w", "com.apple.quarantine"])
                .arg(format!("0081;{:x};Atic;", now.as_secs()))
                .args(roots)
                .stderr(std::process::Stdio::null())
                .status();
        })
        .await;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = roots;
}

/// Las partes de una ruta relativa, si todas son nombres normales y válidos aquí.
pub(crate) fn safe_parts(path: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = path.split('/').map(str::to_string).collect();
    let ok = !parts.is_empty()
        && parts.iter().all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p.contains(['\\', ':', '\0'])
                && !(cfg!(windows) && !windows_name(p))
                && matches!(Path::new(p).components().next(), Some(Component::Normal(_)))
        });
    ok.then_some(parts)
}

/// Si Windows acepta `name` tal cual: sin los caracteres prohibidos, sin
/// punto ni espacio al final (los quita en silencio y el archivo queda con
/// otro nombre) y sin ser un dispositivo (`CON`, `NUL.txt`, `COM1`…).
fn windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|port| {
            stem.strip_prefix(port).is_some_and(|n| n.chars().count() == 1 && n.contains(['1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³']))
        });
    !device && !name.ends_with(['.', ' ']) && !name.contains(|c: char| c.is_control() || "<>\"|?*".contains(c))
}

/// `name`, o `name (2)`, `name (3)`… el primero que no existe en `dir`.
#[allow(dead_code)]
pub(crate) fn free_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|candidate| !dir.join(candidate).exists()).expect("siempre hay un nombre libre")
}

/// Un nombre de carpeta único para cada envío que llega para pegar.
pub fn stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    format!("{}-{}", now.as_millis(), std::process::id())
}

/// La carpeta Descargas de este usuario (`ATIC_KVM_DOWNLOADS` la cambia:
/// para probar dos instancias en el mismo equipo y en los tests).
pub fn downloads_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("ATIC_KVM_DOWNLOADS") {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).context("sin carpeta de usuario")?;
    Ok(PathBuf::from(home).join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_nombres_que_windows_no_acepta() {
        for ok in ["foto.png", "CONTRATO.pdf", "com.txt", "COM10", "año 2026", ".env", "nul-1"] {
            assert!(windows_name(ok), "{ok}");
        }
        for bad in ["CON", "nul.txt", "Aux.tar.gz", "COM1", "lpt9.log", "nota.", "nota ", "a?b", "a\tb", "CON .txt"] {
            assert!(!windows_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn las_rutas_raras_se_rechazan() {
        assert!(safe_parts("foto.png").is_some());
        assert!(safe_parts("carpeta/sub/a.txt").is_some());
        for bad in ["", "../x", "a/../../x", "/etc/passwd", "a//b", "C:/x", "a\\b", "./a"] {
            assert!(safe_parts(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn un_nombre_ocupado_pasa_a_ser_con_numero() {
        let dir = std::env::temp_dir().join(format!("atic-kvm-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("foto.png"), b"x").unwrap();
        std::fs::write(dir.join("foto (2).png"), b"x").unwrap();
        assert_eq!(free_name(&dir, "foto.png"), "foto (3).png");
        assert_eq!(free_name(&dir, "otra.png"), "otra.png");
        std::fs::create_dir_all(dir.join("Carpeta")).unwrap();
        assert_eq!(free_name(&dir, "Carpeta"), "Carpeta (2)");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Un `Offer` de antes de `xfer2` llega sin `id` (0) y uno con `id` lo
    /// conserva; sin `id` no se escribe el campo, para que un viejo ni lo vea.
    #[test]
    fn el_offer_viejo_se_lee_sin_id_y_el_nuevo_lo_conserva() {
        let old: Offer = serde_json::from_str(r#"{"purpose":"drop","entries":[{"path":"a.txt","dir":false,"size":3}]}"#).unwrap();
        assert_eq!(old.id, 0);
        assert_eq!(old.total(), 3);
        assert!(!serde_json::to_string(&old).unwrap().contains("\"id\""));

        let new = Offer { purpose: Purpose::Drop, entries: old.entries.clone(), id: 42, clip_seq: None, migrate: None };
        let json = serde_json::to_string(&new).unwrap();
        assert!(json.contains("\"id\":42"), "{json}");
        assert_eq!(serde_json::from_str::<Offer>(&json).unwrap(), new);
    }

    /// Los mensajes de `xfer2` van y vuelven por serde, y uno de una versión
    /// más nueva se lee como `Other` (se ignora, no corta nada).
    #[test]
    fn los_mensajes_xfer_van_y_vuelven_y_el_desconocido_es_other() {
        for (msg, json) in [
            (XferMsg::Resume { offset: 7 }, r#"{"t":"resume","offset":7}"#),
            (XferMsg::Progress { have: 9 }, r#"{"t":"progress","have":9}"#),
            (XferMsg::Ack { have: 11 }, r#"{"t":"ack","have":11}"#),
            (XferMsg::Cancel, r#"{"t":"cancel"}"#),
            (XferMsg::Failed { reason: "se llenó el disco".into() }, r#"{"t":"failed","reason":"se llenó el disco"}"#),
        ] {
            assert_eq!(serde_json::to_string(&msg).unwrap(), json);
            assert_eq!(serde_json::from_str::<XferMsg>(json).unwrap(), msg);
        }
        assert_eq!(serde_json::from_str::<XferMsg>(r#"{"t":"del_futuro","x":1}"#).unwrap(), XferMsg::Other);
    }

    /// Desde un offset a mitad de un envío, los tramos que faltan son los
    /// archivos que siguen, con el primero recortado justo en el offset.
    #[test]
    fn los_tramos_desde_un_offset_reanudan_donde_quedo() {
        let entry = |path: &str, size: u64| Entry { path: path.into(), dir: false, size };
        let entries = vec![
            Entry { path: "carpeta".into(), dir: true, size: 0 },
            entry("carpeta/a", 100),
            entry("carpeta/b", 50),
            entry("carpeta/c", 0),
            entry("carpeta/d", 10),
        ];
        assert_eq!(tramos_desde(&entries, 0), [(1, 0, 100), (2, 0, 50), (4, 0, 10)]);
        assert_eq!(tramos_desde(&entries, 100), [(2, 0, 50), (4, 0, 10)]);
        assert_eq!(tramos_desde(&entries, 130), [(2, 30, 20), (4, 0, 10)]);
        assert!(tramos_desde(&entries, 160).is_empty());
        assert!(tramos_desde(&entries, 999).is_empty());
    }

    /// `total()` no desborda con tamaños ajenos enormes: satura y el tope
    /// `MAX_TOTAL` se sigue aplicando.
    #[test]
    fn el_total_satura_y_no_se_escapa_del_tope() {
        let offer = Offer {
            purpose: Purpose::Drop,
            entries: vec![
                Entry { path: "a".into(), dir: false, size: u64::MAX },
                Entry { path: "b".into(), dir: false, size: 1 },
            ],
            id: 0,
            clip_seq: None,
            migrate: None,
        };
        assert_eq!(offer.total(), u64::MAX);
        assert!(offer.total() > MAX_TOTAL);
    }

    /// Dos raíces con el mismo nombre se reservan distinto y ambas quedan
    /// creadas en el disco (la reserva es exclusiva).
    #[test]
    fn reservar_dos_raices_con_el_mismo_nombre_no_colisiona() {
        let dir = std::env::temp_dir().join(format!("atic-kvm-reserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, pa) = reserve_root(&dir, "foto.png", false).unwrap();
        let (b, pb) = reserve_root(&dir, "foto.png", false).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("foto.png", "foto (2).png"));
        assert!(pa.is_file() && pb.is_file());
        let (c, pc) = reserve_root(&dir, "Carpeta", true).unwrap();
        let (d, pd) = reserve_root(&dir, "Carpeta", true).unwrap();
        assert_eq!((c.as_str(), d.as_str()), ("Carpeta", "Carpeta (2)"));
        assert!(pc.is_dir() && pd.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// El `seq` del portapapeles viaja en el `Offer` solo cuando viene; uno
    /// anterior llega sin él.
    #[test]
    fn el_offer_lleva_el_seq_del_portapapeles_si_viene() {
        let offer = Offer { purpose: Purpose::Clipboard, entries: vec![], id: 7, clip_seq: Some(99), migrate: None };
        let json = serde_json::to_string(&offer).unwrap();
        assert!(json.contains("\"clip_seq\":99"), "{json}");
        assert_eq!(serde_json::from_str::<Offer>(&json).unwrap(), offer);
        let old: Offer = serde_json::from_str(r#"{"purpose":"clipboard","entries":[]}"#).unwrap();
        assert_eq!(old.clip_seq, None);
    }

    /// La referencia del traspaso va solo cuando viene: un envío común se
    /// escribe igual que antes.
    #[test]
    fn el_offer_lleva_la_referencia_del_traspaso_si_viene() {
        let mut offer = Offer { purpose: Purpose::Drop, entries: vec![], id: 7, clip_seq: None, migrate: None };
        assert!(!serde_json::to_string(&offer).unwrap().contains("migrate"));
        offer.purpose = Purpose::Migration;
        offer.migrate = Some(MigrateRef { session: 3, item: "a".into() });
        let json = serde_json::to_string(&offer).unwrap();
        assert!(json.contains(r#""purpose":"migration""#), "{json}");
        assert_eq!(serde_json::from_str::<Offer>(&json).unwrap(), offer);
    }

    #[test]
    fn una_carpeta_se_lista_entera() {
        let dir = std::env::temp_dir().join(format!("atic-kvm-walk-{}", std::process::id()));
        let root = dir.join("Proyecto");
        std::fs::create_dir_all(root.join("vacia")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
        std::fs::write(root.join(".DS_Store"), b"basura").unwrap();
        let (offer, sources) = collect(std::slice::from_ref(&root), Purpose::Drop).unwrap();
        let paths: Vec<_> = offer.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["Proyecto", "Proyecto/src", "Proyecto/src/main.rs", "Proyecto/vacia"]);
        assert_eq!(sources, [root.join("src/main.rs")]);
        assert_eq!(offer.total(), 12);
        let _ = std::fs::remove_dir_all(dir);
    }
}
