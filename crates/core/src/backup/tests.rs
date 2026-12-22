use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use chrono::TimeZone;
use serde_json::{json, Value};

use super::*;
use crate::migrate::{import as import_item, inventory_all, sources, staging_dir, wanted};
use crate::{Config, Recording};

const ALL: Selection =
    Selection { meetings: Some(Scope::Full), captures: true, texts: true, board: true, settings: true };

/// Un equipo con su propia carpeta de datos, y un lugar para la copia.
struct Side {
    root: PathBuf,
    dirs: AppDirs,
    db: Db,
}

impl Drop for Side {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Side {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("atic-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("data").join("recordings")).unwrap();
        let dirs = AppDirs::at(root.join("data"));
        let db = Db::open(&dirs.db_path()).unwrap();
        Self { root, dirs, db }
    }

    /// Una ruta de sus datos.
    fn at(&self, path: &str) -> PathBuf {
        self.dirs.data_dir().join(path)
    }

    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.at(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn put_json(&self, path: &str, value: Value) {
        self.put(path, serde_json::to_vec_pretty(&value).unwrap());
    }

    fn text(&self, path: &str) -> String {
        std::fs::read_to_string(self.at(path)).unwrap()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.text(path)).unwrap()
    }

    fn meeting(&self, id: &str, files: &[(&str, &str)]) {
        let mut rec = Recording::new(Utc.with_ymd_and_hms(2026, 3, 4, 15, 30, 0).unwrap());
        rec.id = id.into();
        rec.title = format!("Reunión {id}");
        rec.mic_path = files.iter().any(|(name, _)| *name == "mic.wav").then(|| "mic.wav".into());
        for (name, content) in files {
            self.put(&format!("recordings/{id}/{name}"), content);
        }
        self.db.insert_recording(&rec).unwrap();
    }

    /// Algo de cada clase.
    fn fill(&self) {
        self.meeting("aaaa-1", &[("mic.wav", "audio"), ("transcript.json", "texto")]);
        self.meeting("bbbb-2", &[("summary.json", "resumen")]);
        self.put_json("phone-meetings.json", json!({ "celular-7": "aaaa-1" }));
        self.put("captures/captura-1.png", "png-1");
        self.put("captures/captura-2.png", "png-2");
        self.put_json(
            "snippets/snippets.json",
            json!([
                { "id": "a1", "name": "Saludo", "body": "Hola", "aliases": ["hola"], "updatedAtMs": 5 },
                { "id": "a2", "name": "Borrado", "body": "ya no" },
            ]),
        );
        self.put_json(
            "pill/snippets-local.json",
            json!({ "added": [{ "id": "l1", "name": "Firma", "body": "Saludos", "updatedAtMs": 9 }], "hidden": ["a2"] }),
        );
        self.put_json("snippets/scratchpad.json", json!({ "body": "comprar pan", "updatedAtMs": 3 }));
        self.put_json(
            "notes/atic-tablero/note.json",
            board_note(vec![
                text_block("t1", 24.0, "de allá"),
                image_block("i1", 400.0, "img-1.png"),
                json!({ "id": "ink", "kind": "ink", "height": 0, "x": 0.0, "y": 0.0, "w": 1200.0, "h": 900.0,
                        "strokes": [{ "color": "#e5483f", "width": 2.6, "points": [[10.0, 20.0], [30.0, 40.0]] }] }),
            ]),
        );
        self.put("notes/atic-tablero/assets/img-1.png", "imagen de allá");
        let config = Config {
            ui_theme: "dark".into(),
            pill_lyrics: false,
            dictation_shortcut: "Alt+Shift+9".into(),
            ..Config::default()
        };
        config.save(&self.dirs.config_path()).unwrap();
        self.put_json(
            "pill/appearance.json",
            json!({ "pill_theme": "light", "skin": { "kind": "solid", "color": 255 }, "defaults_rev": 1, "linked": true }),
        );
        self.put_json("pill/colors.json", json!(["#112233"]));
    }

    fn export(&self, dest: &Path) -> Result<Summary> {
        export(&self.db, &self.dirs, &ALL, "Equipo A", dest, &mut |_| true)
    }

