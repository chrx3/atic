use std::time::Instant;

use super::super::checks::CheckResult;
use super::*;

fn report(verdict: Verdict) -> Report {
    let mut report = Report::unchecked(Why::Stopped);
    report.verdict = verdict;
    report
}

fn failed() -> Report {
    let mut failed = report(Verdict::Failed);
    failed.results = vec![
        CheckResult { name: "lint".to_string(), status: Status::Passed, secs: 2, code: Some(0) },
        CheckResult { name: "test".to_string(), status: Status::Failed, secs: 9, code: Some(1) },
    ];
    failed.log = Some(PathBuf::from("/tmp/run.log"));
    failed.tail = "--- test ---\nesperaba 2, salió 3\n".to_string();
    failed
}

#[test]
fn solo_un_fallo_vuelve_al_hijo_y_a_lo_mas_dos_veces() {
    assert_eq!(next(&Verdict::Failed, 0, true), Next::Fix);
    assert_eq!(next(&Verdict::Failed, 1, true), Next::Fix);
    assert_eq!(next(&Verdict::Failed, MAX_ROUNDS, true), Next::Deliver);
    // Si nadie espera el resultado, otra ronda solo gasta cuota.
    assert_eq!(next(&Verdict::Failed, 0, false), Next::Deliver);
    for verdict in [Verdict::Passed, Verdict::Unchecked(Why::NotApproved), Verdict::Unchecked(Why::NoChecks)] {
        assert_eq!(next(&verdict, 0, true), Next::Deliver, "{verdict:?}");
    }
}

#[test]
fn solo_espera_tu_visto_bueno_lo_que_no_se_pudo_comprobar_por_eso() {
    let approval = Approval { repo: "/repo/.git".into(), checks: Vec::new() };
    let asked = Report { approval: Some(approval.clone()), ..report(Verdict::Unchecked(Why::NotApproved)) };
    let gate = Gate { report: Some(asked.clone()), ..Gate::default() };
    assert_eq!(gate.awaiting(), Some(&approval));
    // Ya se está comprobando, o el motivo fue otro: no hay nada que aprobar.
    assert_eq!(Gate { checking: true, report: Some(asked.clone()), ..Gate::default() }.awaiting(), None);
    assert_eq!(Gate { report: Some(Report { verdict: Verdict::Failed, ..asked }), ..Gate::default() }.awaiting(), None);
    assert_eq!(Gate::default().awaiting(), None);
}

#[test]
fn solo_se_comprueba_a_quien_implemento_algo_que_alguien_espera() {
    let implement = Some("implementation");
    assert_eq!(entry(true, implement, false, true, Ended::Done, true), Entry::Check);
    assert_eq!(entry(false, implement, false, true, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, Some("review"), false, true, Ended::Done, true), Entry::Skip);
    // Un revisor, ni con el rol cambiado.
    assert_eq!(entry(true, implement, true, true, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, implement, false, false, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, implement, false, true, Ended::Failed, true), Entry::Unchecked(Why::TurnFailed));
    assert_eq!(entry(true, implement, false, true, Ended::Cancelled, false), Entry::Unchecked(Why::TurnStopped));
    assert_eq!(entry(true, implement, false, true, Ended::Done, false), Entry::Unchecked(Why::GateOff));
    assert!(left_out_note(0).is_empty());
    assert!(left_out_note(2).contains("2 archivo(s)"));
}

#[test]
fn el_padre_y_el_hijo_leen_que_fallo() {
    let text = verdict_text(&failed(), MAX_ROUNDS);
    assert!(text.contains("FALLÓ tras 2 rondas") && text.contains("`test` (código 1)") && !text.contains("lint"), "{text}");
    assert!(text.contains("/tmp/run.log") && text.contains("salió 3"));
    let fix = fix_text(&failed(), 1);
    assert!(fix.contains("ronda 1 de 2") && fix.contains("salió 3") && fix.contains("No desactives"), "{fix}");

    let mut passed = report(Verdict::Passed);
    passed.results = vec![CheckResult { name: "test".to_string(), status: Status::Passed, secs: 4, code: Some(0) }];
    passed.definition_changed = true;
    let text = verdict_text(&passed, 1);
    assert!(text.contains("PASÓ tras 1 ronda") && text.contains("versión de la base"), "{text}");

    let text = verdict_text(&report(Verdict::Unchecked(Why::NotApproved)), 0);
    assert!(text.contains("no se comprobó") && text.contains("No los apruebes"), "{text}");
}

fn finished_turn(reply: &str) -> FinishedTurn {
    FinishedTurn {
        key: "c2".to_string(),
        ended: Ended::Done,
        reply: reply.to_string(),
        title: "t".to_string(),
        parent: "c1".to_string(),
        backend: "claude".to_string(),
        role: Some("implementation".to_string()),
        elapsed: Duration::ZERO,
        pending: true,
        checks: None,
    }
}

#[test]
fn sin_nada_que_comprobar_la_respuesta_llega_tal_cual() {
    for why in [Why::NoChecks, Why::NoneApplies, Why::GateOff] {
        let mut turn = finished_turn("Listo.");
        annotate(&mut turn, &report(Verdict::Unchecked(why)), 0);
        assert_eq!(turn.reply, "Listo.");
        assert_eq!(turn.checks.expect("va como dato")["verdict"], "unchecked");
    }
    let mut turn = finished_turn("Listo.");
    annotate(&mut turn, &report(Verdict::Unchecked(Why::LowDisk("3.2".to_string()))), 0);
    assert!(turn.reply.contains("3.2 GB") && turn.reply.ends_with("Listo."), "{}", turn.reply);
}

