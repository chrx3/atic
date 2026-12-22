use super::*;
use crate::{fingerprint_text, fold, ClipboardKind, HISTORY_FILE};

fn pending(width: usize, height: usize, age: Duration) -> PendingCapture {
    PendingCapture {
        fingerprint: "capture:test.png".into(),
        width,
        height,
        at: SystemTime::now() - age,
    }
}

#[test]
fn pending_fresco_del_mismo_tamano_se_reconoce() {
    let p = pending(805, 38, Duration::from_millis(200));
    assert!(p.matches(805, 38));
}

#[test]
fn pending_no_traga_otro_tamano() {
    let p = pending(805, 38, Duration::from_millis(200));
    assert!(!p.matches(1920, 1080));
}

#[test]
fn pending_caduca_a_los_diez_segundos() {
    let p = pending(805, 38, Duration::from_secs(11));
    assert!(!p.is_fresh());
    assert!(!p.matches(805, 38));
}

fn text(content: &str, at: u64) -> ClipboardItem {
    ClipboardItem {
        id: format!("id-{content}"),
        kind: ClipboardKind::Text,
        preview: content.into(),
        text: Some(content.into()),
        image_path: None,
        created_at_ms: at,
        pinned: false,
        fingerprint: fingerprint_text(content),
        source: "watcher".into(),
        source_app: None,
    }
}

/// Una imagen con su PNG escrito en `dir`.
fn image(dir: &Path, name: &str, fingerprint: &str, at: u64) -> ClipboardItem {
    let path = dir.join(format!("img-{name}.png"));
    std::fs::write(&path, b"png").unwrap();
    ClipboardItem {
        id: format!("id-{name}"),
        kind: ClipboardKind::Image,
        preview: "Imagen 8×8".into(),
        text: None,
        image_path: Some(path.to_string_lossy().into_owned()),
        created_at_ms: at,
        pinned: false,
        fingerprint: fingerprint.into(),
        source: "watcher".into(),
        source_app: None,
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("atic-clipboard-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn everything(history: &History) -> Vec<ClipboardItem> {
    history.store.list(&Query::default(), usize::MAX)
}

fn order(history: &History) -> Vec<String> {
    everything(history).into_iter().map(|item| item.preview).collect()
}

fn write_json(dir: &Path, items: &[ClipboardItem]) {
    std::fs::write(dir.join(HISTORY_FILE), serde_json::to_string_pretty(items).unwrap()).unwrap();
}

fn read_json(dir: &Path) -> Vec<ClipboardItem> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(HISTORY_FILE)).unwrap()).unwrap()
}