    fn import(&self, dir: &Path, selection: &Selection) -> Summary {
        let backup = open(dir).unwrap();
        import(&self.db, &self.dirs, dir, &backup, selection, &mut |_| true).unwrap()
    }
}

fn board_note(blocks: Vec<Value>) -> Value {
    json!({ "id": "n", "app": "atic-tablero", "updated_at": 1,
            "pages": [{ "id": "p", "title": "", "blocks": blocks, "updated_at": 1 }] })
}

fn text_block(id: &str, x: f64, body: &str) -> Value {
    json!({ "id": id, "kind": "text", "body": body, "x": x, "y": 24.0, "w": 280.0, "h": 96.0 })
}

fn image_block(id: &str, x: f64, asset: &str) -> Value {
    json!({ "id": id, "kind": "image", "asset": asset, "width": 10, "height": 10, "x": x, "y": 200.0, "w": 100.0, "h": 100.0 })
}

/// Todos los archivos de una carpeta, con su contenido.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(name, std::fs::read(path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Los datos de un equipo, sin la base (SQLite la toca al leer).
fn data_tree(side: &Side) -> BTreeMap<String, Vec<u8>> {
    let mut all = tree(&side.dirs.data_dir());
    all.retain(|name, _| !name.starts_with("atic.db3") && !name.starts_with("migration-"));
    all
}

fn problem(error: Error) -> Problem {
    match error {
        Error::Backup(problem) => problem,
        other => panic!("{other}"),
    }
}

#[test]
fn va_y_vuelve_todo_sin_tocar_el_origen() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let before = data_tree(&from);
    let usb = from.root.join("usb");
    let summary = from.export(&usb).unwrap();
    // Dos reuniones, capturas, textos, tablero y ajustes.
    assert_eq!((summary.passed, summary.already, summary.failed, summary.cancelled), (6, 0, 0, false));
    assert_eq!(data_tree(&from), before);
    assert!(!usb.join(MARKER).exists());
    assert!(tree(&usb).keys().all(|name| !name.ends_with(".part") && !name.ends_with(".tmp")));
    assert!(!from.at("migration-copy").exists() || tree(&from.at("migration-copy")).is_empty());

    // La basura que deja macOS no molesta.
    std::fs::write(usb.join("reuniones/aaaa-1/._mic.wav"), "x").unwrap();
    std::fs::write(usb.join(".DS_Store"), "x").unwrap();
    let copy = tree(&usb);
    let backup = open(&usb).unwrap();
    assert_eq!(backup.computer, "Equipo A");
    assert_eq!(backup.items.len(), 6);

    let summary = to.import(&usb, &ALL);
    assert_eq!((summary.passed, summary.already, summary.failed), (6, 0, 0));
    assert_eq!(tree(&usb), copy, "traer no modifica la copia");

    assert_eq!(to.db.list_recordings().unwrap().len(), 2);
    assert_eq!(to.text("recordings/aaaa-1/mic.wav"), "audio");
    assert_eq!(to.json("phone-meetings.json"), json!({ "celular-7": "aaaa-1" }));
    assert_eq!(to.text("captures/captura-2.png"), "png-2");
    let added = to.json("pill/snippets-local.json");
    let ids: Vec<&str> = added["added"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["a1", "l1"], "sin el borrado allá");
    assert_eq!(added["added"][0]["updatedAtMs"], 5);
    assert_eq!(to.json("snippets/scratchpad.json")["body"], "comprar pan");
    // Sin tablero aquí, entra tal cual.
    assert_eq!(to.json("notes/atic-tablero/note.json"), from.json("notes/atic-tablero/note.json"));
    assert_eq!(to.text("notes/atic-tablero/assets/img-1.png"), "imagen de allá");
    let config = Config::load(&to.dirs.config_path());
    assert_eq!((config.ui_theme.as_str(), config.pill_lyrics), ("dark", false));
    assert_eq!(config.dictation_shortcut, "Alt+Shift+9");
    assert!(!config.onboarding_done);
    assert_eq!(to.json("pill/appearance.json")["skin"]["color"], 255);
    assert_eq!(to.json("pill/colors.json"), json!(["#112233"]));
    assert!(!to.at("migration-copy").exists() || tree(&to.at("migration-copy")).is_empty());
}

#[test]
fn repetir_no_cambia_nada() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    let mut first = tree(&usb);
    let summary = from.export(&usb).unwrap();
    assert_eq!((summary.passed, summary.already, summary.failed), (0, 6, 0));
    let mut second = tree(&usb);
    // Solo cambia la fecha del manifiesto.
    let items = |tree: &mut BTreeMap<String, Vec<u8>>| {
        serde_json::from_slice::<Value>(&tree.remove(MANIFEST).unwrap()).unwrap()["items"].as_array().unwrap().len()
    };
    assert_eq!(items(&mut first), items(&mut second));
    assert_eq!(first, second);

    to.import(&usb, &ALL);
    let once = data_tree(&to);
    let summary = to.import(&usb, &ALL);
    assert_eq!((summary.passed, summary.already, summary.failed), (0, 6, 0));
    assert_eq!(data_tree(&to), once);
}

