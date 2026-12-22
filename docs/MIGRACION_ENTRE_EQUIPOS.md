# Pasar las reuniones a otro equipo

Quien cambia de computador (Mac o Windows, en cualquier sentido) se lleva sus reuniones: audio,
transcripción, resumen, título y fecha. Usa el vínculo que ya existe en «Mis equipos»
(`crates/kvm`, iroh con código corto) y suma lo que llega a lo que el otro ya tenga.

Primera etapa: solo reuniones, entre dos equipos vinculados. Después: exportar e importar un
archivo, los demás datos (snippets, notas, capturas, ajustes) y los chats de Atic Code.

## Reglas

- **Con permiso.** El otro equipo acepta cada migración en su pantalla. Sin eso no se escribe nada.
- **Se suma, nunca se pisa.** El id de la reunión (un UUID) dice si ya está. Si está, solo se
  agregan los archivos que le falten; los existentes y su fila no se tocan.
- **El original no se borra ni se modifica.**
- **De a una reunión.** Cada una es un envío `xfer2`: si se corta, se retoma, y al repetir la
  migración solo van las que faltan. Así tampoco topa con `MAX_TOTAL` (20 GB).
- **Nada a medias.** Lo recibido va a una carpeta de paso en el mismo disco y entra a
  `recordings/<id>` con un `rename`; la fila de la base se escribe al final.
- **Sin claves ni cuentas.**
- No van las reuniones que se están grabando, transcribiendo o resumiendo.

## Partes

### 1. `crates/core/src/migration.rs`: qué se manda y cómo entra (sin red ni UI)

```rust
/// La fila de la reunión, como viaja (JSON). `v` = 1.
pub struct MeetingMeta { pub v: u32, pub id: String, pub title: String, pub started_at: String,
    pub duration_secs: i64, pub status: String, pub mic: bool, pub system: bool }
/// Una reunión lista para mandarse: sus archivos (rutas absolutas) y cuánto pesan.
pub struct MeetingPack { pub meta: MeetingMeta, pub files: Vec<PathBuf>, pub bytes: u64 }
/// Lo que ya tiene un equipo de una reunión: los nombres de sus archivos.
pub struct MeetingHave { pub id: String, pub files: Vec<String> }
pub struct Skipped { pub busy: usize, pub empty: usize }

/// Las reuniones que se pueden mandar, de la más nueva a la más vieja. Sin `audio`, solo los textos.
pub fn inventory(db: &Db, dirs: &AppDirs, audio: bool) -> Result<(Vec<MeetingPack>, Skipped)>;
/// Lo que hay aquí, para que el otro no mande lo repetido.
pub fn have(db: &Db, dirs: &AppDirs) -> Result<Vec<MeetingHave>>;
/// Lo que falta mandar, dado lo que tiene el otro (un pack puede quedar con menos archivos).
pub fn missing(packs: Vec<MeetingPack>, have: &[MeetingHave]) -> Vec<MeetingPack>;
pub enum Imported { New, Completed, AlreadyThere }
/// Mete `staged` (la carpeta recibida, con los archivos sueltos adentro) en Reuniones.
pub fn import(db: &Db, dirs: &AppDirs, meta: &MeetingMeta, staged: &Path) -> Result<Imported>;
/// La carpeta de paso de los envíos (mismo disco que `recordings/`, pero fuera de ella).
pub fn staging_dir(dirs: &AppDirs) -> PathBuf;
```

### 2. `crates/kvm`: el protocolo

Capacidad nueva `CAP_MIGRATE = "migrate"`; a quien no la anuncia no se le ofrece nada.

```rust
// Msg
MigrateOffer { job: u64, count: u32, bytes: u64, audio: bool },
MigrateAnswer { job: u64, accept: bool, have: Vec<MigrateHave> },   // MigrateHave { id: String, files: Vec<String> }
MigrateImported { job: u64, id: String, ok: bool, reason: Option<String> },
MigrateEnd { job: u64, cancelled: bool },
// Purpose::Meeting; en Offer, `meeting: Option<MeetingTag>`
pub struct MeetingTag { pub job: u64, pub id: String, pub meta: String }
// Event
MigrateAsked { id: EndpointId, name: String, job: u64, count: u32, bytes: u64, audio: bool },
MigrateAnswered { id: EndpointId, job: u64, accept: bool, have: Vec<MigrateHave> },
MeetingReceived { id: EndpointId, job: u64, meeting: String, meta: String, dir: PathBuf },
MigrateImported { id: EndpointId, job: u64, meeting: String, ok: bool, reason: Option<String> },
MigrateEnded { id: EndpointId, job: u64, cancelled: bool },
// Service
pub fn migrate_capable(&self, peer: &EndpointId) -> bool;
pub fn set_migrate_dir(&self, dir: Option<PathBuf>);            // dónde escribe lo que llega
pub fn offer_migration(&self, peer: &EndpointId, count: u32, bytes: u64, audio: bool) -> Option<u64>; // el job
pub fn answer_migration(&self, peer: &EndpointId, job: u64, accept: bool, have: Vec<MigrateHave>) -> bool;
/// Un envío `xfer2` con `files` sueltos en la raíz. Termina con FilesSent, FilesFailed o FilesCancelled.
pub fn send_meeting(&self, peer: EndpointId, job: u64, meeting: String, meta: String, files: Vec<PathBuf>) -> Option<u64>; // el xfer
pub fn report_imported(&self, peer: &EndpointId, job: u64, meeting: String, ok: bool, reason: Option<String>) -> bool;
pub fn end_migration(&self, peer: &EndpointId, job: u64, cancelled: bool) -> bool;
```

- Los eventos `Files*` de una reunión llevan `purpose: Purpose::Meeting` donde el evento ya trae
  `purpose`. Al terminar de llegar sale `MeetingReceived` en vez de `FilesReceived`.
- El receptor rechaza (`XferMsg::Failed`) una reunión de un `job` que nadie aceptó aquí, o de otro
  equipo. La aceptación sobrevive a un corte del enlace, no a «Olvidar este equipo» ni a `MigrateEnd`.
- Las reuniones no pasan por Descargas, ni por el historial de recibidos, ni por la cuarentena.

### 3. La pill: `apps/atic/src/migration.rs` y `migration_settings.rs`

Un solo trabajo a la vez. En la tarjeta de un equipo vinculado, «Pasar mis reuniones»: elegir «Todo»
o «Solo transcripciones y resúmenes», con cuántas son y cuánto pesan. El otro ve quién las manda,
cuántas y cuánto pesan, y acepta o no. Los dos ven el avance; al final, cuántas llegaron, cuántas ya
estaban y cuáles fallaron, con «Reintentar».

- El emisor da una reunión por pasada solo con `MigrateImported { ok: true }`.
- Antes de aceptar se revisa el espacio libre del que recibe.
- Si el que recibe borra solo las reuniones viejas (`retention_auto_cleanup`), se avisa antes de
  aceptar: las que lleguen con más días que ese plazo se borrarían al volver a abrir Atic.