#[test]
fn si_la_cuota_corta_el_arreglo_llegan_el_veredicto_y_el_aviso() {
    let cut = "Se cortó porque se acabó la cuota de Claude.";
    let mut turn = finished_turn(cut);
    turn.ended = Ended::Failed;
    let mut report = failed();
    report.add_note("El turno de arreglo no terminó: el turno terminó con error");
    annotate(&mut turn, &report, 1);
    assert!(turn.reply.starts_with("Comprobación de Atic: FALLÓ tras 1 ronda") && turn.reply.ends_with(cut), "{}", turn.reply);
}

#[test]
fn el_revisor_recibe_el_veredicto_sin_la_salida_y_no_revisa_lo_que_fallo() {
    let mut long = failed();
    long.tail = "salida enorme\n".repeat(500);
    long.approval = Some(Approval { repo: "/r".to_string(), checks: Vec::new() });
    let value = report_json(&long, 2);
    assert!(value.get("approval").is_none());
    let summary = value["summary"].as_str().expect("resumen");
    assert!(summary.contains("FALLÓ tras 2 rondas") && !summary.contains("salida enorme") && summary.len() < 600, "{summary}");
    assert!(checks_failed(&json!({ "checks": value })));
    for other in [Verdict::Passed, Verdict::Unchecked(Why::NotApproved)] {
        assert!(!checks_failed(&json!({ "checks": report_json(&report(other), 0) })));
    }
    assert!(!checks_failed(&json!({ "status": "done" })));
}

#[test]
fn si_atic_se_cerro_comprobando_se_comprueba_de_nuevo_y_se_entrega_una_vez() {
    use super::super::delegation_log::{self as log, App, Claim, Disk, Standing, World};
    let mut delegation = delegation();
    delegation.gate.checking = true;
    let entry = log::Entry { session: "hijo".into(), parent_session: "madre".into(), delegation: delegation.to_tag(), working: true, owed: true, turn: 100, app: 10, ..Default::default() };
    let me = App { pid: 20, daemon: 21 };
    let none = |_: &str| None;
    // Mientras la otra app siga abierta comprobando, aquí no se toca.
    let both = |_: u32| true;
    assert_eq!(log::standing(&entry, me, &World { alive: &both, mark: &none }), Standing::Busy);
    // Se cerró: queda suelto, se sabe que hay que comprobar y se entrega una sola vez.
    let only_me = |pid: u32| pid == me.pid || pid == me.daemon;
    let world = World { alive: &only_me, mark: &none };
    assert_eq!(log::standing(&entry, me, &world), Standing::Free);
    let restored = Delegation::from_tag(&entry.delegation).expect("tag");
    assert!(restored.gate.interrupted && !restored.gate.checking);
    let mut disk = Disk { apps: vec![me], entries: vec![entry] };
    assert_eq!(log::claim(&mut disk, "hijo", 100, "madre", me, &world), Claim::Deliver);
    assert_eq!(log::claim(&mut disk, "hijo", 100, "madre", me, &world), Claim::Done);
}

/// Un hijo que implementa, con rondas pedidas.
fn delegation() -> Delegation {
    Delegation {
        parent: "c1".to_string(),
        parent_session: None,
        root: "c1".to_string(),
        depth: 1,
        role: Some("implementation".to_string()),
        backend: "claude".to_string(),
        account: None,
        permission_mode: None,
        external: false,
        started: Instant::now(),
        wake: true,
        waiters: Vec::new(),
        last: None,
        owns: Vec::new(),
        worktree: None,
        hold: None,
        turn: 100,
        gate: Gate { rounds: 1, checking: false, sibling_waits: true, report: Some(failed()), ..Gate::default() },
    }
}

#[test]
fn la_delegacion_guarda_las_rondas_pero_no_que_estaba_comprobando() {
    let mut delegation = delegation();
    delegation.gate.checking = true;
    let tag = delegation.to_tag();
    assert_eq!(tag["gate"]["checking"], true);
    let restored = Delegation::from_tag(&tag).expect("tag");
    assert_eq!((restored.gate.rounds, restored.gate.checking, restored.gate.sibling_waits, restored.wake), (1, false, true, true));
    assert!(restored.gate.interrupted);
    assert!(restored.gate.failed());

    // Un tag de antes de la compuerta sigue valiendo.
    let mut old = tag.clone();
    old.as_object_mut().unwrap().remove("gate");
    assert_eq!(Delegation::from_tag(&old).expect("tag viejo").gate, Gate::default());
}

#[test]
fn sin_git_no_se_reusa_ningun_resultado() {
    let dir = std::env::temp_dir().join(format!("atic-gate-sin-git-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(stamp(&dir), None);
}

#[test]
fn atic_check_contesta_con_un_estado_que_se_entiende() {
    let reply = check_reply(&failed());
    assert_eq!(reply["status"], "failed");
    assert_eq!(reply["results"][1]["name"], "test");
    assert_eq!(check_reply(&report(Verdict::Unchecked(Why::NotApproved)))["status"], "not_approved");
    assert_eq!(check_reply(&report(Verdict::Unchecked(Why::NoChecks)))["status"], "no_checks");
}