#[test]
fn cancelar_y_retomar() {
    let (from, to) = (Side::new(), Side::new());
    let big = "x".repeat(3 * BLOCK + 17);
    from.meeting("aaaa-1", &[("notas.md", "uno")]);
    from.meeting("bbbb-2", &[("mic.wav", &big)]);
    let usb = from.root.join("usb");
    let selection = Selection { meetings: Some(Scope::Full), captures: false, texts: false, board: false, settings: false };

    // Se cancela con el archivo grande a medias.
    let mut seen = 0;
    let summary = export(&from.db, &from.dirs, &selection, "A", &usb, &mut |p| {
        seen = p.bytes;
        p.bytes < 2 * BLOCK as u64
    })
    .unwrap();
    assert!(summary.cancelled, "{summary:?} {seen}");
    assert!(tree(&usb).keys().all(|name| !name.ends_with(".part")));
    assert!(!usb.join("reuniones/bbbb-2/mic.wav").exists());
    // Lo que pasó queda y se puede abrir.
    let listed: Vec<String> = open(&usb).unwrap().items.iter().map(|i| i.recording.id.clone()).collect();
    assert!(!listed.contains(&"bbbb-2".to_string()), "{listed:?}");

    let summary = export(&from.db, &from.dirs, &selection, "A", &usb, &mut |_| true).unwrap();
    assert!(!summary.cancelled);
    assert_eq!(summary.passed + summary.already, 2);
    assert_eq!(open(&usb).unwrap().items.len(), 2);

    // Al traer, lo mismo.
    let backup = open(&usb).unwrap();
    let summary = import(&to.db, &to.dirs, &usb, &backup, &selection, &mut |p| p.bytes < BLOCK as u64).unwrap();
    assert!(summary.cancelled);
    assert!(!to.at("recordings/bbbb-2").exists() && to.db.get_recording("bbbb-2").unwrap().is_none());
    let summary = to.import(&usb, &selection);
    assert_eq!(summary.passed + summary.already, 2);
    assert_eq!(to.text("recordings/bbbb-2/mic.wav"), big);
}

#[test]
fn un_guardado_cortado_sin_manifiesto_se_retoma() {
    let from = Side::new();
    from.meeting("aaaa-1", &[("notas.md", "uno")]);
    let usb = from.root.join("usb");
    std::fs::create_dir_all(usb.join("reuniones/aaaa-1")).unwrap();
    std::fs::write(usb.join(MARKER), "").unwrap();
    std::fs::write(usb.join("reuniones/aaaa-1/notas.md.part"), "u").unwrap();
    assert_eq!(problem(open(&usb).unwrap_err()), Problem::Incomplete);
    assert_eq!(from.export(&usb).unwrap().passed, 1);
    assert_eq!(open(&usb).unwrap().items[0].files, [FileInfo { name: "notas.md".into(), size: 3 }]);
    assert!(!usb.join("reuniones/aaaa-1/notas.md.part").exists());
}

#[test]
fn la_copia_no_guarda_dos_veces_una_pista_comprimida() {
    let (from, to) = (Side::new(), Side::new());
    from.meeting("aaaa-1", &[("mic.wav", "audio sin comprimir"), ("transcript.json", "texto")]);
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();

    // Aquí la pista se comprimió después de guardar la copia.
    std::fs::remove_file(from.at("recordings/aaaa-1/mic.wav")).unwrap();
    from.put("recordings/aaaa-1/mic.flac", "comprimido");
    let folder = usb.join("reuniones/aaaa-1");
    // Con la lista al día y también si la copia anterior se cortó antes de anotarla.
    for unlisted in [false, true] {
        if unlisted {
            std::fs::remove_file(usb.join(MANIFEST)).unwrap();
            std::fs::write(usb.join(MARKER), "").unwrap();
        }
        from.export(&usb).unwrap();
        assert!(!folder.join("mic.flac").exists(), "unlisted={unlisted}");
        assert_eq!(std::fs::read_to_string(folder.join("mic.wav")).unwrap(), "audio sin comprimir");
        let backup = open(&usb).unwrap();
        let item = backup.items.iter().find(|item| item.recording.id == "aaaa-1").unwrap();
        let names: Vec<_> = item.files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["mic.wav", "transcript.json"]);
        assert_eq!(item.recording.mic_path.as_deref(), Some("mic.wav"));
    }

    // En el que ya la tiene comprimida, traer la copia no la repite.
    to.meeting("aaaa-1", &[("mic.flac", "comprimido"), ("transcript.json", "texto")]);
    let only = Selection { meetings: Some(Scope::Full), captures: false, texts: false, board: false, settings: false };
    let summary = to.import(&usb, &only);
    assert_eq!((summary.passed, summary.already, summary.failed), (0, 1, 0));
    assert!(!to.at("recordings/aaaa-1/mic.wav").exists());
}

