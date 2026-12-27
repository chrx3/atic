use super::*;
use std::sync::atomic::AtomicUsize;

fn folder(name: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("atic-checks-{name}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Atic", "-c", "user.email=atic@example.com", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Un repo con un commit que declara `checks`; devuelve su carpeta y ese commit.
fn repo(name: &str, checks: &str) -> (PathBuf, String) {
    let dir = folder(name);
    git(&dir, &["init", "-q"]);
    // También para el git de `restore`, que no pasa por `git` de aquí.
    git(&dir, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(dir.join(".atic")).unwrap();
    std::fs::write(dir.join(CHECKS_FILE), checks).unwrap();
    std::fs::write(dir.join("app.txt"), "uno\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "base"]);
    let base = git(&dir, &["rev-parse", "HEAD"]);
    (dir, base)
}

fn check(name: &str, program: &str, args: &[&str]) -> Check {
    Check {
        name: name.to_string(),
        run: format!("{program} {}", args.join(" ")),
        program: program.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        dir: String::new(),
        timeout_s: 60,
        heavy: false,
        paths: Vec::new(),
        env: BTreeMap::new(),
    }
}

/// Corre en `dir`, sin piso de disco.
fn run_in(checks: &[&Check], dir: &Path, env: &[(String, String)], cache: Option<&Path>, cancel: &Cancel, progress: &dyn Fn(Progress)) -> Run {
    run(checks, &Place { root: dir, env, cache, log: &dir.join("run.log"), min_free: 0 }, cancel, progress)
}

fn approval(repo: &str, checks: &[Check]) -> Approval {
    Approval { repo: repo.to_string(), checks: checks.to_vec() }
}

fn evaluate_in(dir: &Path, base: Option<&str>, restore: bool) -> Report {
    let request = Request { dir: dir.to_path_buf(), base: base.map(str::to_string), restore, key: "c9".to_string(), ..Request::default() };
    evaluate(&request, &Cancel::default(), &|_| {})
}

#[test]
fn el_archivo_se_valida_y_no_sale_del_repo() {
    let checks = parse(r#"{"checks":[{"name":"test","run":"npm run test","cwd":"web/","timeout_s":99999,"heavy":true,"paths":["web/","*.json"]}],"otra_cosa":1}"#).unwrap();
    assert_eq!(checks[0].program, "npm");
    assert_eq!(checks[0].args, ["run", "test"]);
    assert_eq!((checks[0].dir.as_str(), checks[0].timeout_s, checks[0].heavy), ("web", MAX_TIMEOUT_S, true));
    assert_eq!(checks[0].paths, ["web/", "*.json"]);
    for bad in [
        r#"{"checks":[{"name":"a","run":""}]}"#,
        r#"{"checks":[{"name":" ","run":"x"}]}"#,
        r#"{"checks":[{"name":"a","run":"x","cwd":"../fuera"}]}"#,
        r#"{"checks":[{"name":"a","run":"x","cwd":"/etc"}]}"#,
        r#"{"checks":[{"name":"a","run":"x"},{"name":"a","run":"y"}]}"#,
        r#"{"checks":[{"name":"a","run":"x","heavi":true}]}"#,
        "no es json",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn cualquier_cambio_en_lo_que_corre_vuelve_a_pedir_aprobacion() {
    let dir = folder("aprobacion");
    let base = check("test", "npm", &["test"]);
    trust_in(&dir, &approval("/repo", std::slice::from_ref(&base))).unwrap();
    assert!(trusted_in(&dir, "/repo", std::slice::from_ref(&base)));
    assert!(!trusted_in(&dir, "/otro", std::slice::from_ref(&base)));
    for changed in [
        check("test", "npm", &["test", "--watch"]),
        check("otro", "npm", &["test"]),
        Check { dir: "web".to_string(), ..base.clone() },
        Check { heavy: true, ..base.clone() },
        Check { timeout_s: 61, ..base.clone() },
        Check { paths: vec!["src/".to_string()], ..base.clone() },
        Check { env: BTreeMap::from([("A".to_string(), "1".to_string())]), ..base.clone() },
    ] {
        assert!(!trusted_in(&dir, "/repo", std::slice::from_ref(&changed)), "{changed:?}");
        // Lo que se muestra para aprobar dice la diferencia.
        assert_ne!(base.label(), changed.label(), "{changed:?}");
    }
    assert!(!trusted_in(&dir, "/repo", &[base.clone(), base.clone()]));
}

#[test]
fn aprobar_no_borra_lo_aprobado_antes_ni_con_el_archivo_danado() {
    let dir = folder("confianza");
    let first = [check("a", "true", &[])];
    let second = [check("b", "true", &[])];
    let writers: Vec<_> = (0..4)
        .map(|n| {
            let (dir, checks) = (dir.clone(), first.to_vec());
            std::thread::spawn(move || trust_in(&dir, &approval(&format!("/r{n}"), &checks)).unwrap())
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    assert!((0..4).all(|n| trusted_in(&dir, &format!("/r{n}"), &first)));

    let path = dir.join(TRUST_FILE);
    std::fs::write(&path, "{ a medias").unwrap();
    assert!(!trusted_in(&dir, "/r0", &first), "dañado no aprueba nada");
    trust_in(&dir, &approval("/nuevo", &second)).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(format!("{TRUST_FILE}.invalido"))).unwrap(), "{ a medias");
    assert!(trusted_in(&dir, "/nuevo", &second));

    // Sin poder leerlo no se escribe encima.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(trust_in(&dir, &approval("/r0", &first)).is_err());
    assert!(path.is_dir());
}

#[test]
fn el_env_del_archivo_se_valida_y_lo_que_se_lee_no_se_esconde() {
    let checks = parse(r#"{"checks":[{"name":"t","run":"x","env":{"CARGO_TARGET_DIR":"${CACHE}/target"}}]}"#).unwrap();
    assert_eq!(checks[0].label(), format!("t: x · env CARGO_TARGET_DIR=${{CACHE}}/target"));
    for bad in [
        r#"{"checks":[{"name":"a","run":"x","env":{"PATH":"/tmp"}}]}"#,
        r#"{"checks":[{"name":"a","run":"x","env":{"ATIC_HUB_JSON":"y"}}]}"#,
        r#"{"checks":[{"name":"a","run":"x","env":{"DYLD_INSERT_LIBRARIES":"y"}}]}"#,
        r#"{"checks":[{"name":"a","run":"x","env":{"A":"uno\ndos"}}]}"#,
        "{\"checks\":[{\"name\":\"a\",\"run\":\"x \u{202e}y\"}]}",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(parse(&format!(r#"{{"checks":[{{"name":"a","run":"{}"}}]}}"#, "x".repeat(MAX_TEXT + 1))).is_err());
}

#[test]
fn los_globs_eligen_por_lo_que_cambio() {
    for (pattern, path, matches) in [
        ("src/", "src/a/b.ts", true),
        ("src", "src/a.ts", true),
        ("src/", "srcx/a.ts", false),
        ("*.rs", "crates/a/src/lib.rs", true),
        ("*.rs", "a.rsx", false),
        ("Cargo.toml", "Cargo.toml", true),
        ("web/**/*.ts", "web/a/b/c.ts", true),
        ("web/**/*.ts", "web/c.ts", true),
        ("web/*.ts", "web/a/c.ts", false),
        ("apps/*/src/", "apps/uno/src/main.go", true),
    ] {
        assert_eq!(glob_matches(pattern, path), matches, "{pattern} {path}");
    }
    let mut web = check("web", "npm", &["test"]);
    web.paths = vec!["web/".to_string()];
    let all = [web, check("siempre", "true", &[])];
    let names = |only: &[String], changed: Option<&[String]>| select(&all, only, changed).map(|found| found.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
    assert_eq!(names(&[], Some(&["api/a.go".to_string()])).unwrap(), ["siempre"]);
    assert_eq!(names(&[], None).unwrap(), ["web", "siempre"]);
    assert_eq!(names(&["web".to_string()], Some(&[])).unwrap(), ["web"]);
    assert!(names(&["nada".to_string()], None).is_err());
}

#[test]
fn sin_aprobacion_no_corre_nada_y_cambiar_la_lista_la_invalida() {
    let (dir, _) = repo("aprobar", r#"{"checks":[{"name":"estado","run":"git status"}]}"#);
    let report = evaluate_in(&dir, None, false);
    assert_eq!(report.verdict, Verdict::Unchecked(Why::NotApproved));
    assert!(report.results.is_empty() && report.log.is_none());
    let approval = report.approval.expect("qué aprobar");
    assert_eq!(approval.commands(), ["estado: git status"]);
    assert!(pending().iter().any(|asked| asked.repo == approval.repo));

    trust(&approval);
    assert!(!pending().iter().any(|asked| asked.repo == approval.repo));
    let report = evaluate_in(&dir, None, false);
    assert_eq!(report.verdict, Verdict::Passed, "{report:?}");

    std::fs::write(dir.join(CHECKS_FILE), r#"{"checks":[{"name":"estado","run":"git log"}]}"#).unwrap();
    assert_eq!(evaluate_in(&dir, None, false).verdict, Verdict::Unchecked(Why::NotApproved));
}

#[test]
fn el_subagente_no_cambia_lo_que_lo_comprueba() {
    let (dir, base) = repo("base", r#"{"checks":[{"name":"estricto","run":"git cat-file -e HEAD:no-existe"}]}"#);
    // Desactiva el check en su rama.
    std::fs::write(dir.join(CHECKS_FILE), r#"{"checks":[{"name":"estricto","run":"git --version"}]}"#).unwrap();
    git(&dir, &["commit", "-qam", "aflojar"]);
    let asked = evaluate_in(&dir, Some(&base), false);
    let approval = asked.approval.expect("qué aprobar");
    assert_eq!(approval.commands(), ["estricto: git cat-file -e HEAD:no-existe"]);
    assert!(asked.definition_changed);
    trust(&approval);
    let report = evaluate_in(&dir, Some(&base), false);
    assert_eq!(report.verdict, Verdict::Failed);
    assert!(report.definition_changed && report.log.is_some());
}

#[test]
fn lo_que_ensucian_los_checks_se_devuelve_sin_perderlo() {
    let (dir, base) = repo("sucio", r#"{"checks":[{"name":"a","run":"git --version"}]}"#);
    std::fs::write(dir.join("mio.txt"), "sin commitear\n").unwrap();
    let before: HashSet<String> = dirty(&dir).unwrap().into_iter().map(|(_, path)| path).collect();
    std::fs::write(dir.join("app.txt"), "pisado\n").unwrap();
    std::fs::write(dir.join("generado.txt"), "nuevo\n").unwrap();
    let log = folder("sucio-log").join("run.log");
    assert_eq!(restore(&dir, &before, &log), 2);
    assert_eq!(std::fs::read_to_string(dir.join("app.txt")).unwrap(), "uno\n");
    assert!(!dir.join("generado.txt").exists());
    assert_eq!(std::fs::read_to_string(log.with_extension("restos").join("generado.txt")).unwrap(), "nuevo\n");
    assert!(std::fs::read_to_string(&log).unwrap().contains("+pisado"));
    // Lo que ya estaba sin commitear no se toca.
    assert_eq!(std::fs::read_to_string(dir.join("mio.txt")).unwrap(), "sin commitear\n");
    assert!(changed_files(&dir, &base).unwrap().contains(&"mio.txt".to_string()));
}

#[test]
fn lo_pesado_va_de_a_uno_y_la_espera_se_cancela() {
    let queue = Queue::new();
    let running = AtomicUsize::new(0);
    let most = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let _permit = queue.acquire(&Cancel::default(), || {}).expect("turno");
                most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                running.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    assert_eq!(most.load(Ordering::SeqCst), 1);

    let held = queue.acquire(&Cancel::default(), || {}).expect("libre");
    let cancel = Cancel::default();
    let waited = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let second = scope.spawn(|| queue.acquire(&cancel, || waited.store(true, Ordering::SeqCst)).is_some());
        while !waited.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        assert!(!second.join().unwrap());
    });
    drop(held);
    // El cancelado no dejó la fila trabada.
    assert!(queue.acquire(&Cancel::default(), || {}).is_some());
}

/// El nieto (lo que de verdad trabaja) muere con el check, no solo el hijo directo.
#[cfg(unix)]
#[test]
fn pasarse_del_tiempo_mata_el_arbol_entero() {
    let dir = folder("arbol");
    let mut slow = check("lento", "sh", &["-c", "sleep 30 & echo $! > nieto; wait"]);
    slow.timeout_s = 1;
    let started = Instant::now();
    let Run { results, tail, .. } = run_in(&[&slow], &dir, &[], None, &Cancel::default(), &|_| {});
    assert_eq!(results[0].status, Status::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(tail.contains("se pasó del tiempo"), "{tail}");
    let pid = std::fs::read_to_string(dir.join("nieto")).unwrap().trim().to_string();
    let alive = || Command::new("kill").args(["-0", &pid]).stderr(Stdio::null()).status().is_ok_and(|status| status.success());
    let asked = Instant::now();
    while alive() && asked.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(), "quedó vivo el nieto {pid}");
}

#[cfg(unix)]
#[test]
fn cancelar_corta_lo_que_corre_y_lo_que_falta() {
    let dir = folder("cancelar");
    let slow = check("lento", "sleep", &["30"]);
    let next = check("siguiente", "true", &[]);
    let cancel = Cancel::default();
    let started = Instant::now();
    let Run { results, .. } = run_in(&[&slow, &next], &dir, &[], None, &cancel, &|_| cancel.cancel());
    assert_eq!(results.iter().map(|r| r.status).collect::<Vec<_>>(), [Status::Cancelled]);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[cfg(unix)]
#[test]
fn corre_todos_con_el_entorno_del_worktree_y_resume_lo_que_fallo() {
    let dir = folder("entorno");
    let bad = check("malo", "sh", &["-c", "echo roto $MI_TARGET; exit 3"]);
    let good = check("bueno", "true", &[]);
    let env = [("MI_TARGET".to_string(), "aparte".to_string())];
    let Run { results, tail, .. } = run_in(&[&bad, &good], &dir, &env, None, &Cancel::default(), &|_| {});
    assert_eq!(results.iter().map(|r| (r.status, r.code)).collect::<Vec<_>>(), [(Status::Failed, Some(3)), (Status::Passed, Some(0))]);
    assert!(tail.contains("--- malo ---") && tail.contains("roto aparte") && !tail.contains("bueno"), "{tail}");
}

#[cfg(unix)]
#[test]
fn el_check_usa_la_cache_del_repo_y_no_ve_la_sesion_de_atic() {
    let dir = folder("cache");
    let cache = folder("cache-compartida").join("repo");
    let mut echo = check("eco", "sh", &["-c", "test -d \"${DESTINO%/target}\" && echo destino=$DESTINO sesion=[$ATIC_HUB_JSON$ATIC_SESSION$ATIC_OTRA]; exit 1"]);
    echo.env = BTreeMap::from([("DESTINO".to_string(), "${CACHE}/target".to_string())]);
    let env = [("ATIC_HUB_JSON".to_string(), "hub".to_string()), ("ATIC_SESSION".to_string(), "c1".to_string()), ("ATIC_OTRA".to_string(), "x".to_string())];
    let Run { tail, .. } = run_in(&[&echo], &dir, &env, Some(&cache), &Cancel::default(), &|_| {});
    assert!(tail.contains(&format!("destino={}/target sesion=[]", cache.display())), "{tail}");
}

#[test]
fn la_cache_es_una_por_repo() {
    let here = cache_dir("/a/proyecto/.git").expect("carpeta de datos de prueba");
    assert!(here.file_name().unwrap().to_string_lossy().starts_with("proyecto-"), "{here:?}");
    assert_eq!(here, cache_dir("/a/proyecto/.git").unwrap());
    assert_ne!(here, cache_dir("/b/proyecto/.git").unwrap());
}

#[test]
fn sin_disco_lo_pesado_no_corre() {
    let dir = folder("disco");
    let light = check("liviano", "git", &["--version"]);
    let mut heavy = check("pesado", "git", &["--version"]);
    heavy.heavy = true;
    let all = [&light, &heavy, &light];
    let run = run(&all, &Place { root: &dir, env: &[], cache: None, log: &dir.join("run.log"), min_free: u64::MAX }, &Cancel::default(), &|_| {});
    assert_eq!(run.results.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["liviano"]);
    // En un sistema que no dice cuánto queda, no se frena nada.
    if crate::system::disk_space(&dir).is_some() {
        assert!(run.low_disk.is_some());
    }
}

#[test]
fn el_turno_de_compilar_tambien_vale_entre_dos_atic() {
    let path = folder("candado").join(HEAVY_LOCK_FILE);
    let other = lock_file(Some(&path), &Cancel::default(), || {}).expect("libre").expect("con candado");
    let cancel = Cancel::default();
    let waited = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let second = scope.spawn(|| lock_file(Some(&path), &cancel, || waited.store(true, Ordering::SeqCst)).is_some());
        while !waited.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        assert!(!second.join().unwrap());
    });
    // Al soltarlo (o morir el proceso) pasa al siguiente. Puede tardar un instante: otra prueba
    // que justo lanza un proceso hereda el candado hasta que ese proceso parte.
    drop(other);
    let started = Instant::now();
    let next = lock_file(Some(&path), &Cancel::default(), || assert!(started.elapsed() < Duration::from_secs(5), "no se soltó"));
    assert!(next.is_some_and(|file| file.is_some()));
}

#[test]
fn las_sugerencias_salen_de_lo_que_hay_y_no_pisan_el_archivo() {
    let dir = folder("sugerir");
    assert!(suggest(&dir).is_empty());
    assert!(write_suggestion(&dir).is_err());
    std::fs::write(dir.join("package.json"), r#"{"scripts":{"test":"vitest","lint":"eslint .","dev":"vite"}}"#).unwrap();
    std::fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
    std::fs::write(dir.join("go.mod"), "module x\n").unwrap();
    let runs: Vec<String> = suggest(&dir).into_iter().map(|check| check.run).collect();
    assert!(runs.contains(&"pnpm run lint".to_string()) && runs.contains(&"pnpm run test".to_string()), "{runs:?}");
    assert!(runs.contains(&"go test ./...".to_string()), "{runs:?}");
    assert!(!runs.iter().any(|run| run.contains("dev")));
    let path = write_suggestion(&dir).unwrap();
    let written = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written.len(), runs.len());
    assert!(write_suggestion(&dir).is_err(), "no pisa el que ya está");
}

#[test]
fn el_informe_viaja_con_su_veredicto() {
    for why in [Why::NoChecks, Why::Error("sin git".to_string())] {
        let report = Report::unchecked(why);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["verdict"], "unchecked");
        assert_eq!(serde_json::from_value::<Report>(value).unwrap(), report);
    }
    let mut report = Report::unchecked(Why::Stopped);
    report.verdict = Verdict::Failed;
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(value["verdict"], "failed");
    assert_eq!(serde_json::from_value::<Report>(value).unwrap(), report);
}
