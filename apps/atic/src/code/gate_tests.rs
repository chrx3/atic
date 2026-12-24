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
fn solo_se_comprueba_a_quien_implemento_algo_que_alguien_espera() {
    let implement = Some("implementation");
    assert_eq!(entry(true, implement, true, Ended::Done, true), Entry::Check);
    assert_eq!(entry(false, implement, true, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, Some("review"), true, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, implement, false, Ended::Done, true), Entry::Skip);
    assert_eq!(entry(true, implement, true, Ended::Failed, true), Entry::Unchecked(Why::TurnFailed));
    assert_eq!(entry(true, implement, true, Ended::Cancelled, false), Entry::Unchecked(Why::TurnStopped));
    assert_eq!(entry(true, implement, true, Ended::Done, false), Entry::Unchecked(Why::GateOff));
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

#[test]
fn la_delegacion_guarda_las_rondas_pero_no_que_estaba_comprobando() {
    let delegation = Delegation {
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
        gate: Gate { rounds: 1, checking: true, sibling_waits: true, report: Some(failed()), ..Gate::default() },
    };
    let tag = delegation.to_tag();
    // Con esto el proceso del agente no cierra su sesión mientras tanto.
    assert_eq!(tag["gate"]["checking"], true);
    let restored = Delegation::from_tag(&tag).expect("tag");
    assert_eq!((restored.gate.rounds, restored.gate.checking, restored.gate.sibling_waits, restored.wake), (1, false, true, true));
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