#[test]
fn una_copia_nueva_lleva_la_pista_comprimida() {
    let (from, to) = (Side::new(), Side::new());
    from.meeting("aaaa-1", &[("mic.wav", "audio")]);
    std::fs::remove_file(from.at("recordings/aaaa-1/mic.wav")).unwrap();
    from.put("recordings/aaaa-1/mic.flac", "comprimido");
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    assert_eq!(std::fs::read_to_string(usb.join("reuniones/aaaa-1/mic.flac")).unwrap(), "comprimido");
    let only = Selection { meetings: Some(Scope::Full), captures: false, texts: false, board: false, settings: false };
    assert_eq!(to.import(&usb, &only).passed, 1);
    assert_eq!(to.text("recordings/aaaa-1/mic.flac"), "comprimido");
    assert_eq!(to.db.get_recording("aaaa-1").unwrap().unwrap().mic_path.as_deref(), Some("mic.wav"));
}

#[test]
fn guardar_encima_suma_sin_borrar() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();

    // Aquí se borra y se agrega.
    from.db.delete_recording("bbbb-2").unwrap();
    std::fs::remove_dir_all(from.at("recordings/bbbb-2")).unwrap();
    std::fs::remove_file(from.at("captures/captura-1.png")).unwrap();
    from.put("captures/captura-3.png", "png-3");
    from.put_json("pill/snippets-local.json", json!({ "added": [{ "id": "l2", "name": "Nuevo", "body": "n" }] }));
    from.put_json("notes/atic-tablero/note.json", board_note(vec![text_block("t2", 24.0, "nueva")]));
    from.put("recordings/aaaa-1/summary.json", "resumen");

    let summary = from.export(&usb).unwrap();
    assert_eq!(summary.failed, 0);
    let summary = to.import(&usb, &ALL);
    assert_eq!(summary.failed, 0);
    assert_eq!(to.db.list_recordings().unwrap().len(), 2);
    for path in ["captures/captura-1.png", "captures/captura-3.png", "recordings/aaaa-1/summary.json"] {
        assert!(to.at(path).is_file(), "{path}");
    }
    let snippets = to.text("pill/snippets-local.json");
    for id in ["a1", "a2", "l1", "l2"] {
        assert!(snippets.contains(&format!("\"{id}\"")), "{id}");
    }
    assert_eq!(to.json("snippets/scratchpad.json")["body"], "comprar pan");
    let board = to.text("notes/atic-tablero/note.json");
    assert!(board.contains("de allá") && board.contains("nueva"));
    assert_eq!(to.text("notes/atic-tablero/assets/img-1.png"), "imagen de allá");
}

#[test]
fn guardar_encima_actualiza_los_textos_que_cambiaron() {
    let a = Side::new();
    a.fill();
    let dest = a.root.join("copia");
    a.export(&dest).unwrap();
    a.put("recordings/aaaa-1/transcript.json", "texto corregido");
    a.put("recordings/bbbb-2/summary.json", "RESUMEN");

    // Cortado justo después del primer archivo: la copia se puede abrir igual.
    let mut calls = 0;
    let cut = export(&a.db, &a.dirs, &ALL, "Equipo A", &dest, &mut |_| {
        calls += 1;
        calls < 3
    });
    assert!(cut.unwrap().cancelled);
    open(&dest).unwrap();

    a.export(&dest).unwrap();
    let b = Side::new();
    b.import(&dest, &ALL);
    assert_eq!(b.text("recordings/aaaa-1/transcript.json"), "texto corregido");
    assert_eq!(b.text("recordings/bbbb-2/summary.json"), "RESUMEN");
    assert_eq!(b.text("recordings/aaaa-1/mic.wav"), "audio");
}

#[test]
fn una_carpeta_con_otras_cosas_no_se_toca() {
    let from = Side::new();
    from.fill();
    let usb = from.root.join("usb");
    std::fs::create_dir_all(&usb).unwrap();
    std::fs::write(usb.join("fotos.zip"), "mías").unwrap();
    let before = tree(&usb);
    assert_eq!(problem(from.export(&usb).unwrap_err()), Problem::NotEmpty);
    assert_eq!(tree(&usb), before);
    assert_eq!(problem(from.export(&usb.join("fotos.zip")).unwrap_err()), Problem::NotEmpty);
    assert_eq!(problem(open(&usb).unwrap_err()), Problem::NotACopy);
    assert_eq!(problem(open(&from.root.join("no-hay")).unwrap_err()), Problem::NotACopy);
}