#[test]
fn lo_repetido_sube_sin_duplicarse_y_se_guarda() {
    let dir = temp_dir("repetido");
    let mut history = History::load(&dir);
    assert!(history.push_item(&dir, text("a", 1)));
    assert!(history.push_item(&dir, text("b", 2)));
    assert!(history.push_item(&dir, text("a", 3)));
    assert_eq!(order(&history), ["a", "b"]);
    assert_eq!(history.latest().unwrap().created_at_ms, 3);
    drop(history);
    assert_eq!(everything(&History::load(&dir)).len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn no_hay_tope() {
    let dir = temp_dir("sin-tope");
    let mut history = History::load(&dir);
    for n in 1..=250 {
        history.push_item(&dir, text(&n.to_string(), n));
    }
    assert_eq!(everything(&history).len(), 250);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lo_borrado_no_vuelve_hasta_copiar_otra_cosa() {
    let dir = temp_dir("borrado");
    let mut history = History::load(&dir);
    history.deleted_fingerprints.insert(fingerprint_text("x"));
    assert!(!history.push_item(&dir, text("x", 1)));
    assert!(everything(&history).is_empty());
    history.push_item(&dir, text("y", 2));
    history.push_item(&dir, text("x", 3));
    assert_eq!(everything(&history).len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fijar_y_borrar_quedan_guardados_y_avisan() {
    use std::sync::{Arc, Mutex};
    let dir = temp_dir("fijar-borrar");
    let mut history = History::load(&dir);
    let gone = Arc::new(Mutex::new(Vec::new()));
    let seen = gone.clone();
    history.on_removed(move |removed| seen.lock().unwrap().extend_from_slice(removed));
    history.push_item(&dir, image(&dir, "a", "fa", 1));
    history.push_item(&dir, text("b", 2));
    assert!(history.set_pinned(&dir, "id-a", true));
    assert!(!history.set_pinned(&dir, "no-existe", true));
    assert!(history.find("id-a", None).unwrap().pinned);

    assert!(history.delete(&dir, "id-a").is_some());
    assert!(history.delete(&dir, "id-a").is_none());
    assert!(!dir.join("img-a.png").exists());
    assert_eq!(gone.lock().unwrap()[0].fingerprint, "fa");
    assert_eq!(everything(&history).len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn una_imagen_repetida_no_deja_un_png_huerfano() {
    let dir = temp_dir("repetida-png");
    let mut history = History::load(&dir);
    history.push_item(&dir, image(&dir, "uno", "f", 1));
    history.push_item(&dir, text("otra cosa", 2));
    // La misma imagen con un PNG nuevo: sube la de antes y el nuevo se borra.
    assert!(history.push_item(&dir, image(&dir, "dos", "f", 3)));
    assert!(dir.join("img-uno.png").exists());
    assert!(!dir.join("img-dos.png").exists());
    // Y cuando ya estaba arriba, tampoco queda.
    assert!(!history.push_item(&dir, image(&dir, "tres", "f", 4)));
    assert!(!dir.join("img-tres.png").exists());
    assert_eq!(everything(&history).len(), 2);

    // Si el PNG del que estaba se perdió, se queda el nuevo.
    std::fs::remove_file(dir.join("img-uno.png")).unwrap();
    history.push_item(&dir, text("y otra", 5));
    history.push_item(&dir, image(&dir, "cuatro", "f", 6));
    assert!(history.latest().unwrap().image_path.unwrap().ends_with("img-cuatro.png"));
    assert!(dir.join("img-cuatro.png").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn se_borran_los_png_sin_dueno_con_mas_de_un_dia() {
    let dir = temp_dir("huerfanos");
    let mut history = History::load(&dir);
    history.push_item(&dir, image(&dir, "vivo", "f", 1));
    let legacy = image(&dir, "del-json", "g", 1);
    write_json(&dir, std::slice::from_ref(&legacy));
    let old = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    for name in ["img-vivo.png", "img-del-json.png", "img-huerfano.png", "img-nuevo.png", "otra.png"] {
        let path = dir.join(name);
        std::fs::write(&path, b"png").unwrap();
        if name != "img-nuevo.png" {
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
        }
    }
    // Se abre sin traer el JSON nuevo a la base: lo protege el propio archivo.
    assert_eq!(history.store.sweep_orphans(), 1);
    assert!(!dir.join("img-huerfano.png").exists());
    for name in ["img-vivo.png", "img-del-json.png", "img-nuevo.png", "otra.png"] {
        assert!(dir.join(name).exists(), "{name}");
    }
    // Con el JSON ilegible no se borra nada.
    std::fs::write(dir.join(HISTORY_FILE), "{").unwrap();
    std::fs::write(dir.join("img-huerfano.png"), b"png").unwrap();
    assert_eq!(history.store.sweep_orphans(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn migra_history_json_sin_perder_nada_y_lo_deja_de_respaldo() {
    let dir = temp_dir("migra");
    let mut pinned = text("fijado", 5);
    pinned.pinned = true;
    pinned.source_app = Some("/Applications/Notas.app".into());
    let old = vec![text("nuevo", 30), image(&dir, "a", "fa", 20), pinned, text("empate", 5)];
    write_json(&dir, &old);
    let raw = std::fs::read(dir.join(HISTORY_FILE)).unwrap();

    let history = History::load(&dir);
    let items = everything(&history);
    assert_eq!(
        items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["id-nuevo", "id-a", "id-fijado", "id-empate"]
    );
    assert_eq!(serde_json::to_string(&items).unwrap(), serde_json::to_string(&old).unwrap());
    assert_eq!(history.last_fingerprint, Some(fingerprint_text("nuevo")));
    assert_eq!(std::fs::read(dir.join(HISTORY_FILE)).unwrap(), raw);
    drop(history);
    // Abrir de nuevo no duplica.
    assert_eq!(everything(&History::load(&dir)).len(), 4);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lo_que_copia_una_version_anterior_entra_y_lo_borrado_no_vuelve() {
    let dir = temp_dir("version-vieja");
    write_json(&dir, &[text("b", 20), text("a", 10)]);
    let mut history = History::load(&dir);
    history.delete(&dir, "id-a");
    // El respaldo tampoco se queda con lo borrado.
    assert_eq!(read_json(&dir).iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["id-b"]);
    drop(history);

    // La versión anterior escribe su historial: lo nuevo entra; lo que ya se
    // había traído (aunque aquí se borrara) no.
    write_json(&dir, &[text("c", 40), text("b", 30), text("a", 10)]);
    let history = History::load(&dir);
    assert_eq!(order(&history), ["c", "b"]);
    assert_eq!(history.find("id-b", None).unwrap().created_at_ms, 30);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn un_json_ilegible_se_reintenta_y_no_se_toca() {
    let dir = temp_dir("json-roto");
    std::fs::write(dir.join(HISTORY_FILE), "[{").unwrap();
    assert!(everything(&History::load(&dir)).is_empty());
    assert_eq!(std::fs::read_to_string(dir.join(HISTORY_FILE)).unwrap(), "[{");
    write_json(&dir, &[text("a", 1)]);
    assert_eq!(order(&History::load(&dir)), ["a"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn una_base_danada_se_aparta_y_se_parte_de_nuevo() {
    let dir = temp_dir("base-rota");
    std::fs::write(dir.join(DB_FILE), b"esto no es una base de datos, ni se le parece").unwrap();
    write_json(&dir, &[text("a", 1)]);
    assert_eq!(order(&History::load(&dir)), ["a"]);
    assert!(std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".roto-")));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn el_plazo_borra_lo_vencido_y_nunca_lo_fijado() {
    let dir = temp_dir("plazo");
    let mut history = History::load(&dir);
    let now = now_ms();
    let mut pinned = text("fijado viejo", now - 40 * DAY_MS);
    pinned.pinned = true;
    history.push_item(&dir, pinned);
    history.push_item(&dir, image(&dir, "vieja", "fv", now - 31 * DAY_MS));
    history.push_item(&dir, text("de la semana", now - 6 * DAY_MS));
    history.push_item(&dir, text("de hoy", now));

    assert_eq!(history.apply_retention(&dir, 0), 0);
    assert_eq!(history.store.count_unpinned_before(retention_cutoff(30, now)), 1);
    assert_eq!(history.apply_retention(&dir, 30), 1);
    assert!(!dir.join("img-vieja.png").exists());
    assert_eq!(order(&history), ["de hoy", "de la semana", "fijado viejo"]);
    // Lo vencido que mande el celular no entra; lo vigente, sí.
    assert!(!history.import_text(&dir, "p1", "antiguo del celular", now - 45 * DAY_MS, false));
    assert!(history.import_text(&dir, "p2", "reciente del celular", now - DAY_MS, false));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn vaciar_conserva_lo_fijado_y_no_vuelve_desde_el_celular() {
    let dir = temp_dir("vaciar");
    let mut pinned = text("fijado", 1);
    pinned.pinned = true;
    write_json(&dir, &[text("suelto", 2), pinned]);
    let mut history = History::load(&dir);
    assert_eq!(history.clear(&dir), 1);
    assert_eq!(order(&history), ["fijado"]);
    assert_eq!(read_json(&dir).len(), 1);
    assert!(!history.import_text(&dir, "id-suelto", "suelto", 2, false));
    // Lo que sigue en el portapapeles no vuelve a entrar solo…
    assert!(!history.push_item(&dir, text("suelto", 3)));
    // …pero copiado otra vez desde el celular, después de borrado, sí.
    assert!(history.import_text(&dir, "p9", "suelto", now_ms() + 1000, false));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lo_del_celular_entra_por_id_y_se_borra_por_id() {
    let dir = temp_dir("celular");
    let mut history = History::load(&dir);
    assert!(history.import_text(&dir, "c1", " hola ", 5, true));
    assert!(!history.import_text(&dir, "c1", "hola", 5, true));
    assert!(!history.import_text(&dir, "c2", "   ", 6, false));
    history.push_item(&dir, text("pc", 10));
    let recent = history.recent(10);
    assert_eq!(recent[0].id, "c1", "lo fijado va primero");
    assert_eq!(history.recent(1).len(), 1);
    assert_eq!(history.find("otro", Some(&fingerprint_text("pc"))).unwrap().id, "id-pc");
    assert_eq!(history.delete_ids(&dir, &["c1".into(), "no-existe".into()]), 1);
    assert_eq!(everything(&history).len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn paginas_tira_y_busqueda_sobre_todo_el_historial() {
    let dir = temp_dir("paginas");
    let mut history = History::load(&dir);
    history.push_item(&dir, text("Reunión de AÑO nuevo", 1));
    history.push_item(&dir, text("#ff8800", 2));
    history.push_item(&dir, image(&dir, "a", "fa", 3));
    for n in 0..300 {
        history.push_item(&dir, text(&format!("fila {n}"), 10 + n));
    }
    let list = Query { strip: Some(false), ..Query::default() };
    let first = history.store.list(&list, 120);
    assert_eq!(first.len(), 120);
    assert_eq!(first[0].preview, "fila 299");
    let second = history.store.list(&list, 240);
    assert_eq!(second[..120].iter().map(|i| &i.id).collect::<Vec<_>>(), first.iter().map(|i| &i.id).collect::<Vec<_>>());
    assert_eq!(second[239].preview, "fila 60");
    assert_eq!(history.store.list(&list, 1000).len(), 301);

    // La tira: imágenes y colores.
    let strip = history.store.list(&Query { strip: Some(true), ..Query::default() }, 10);
    assert_eq!(strip.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["id-a", "id-#ff8800"]);

    // Lo más viejo se encuentra, sin tildes ni mayúsculas y en cualquier orden.
    let words = vec![fold("nuevo"), fold("reunión")];
    let found = history.store.list(&Query { words: &words, ..Query::default() }, 10);
    // Las imágenes pasan siempre: las filtra quien sabe lo que dicen.
    assert_eq!(found.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["id-a", "id-Reunión de AÑO nuevo"]);
    let stats = history.stats();
    assert_eq!((stats.items, stats.pinned), (303, 0));
    assert!(stats.bytes > 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// `cargo test -p atic-clipboard -- --ignored --nocapture medida`
#[test]
#[ignore]
fn medida_con_50_000_items() {
    use std::time::Instant;
    let dir = temp_dir("medida");
    let now = now_ms();
    let item = |n: u64| {
        let body = format!("copia número {n}: cargo test --locked -p atic-clipboard y algo más de texto para pesar como un párrafo corto");
        let mut item = text(&body, now - (50_000 - n) * 60_000);
        item.id = format!("m{n}");
        if n % 10 == 0 {
            item.kind = ClipboardKind::Image;
            item.text = None;
            item.preview = "Imagen 1280×720".into();
            item.image_path = Some(dir.join(format!("img-{n}.png")).to_string_lossy().into_owned());
            item.fingerprint = format!("img{n}");
        }
        item.pinned = n % 1000 == 1;
        item
    };
    let at = Instant::now();
    let items: Vec<_> = (0..50_000).map(item).collect();
    write_json(&dir, &items.iter().rev().cloned().collect::<Vec<_>>());
    let mut history = History::load(&dir);
    println!("migrar 50.000 desde JSON: {:?}", at.elapsed());
    drop(history);

    let at = Instant::now();
    history = History::load(&dir);
    println!("abrir ya migrado: {:?}", at.elapsed());

    let at = Instant::now();
    for n in 0..100 {
        history.push_item(&dir, text(&format!("recién copiado {n}"), now + n));
    }
    println!("copiar (promedio de 100): {:?}", at.elapsed() / 100);

    let at = Instant::now();
    let store = Store::open(&dir).unwrap();
    let list = store.list(&Query { strip: Some(false), pinned: Some(false), ..Query::default() }, 121);
    let strip = store.list(&Query { strip: Some(true), ..Query::default() }, 41);
    let pinned = store.list(&Query { strip: Some(false), pinned: Some(true), ..Query::default() }, usize::MAX);
    println!("abrir y primera página ({} + {} + {} fijados): {:?}", list.len(), strip.len(), pinned.len(), at.elapsed());

    let at = Instant::now();
    let words = vec![fold("número 17:")];
    let mut found = 0;
    store
        .scan(&Query { strip: Some(false), words: &words, ..Query::default() }, |_| {
            found += 1;
            found < 121
        })
        .unwrap();
    println!("buscar algo que está una vez (recorre todo): {:?}, {found}", at.elapsed());

    let at = Instant::now();
    let words = vec![fold("cargo"), fold("test")];
    let page = store.list(&Query { strip: Some(false), words: &words, ..Query::default() }, 121);
    println!("buscar algo común (primera página): {:?}, {}", at.elapsed(), page.len());

    let at = Instant::now();
    let stats = store.stats();
    println!("contar y pesar: {:?}, {} ítems, {} MB", at.elapsed(), stats.items, stats.bytes / 1_000_000);

    let at = Instant::now();
    let removed = history.apply_retention(&dir, 7);
    println!("borrar {removed} vencidos: {:?}", at.elapsed());
    let _ = std::fs::remove_dir_all(dir);
}