#[test]
fn una_copia_maliciosa_no_entra() {
    let from = Side::new();
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    let good: Value = serde_json::from_slice(&std::fs::read(usb.join(MANIFEST)).unwrap()).unwrap();
    let broken = |change: &dyn Fn(&mut Value)| {
        let mut manifest = good.clone();
        change(&mut manifest);
        std::fs::write(usb.join(MANIFEST), serde_json::to_vec(&manifest).unwrap()).unwrap();
        problem(open(&usb).unwrap_err())
    };
    let meeting = good["items"].as_array().unwrap().iter().position(|i| i["recording"]["id"] == "aaaa-1").unwrap();
    for id in ["..", "../fuera", "a/b", "a\\b", "/etc", "CON", "atic-textos", ""] {
        assert_eq!(broken(&|m| m["items"][meeting]["recording"]["id"] = id.into()), Problem::Damaged, "{id:?}");
    }
    for name in ["../../x", "a/b", "a\\b", "..", ".oculto", "x.part"] {
        assert_eq!(broken(&|m| m["items"][meeting]["files"][0]["name"] = name.into()), Problem::Damaged, "{name:?}");
    }
    assert_eq!(broken(&|m| m["items"][meeting]["files"][0]["size"] = 999.into()), Problem::Damaged);
    assert_eq!(broken(&|m| m["items"][meeting]["kind"] = "texts".into()), Problem::Damaged);
    let twin = good["items"][meeting].clone();
    assert_eq!(broken(&|m| m["items"].as_array_mut().unwrap().push(twin.clone())), Problem::Damaged);
    assert_eq!(broken(&|m| m["format"] = 2.into()), Problem::Newer);
    assert_eq!(broken(&|m| *m = json!({ "otra": "cosa" })), Problem::NotACopy);
    std::fs::write(usb.join(MANIFEST), "no es json").unwrap();
    assert_eq!(problem(open(&usb).unwrap_err()), Problem::Damaged);
    // Y no se guarda encima de lo que no se entiende.
    assert_eq!(problem(from.export(&usb).unwrap_err()), Problem::Damaged);
    std::fs::write(usb.join(MANIFEST), serde_json::to_vec(&good).unwrap()).unwrap();
    open(&usb).unwrap();
}

#[cfg(unix)]
#[test]
fn los_enlaces_de_una_copia_no_se_siguen() {
    use std::os::unix::fs::symlink;
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    let secret = from.root.join("secreto");
    std::fs::write(&secret, "audio").unwrap();

    let file = usb.join("reuniones/aaaa-1/mic.wav");
    let backup = open(&usb).unwrap();
    std::fs::remove_file(&file).unwrap();
    symlink(&secret, &file).unwrap();
    assert_eq!(problem(open(&usb).unwrap_err()), Problem::Damaged);
    // Cambiado entre abrir y traer: esa reunión falla y las demás entran.
    let summary = import(&to.db, &to.dirs, &usb, &backup, &ALL, &mut |_| true).unwrap();
    assert_eq!((summary.passed, summary.failed), (5, 1));
    assert!(!to.at("recordings/aaaa-1").exists());

    // Una carpeta entera cambiada por un enlace.
    let outside = from.root.join("afuera");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::remove_dir_all(usb.join("reuniones/aaaa-1")).unwrap();
    symlink(&outside, usb.join("reuniones/aaaa-1")).unwrap();
    assert_eq!(problem(open(&usb).unwrap_err()), Problem::Damaged);
    assert_eq!(problem(from.export(&usb).unwrap_err()), Problem::Damaged);
    assert!(tree(&outside).is_empty());

    // Un enlace donde va el `.part` o la marca no se escribe encima.
    let usb = from.root.join("usb-2");
    from.export(&usb).unwrap();
    std::fs::remove_file(usb.join("reuniones/aaaa-1/mic.wav")).unwrap();
    symlink(&secret, usb.join("reuniones/aaaa-1/mic.wav.part")).unwrap();
    symlink(&secret, usb.join(MARKER)).unwrap();
    from.export(&usb).unwrap();
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "audio");
}

#[test]
fn si_se_va_el_disco_se_corta_y_avisa() {
    let from = Side::new();
    from.meeting("aaaa-1", &[("mic.wav", &"x".repeat(3 * BLOCK))]);
    let usb = from.root.join("usb");
    let error = export(&from.db, &from.dirs, &ALL, "A", &usb, &mut |p| {
        if p.bytes > 0 {
            let _ = std::fs::remove_dir_all(&usb);
        }
        true
    })
    .unwrap_err();
    assert_eq!(problem(error), Problem::Disconnected);
    assert!(!usb.exists(), "no se escribe en su lugar");

    let full = std::io::Error::from(ErrorKind::StorageFull);
    assert_eq!(fatal(&full, &from.dirs.db_path()), Some(Problem::DiskFull));
    let other = std::io::Error::from(ErrorKind::InvalidData);
    assert_eq!(fatal(&other, &from.dirs.db_path()), None);
}

#[test]
fn una_reunion_que_no_se_lee_no_corta_las_demas() {
    let (from, to) = (Side::new(), Side::new());
    from.meeting("aaaa-1", &[("notas.md", "uno")]);
    from.meeting("bbbb-2", &[("notas.md", "dos")]);
    let usb = from.root.join("usb");
    let summary = export(&from.db, &from.dirs, &ALL, "A", &usb, &mut |p| {
        // Antes de copiar nada, una desaparece.
        if p.done == 0 && p.bytes == 0 {
            let _ = std::fs::remove_file(from.at("recordings/aaaa-1/notas.md"));
        }
        true
    })
    .unwrap();
    assert_eq!((summary.passed, summary.failed), (1, 1));
    assert_eq!(to.import(&usb, &ALL).passed, 1);
}

#[test]
fn dos_tableros_con_el_mismo_nombre_de_imagen() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let mine = vec![
        text_block("mío", 24.0, "de acá"),
        image_block("foto", 400.0, "img-1.png"),
        json!({ "id": "ink", "kind": "ink", "height": 0,
                "strokes": [{ "color": "#1c1917", "width": 2.6, "points": [[1.0, 2.0], [3.0, 4.0]] }] }),
        json!({ "id": "futuro", "kind": "video", "algo": [1] }),
    ];
    to.put_json("notes/atic-tablero/note.json", board_note(mine.clone()));
    to.put("notes/atic-tablero/assets/img-1.png", "imagen de acá");
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();

    let board = Selection { meetings: None, captures: false, texts: false, board: true, settings: false };
    assert_eq!(to.import(&usb, &board).passed, 1);
    let note = to.json("notes/atic-tablero/note.json");
    let blocks = note["pages"][0]["blocks"].as_array().unwrap();
    let by_id = |id: &str| blocks.iter().find(|b| b["id"] == id).unwrap();
    // Lo de acá no se mueve, y lo que no se entiende sigue.
    for block in [&mine[0], &mine[1], &mine[3]] {
        assert_eq!(by_id(block["id"].as_str().unwrap()), block);
    }
    assert_eq!(by_id("t1")["x"], 1224.0);
    assert_eq!(by_id("i1")["x"], 1600.0);
    assert_eq!(by_id("i1")["asset"], "img-1-2.png");
    assert_eq!(to.text("notes/atic-tablero/assets/img-1.png"), "imagen de acá");
    assert_eq!(to.text("notes/atic-tablero/assets/img-1-2.png"), "imagen de allá");
    // Un solo bloque de tinta, con el trazo de allá corrido una página.
    assert_eq!(blocks.iter().filter(|b| b["kind"] == "ink").count(), 1);
    assert_eq!(by_id("ink")["strokes"][1]["points"], json!([[1210.0, 20.0], [1230.0, 40.0]]));

    let once = data_tree(&to);
    assert_eq!(to.import(&usb, &board).already, 1);
    assert_eq!(data_tree(&to), once);
}

#[test]
fn un_bloque_que_apunta_fuera_de_su_carpeta_no_entra() {
    let (from, to) = (Side::new(), Side::new());
    from.put_json(
        "notes/atic-tablero/note.json",
        board_note(vec![image_block("mala", 0.0, "../../../config.json"), text_block("t1", 24.0, "ok")]),
    );
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    to.import(&usb, &ALL);
    let note = to.text("notes/atic-tablero/note.json");
    assert!(note.contains("t1") && !note.contains("mala"));
}

#[test]
fn ninguna_clave_ni_dato_del_equipo_sale() {
    let from = Side::new();
    from.fill();
    const MARK: &str = "NO-DEBE-SALIR";
    let mut config = serde_json::to_value(Config::load(&from.dirs.config_path())).unwrap();
    for (key, value) in [
        ("summary_base_url", json!(MARK)),
        ("smtp_host", json!(MARK)),
        ("smtp_username", json!(MARK)),
        ("smtp_from", json!(MARK)),
        ("agent_mcp_servers", json!(MARK)),
        ("mic_device_id", json!(MARK)),
        ("dictation_mic_device_id", json!(MARK)),
        ("output_device_id", json!(MARK)),
        ("launcher_favorites", json!([MARK])),
        ("ssh_hosts", json!([{ "id": MARK, "host": MARK }])),
        ("campo_de_otra_version", json!(MARK)),
    ] {
        config[key] = value;
    }
    from.put_json("config.json", config);
    from.put_json("pill/appearance.json", json!({ "pill_theme": "dark", "secreto": MARK }));
    from.put_json("pill/launcher.json", json!({ "favorites": [MARK], "recents": [[MARK, 1]], "centered": true }));
    for path in ["secrets.dev.json", "phone-key.dev", "phone.json", "kvm/identity.key", "accounts/claude/token", "pill/code-claude.json"] {
        from.put(path, MARK);
    }
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    for (name, content) in tree(&usb) {
        assert!(!String::from_utf8_lossy(&content).contains(MARK), "{name}");
    }
}

#[test]
fn los_ajustes_se_mezclan_y_dejan_copia() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    to.put_json(
        "config.json",
        json!({ "ui_theme": "light", "mic_device_id": "el-de-aca", "de_una_version_nueva": 7, "retention_days": 30 }),
    );
    to.put_json("pill/appearance.json", json!({ "pill_theme": "dark", "defaults_rev": 1, "otro": true }));
    to.put_json("pill/colors.json", json!(["#abcdef"]));
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    // Lo que venga mal en la copia no puede dejar ilegible lo de aquí.
    let path = usb.join("datos/atic-ajustes/ajustes.json");
    let mut payload: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    payload["os"] = "plan9".into();
    payload["config"]["system_alert_cpu"] = "mucho".into();
    payload["config"]["mic_device_id"] = "colado".into();
    payload["config"]["native_pill"] = true.into();
    payload["pill"]["appearance.json"]["skin"] = json!({ "kind": "holograma" });
    let raw = serde_json::to_vec(&payload).unwrap();
    std::fs::write(&path, &raw).unwrap();
    let manifest = usb.join(MANIFEST);
    let mut listed: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    for item in listed["items"].as_array_mut().unwrap() {
        if item["kind"] == "settings" {
            item["files"][0]["size"] = raw.len().into();
        }
    }
    std::fs::write(&manifest, serde_json::to_vec(&listed).unwrap()).unwrap();

    let before = to.text("config.json");
    let settings = Selection { meetings: None, captures: false, texts: false, board: false, settings: true };
    assert_eq!(to.import(&usb, &settings).passed, 1);
    let config = to.json("config.json");
    assert_eq!(config["ui_theme"], "dark");
    assert_eq!(config["mic_device_id"], "el-de-aca");
    assert_eq!(config["de_una_version_nueva"], 7);
    assert_eq!(config["retention_days"], 30);
    assert!(config.get("native_pill").is_none());
    assert!(config.get("system_alert_cpu").is_none_or(Value::is_number));
    assert!(config.get("dictation_shortcut").is_none(), "atajos de otro sistema");
    assert_eq!(to.text("config.json.antes-de-traspaso"), before);
    let look = to.json("pill/appearance.json");
    assert_eq!((look["pill_theme"].as_str(), look["otro"].as_bool()), (Some("light"), Some(true)));
    assert!(look.get("skin").is_none());
    assert_eq!(to.json("pill/colors.json"), json!(["#abcdef", "#112233"]));
    assert!(to.at("pill/appearance.json.antes-de-traspaso").is_file());
    assert_eq!(to.import(&usb, &settings).already, 1);
    assert!(!to.at("config.json.antes-de-traspaso-2").exists());
}

#[test]
fn un_archivo_ilegible_aqui_no_se_pisa() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    for path in ["config.json", "pill/snippets-local.json", "notes/atic-tablero/note.json"] {
        to.put(path, "{ roto");
    }
    let summary = to.import(&usb, &ALL);
    assert_eq!(summary.failed, 3);
    for path in ["config.json", "pill/snippets-local.json", "notes/atic-tablero/note.json"] {
        assert_eq!(to.text(path), "{ roto", "{path}");
    }
    assert!(!to.at("snippets/scratchpad.json").exists(), "nada a medias");

    // Un JSON válido con otra forma tampoco.
    let texts = Selection { meetings: None, captures: false, texts: true, board: false, settings: false };
    to.put("pill/snippets-local.json", "[]");
    assert_eq!(to.import(&usb, &texts).failed, 1);
    assert_eq!(to.text("pill/snippets-local.json"), "[]");
}

#[test]
fn las_capturas_que_llegan_cuentan_desde_hoy() {
    let (from, to) = (Side::new(), Side::new());
    from.put("captures/vieja.png", "png");
    let old = SystemTime::now() - Duration::from_secs(90 * 24 * 3600);
    File::options().write(true).open(from.at("captures/vieja.png")).unwrap().set_modified(old).unwrap();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    to.import(&usb, &ALL);
    let age = std::fs::metadata(to.at("captures/vieja.png")).unwrap().modified().unwrap().elapsed().unwrap_or_default();
    assert!(age < Duration::from_secs(3600), "{age:?}");
}

#[test]
fn solo_textos_de_las_reuniones() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let usb = from.root.join("usb");
    from.export(&usb).unwrap();
    let text = Selection { meetings: Some(Scope::TextOnly), captures: false, texts: false, board: false, settings: false };
    assert_eq!(to.import(&usb, &text).passed, 2);
    assert!(!to.at("recordings/aaaa-1/mic.wav").exists());
    assert!(to.db.get_recording("aaaa-1").unwrap().unwrap().mic_path.is_none());
    assert!(!to.at("captures").exists());
}

/// Lo que hace la app por la red, sin la red.
fn send(from: &Side, to: &Side, selection: &Selection) -> Vec<(String, Imported)> {
    let items = inventory_all(&from.db, &from.dirs, selection).unwrap();
    let want = wanted(&to.db, &to.dirs, &items).unwrap();
    want.iter()
        .map(|asked| {
            let item = items.iter().find(|i| i.recording.id == asked.id).unwrap();
            let staged = staging_dir(&to.dirs).join(&asked.id);
            std::fs::create_dir_all(&staged).unwrap();
            if !asked.files.is_empty() {
                for path in sources(&from.dirs, &items, asked).unwrap() {
                    std::fs::copy(&path, staged.join(path.file_name().unwrap())).unwrap();
                }
            }
            (asked.id.clone(), import_item(&to.db, &to.dirs, item, asked, &staged).unwrap())
        })
        .collect()
}

#[test]
fn los_demas_datos_pasan_tambien_por_la_red() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let done = send(&from, &to, &ALL);
    assert_eq!(done.len(), 6);
    assert!(done.iter().all(|(_, how)| *how == Imported::Added || *how == Imported::Completed), "{done:?}");
    assert_eq!(to.text("notes/atic-tablero/assets/img-1.png"), "imagen de allá");
    assert_eq!(to.text("captures/captura-1.png"), "png-1");

    // Repetir: de los JSON se vuelve a preguntar, y no cambian nada.
    let once = data_tree(&to);
    let again = send(&from, &to, &ALL);
    assert_eq!(
        again.iter().map(|(id, how)| (id.as_str(), *how)).collect::<Vec<_>>(),
        [("atic-textos", Imported::AlreadyThere), ("atic-tablero", Imported::AlreadyThere), ("atic-ajustes", Imported::AlreadyThere)]
    );
    assert_eq!(data_tree(&to), once);
    crate::migrate::clean_staging(&from.dirs);
    assert!(!from.at("migration-outbox").exists());
}

#[test]
fn lo_ofrecido_no_cambia_aunque_el_archivo_si() {
    let (from, to) = (Side::new(), Side::new());
    from.fill();
    let items = inventory_all(&from.db, &from.dirs, &ALL).unwrap();
    from.put_json("snippets/scratchpad.json", json!({ "body": "otra cosa mucho más larga que antes" }));
    let again = inventory_all(&from.db, &from.dirs, &ALL).unwrap();
    for item in items.iter().chain(&again) {
        let want = Want { id: item.recording.id.clone(), files: item.files.iter().map(|f| f.name.clone()).collect() };
        let offer = if items.iter().any(|i| std::ptr::eq(i, item)) { &items } else { &again };
        for (path, file) in sources(&from.dirs, offer, &want).unwrap().iter().zip(&item.files) {
            assert_eq!(std::fs::metadata(path).unwrap().len(), file.size, "{}", file.name);
        }
    }
    // Lo de la red tampoco puede sacar otra cosa.
    let ask = |id: &str, name: &str| sources(&from.dirs, &items, &Want { id: id.into(), files: vec![name.into()] });
    assert!(ask("atic-ajustes", "../../config.json").is_err());
    assert!(ask("atic-textos", "config.json").is_err());
    let mut forged = items.clone();
    let texts = forged.iter_mut().find(|i| i.kind == Kind::Texts).unwrap();
    texts.recording.title = "..".into();
    assert!(sources(&from.dirs, &forged, &Want { id: "atic-textos".into(), files: vec!["textos.json".into()] }).is_err());

    // Cada id es de su clase.
    let mut wrong = items.clone();
    for item in &mut wrong {
        item.kind = if item.kind == Kind::Meeting { Kind::Captures } else { Kind::Meeting };
    }
    assert!(wanted(&to.db, &to.dirs, &wrong).unwrap().is_empty());
    for item in &wrong {
        let want = Want { id: item.recording.id.clone(), files: vec![] };
        assert!(import_item(&to.db, &to.dirs, item, &want, &to.root).is_err(), "{}", item.recording.id);
    }
}

#[test]
fn el_id_del_celular_llega_aunque_la_reunion_ya_estuviera() {
    let (from, to) = (Side::new(), Side::new());
    from.meeting("aaaa-1", &[("notas.md", "uno")]);
    from.meeting("bbbb-2", &[("notas.md", "dos")]);
    to.meeting("aaaa-1", &[("notas.md", "uno")]);
    to.meeting("bbbb-2", &[("notas.md", "dos")]);
    from.put_json("phone-meetings.json", json!({ "cel-1": "aaaa-1", "cel-2": "bbbb-2" }));
    // Aquí el celular ya había traído una como otra reunión: no se pisa.
    to.put_json("phone-meetings.json", json!({ "cel-2": "otra" }));
    let meetings = Selection { meetings: Some(Scope::Full), captures: false, texts: false, board: false, settings: false };
    assert_eq!(send(&from, &to, &meetings), [("aaaa-1".to_string(), Imported::Completed)]);
    assert_eq!(to.json("phone-meetings.json"), json!({ "cel-1": "aaaa-1", "cel-2": "otra" }));
    assert!(send(&from, &to, &meetings).is_empty());
}
