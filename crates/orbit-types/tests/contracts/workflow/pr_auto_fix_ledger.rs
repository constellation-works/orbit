use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    PR_AUTO_FIX_OUT_OF_RUN_EVENT, PrAutoFixAttempt, PrAutoFixBlocker, PrAutoFixClaim,
    PrAutoFixDecision, PrAutoFixOutOfRunStart, PrAutoFixOutOfRunStartError, decide_pr_auto_fix,
    decide_pr_auto_fix_settled,
};
use serde_json::{Value, json};

fn attempt(number: u32, head: &str, run: &str) -> PrAutoFixAttempt {
    PrAutoFixAttempt {
        pr_number: "7".into(),
        head_sha: head.into(),
        blocker: PrAutoFixBlocker::FailedChecks,
        attempt: number,
        budget: 3,
        run_id: run.into(),
        crew: "fixer".into(),
        crew_source: "pool".into(),
    }
}

fn claim<'a>(head: &'a str, run: &'a str) -> PrAutoFixClaim<'a> {
    PrAutoFixClaim {
        pr_number: "7",
        head_sha: head,
        blocker: PrAutoFixBlocker::FailedChecks,
        run_id: run,
    }
}

#[test]
fn a_run_that_may_still_be_live_keeps_its_head_a_duplicate() {
    let attempts = [attempt(1, "h1", "run-a")];
    let decided = decide_pr_auto_fix(&attempts, &claim("h1", "run-b"), 3, "c", "s");
    assert!(
        matches!(decided, PrAutoFixDecision::Duplicate(_)),
        "{decided:?}"
    );
    let decided =
        decide_pr_auto_fix_settled(&attempts, &claim("h1", "run-b"), 3, "c", "s", &|_| false);
    assert!(
        matches!(decided, PrAutoFixDecision::Duplicate(_)),
        "{decided:?}"
    );
}

#[test]
fn an_ended_run_that_published_nothing_leaves_the_unspent_attempts_usable() {
    let attempts = [attempt(1, "h1", "run-a")];
    let decided =
        decide_pr_auto_fix_settled(&attempts, &claim("h1", "run-b"), 3, "c", "s", &|_| true);
    match decided {
        PrAutoFixDecision::Admit(next) => assert_eq!(next.attempt, 2),
        other => panic!("{other:?}"),
    }
    // The same run's poll of the head is still a duplicate.
    let decided =
        decide_pr_auto_fix_settled(&attempts, &claim("h1", "run-a"), 3, "c", "s", &|_| true);
    assert!(
        matches!(decided, PrAutoFixDecision::Duplicate(_)),
        "{decided:?}"
    );
}

#[test]
fn a_spent_budget_is_exhausted_even_on_an_unchanged_head() {
    let attempts = [
        attempt(1, "h1", "run-a"),
        attempt(2, "h1", "run-b"),
        attempt(3, "h1", "run-c"),
    ];
    let decided =
        decide_pr_auto_fix_settled(&attempts, &claim("h1", "run-d"), 3, "c", "s", &|_| true);
    assert!(
        matches!(decided, PrAutoFixDecision::Exhausted(_)),
        "{decided:?}"
    );
}

/// The notes a repair and a held hand-back were recorded with before the
/// typed decision, and the record each one holds.
fn recorded_starts() -> [(&'static str, PrAutoFixOutOfRunStart); 2] {
    let repair = PrAutoFixOutOfRunStart {
        pr_number: "7".into(),
        head_sha: "h1".into(),
        blocker: Some(PrAutoFixBlocker::FailedChecks),
        hold_code: None,
        source_run_id: "jrun-stopped".into(),
        resumed_run_id: "jrun-resumed".into(),
        drain_run_id: Some("jrun-drain".into()),
    };
    let held = PrAutoFixOutOfRunStart {
        blocker: None,
        hold_code: Some("delivery_evidence_stale".into()),
        drain_run_id: None,
        ..repair.clone()
    };
    [
        (
            concat!(
                r#"{"pr_number":"7","head_sha":"h1","blocker":"failed_checks","#,
                r#""source_run_id":"jrun-stopped","resumed_run_id":"jrun-resumed","#,
                r#""drain_run_id":"jrun-drain"}"#,
            ),
            repair,
        ),
        (
            concat!(
                r#"{"pr_number":"7","head_sha":"h1","hold_code":"delivery_evidence_stale","#,
                r#""source_run_id":"jrun-stopped","resumed_run_id":"jrun-resumed"}"#,
            ),
            held,
        ),
    ]
}

fn out_of_run_entry(note: Option<&str>, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(
        "2026-12-20T00:00:00Z".parse().unwrap(),
        "system",
        PR_AUTO_FIX_OUT_OF_RUN_EVENT,
    )
    .with_note(note.map(str::to_string))
    .with_decision(decision)
}

#[test]
fn pr_auto_fix_ledger_reads_an_out_of_run_start_from_its_decision_or_a_legacy_note() {
    let [(repair_note, _), (held_note, _)] = recorded_starts();
    for (note, start) in recorded_starts() {
        assert_eq!(
            serde_json::to_string(&start).unwrap(),
            note,
            "the record serializes to the note bytes older readers parse"
        );
        let legacy: TaskHistoryEntry = serde_json::from_value(json!({
            "at": "2026-12-20T00:00:00Z",
            "by": "system",
            "event": "pr_auto_fix_out_of_run",
            "note": note,
        }))
        .unwrap();
        let read = PrAutoFixOutOfRunStart::from_entry(&legacy).unwrap();
        assert_eq!(read, Some(start.clone()));

        let disagreeing = if note == repair_note {
            held_note
        } else {
            repair_note
        };
        for beside in [Some(note), Some(disagreeing), Some("not json"), None] {
            let decision = TaskDecision::PrAutoFixOutOfRunStart(start.clone());
            let typed = out_of_run_entry(beside, Some(decision));
            let read = PrAutoFixOutOfRunStart::from_entry(&typed).unwrap();
            assert_eq!(read, Some(start.clone()), "decision beside {beside:?}");
        }
    }
}

#[test]
fn pr_auto_fix_ledger_tells_an_unreadable_out_of_run_start_from_another_event() {
    let [(note, start), _] = recorded_starts();
    let foreign = TaskDecision::RunTransition {
        run_id: "jrun-resumed".into(),
    };
    assert!(matches!(
        PrAutoFixOutOfRunStart::from_entry(&out_of_run_entry(Some(note), Some(foreign))),
        Err(PrAutoFixOutOfRunStartError::MismatchedDecision)
    ));
    assert!(matches!(
        PrAutoFixOutOfRunStart::from_entry(&out_of_run_entry(None, None)),
        Err(PrAutoFixOutOfRunStartError::MissingNote)
    ));
    for unreadable in ["{", r#"{"pr_number":"7","resumed_run_id":"jrun-resumed"}"#] {
        assert!(matches!(
            PrAutoFixOutOfRunStart::from_entry(&out_of_run_entry(Some(unreadable), None)),
            Err(PrAutoFixOutOfRunStartError::Note(_))
        ));
    }
    let mut other = out_of_run_entry(
        Some(note),
        Some(TaskDecision::PrAutoFixOutOfRunStart(start)),
    );
    other.event = "pr_auto_fix_admitted".into();
    assert_eq!(PrAutoFixOutOfRunStart::from_entry(&other).unwrap(), None);
}

/// A build that does not know this decision kind (Orbit 0.62.0) loads the
/// whole history, keeps the entry unchanged and still finds the note it reads.
#[test]
fn pr_auto_fix_ledger_out_of_run_start_survives_a_reader_that_does_not_know_it() {
    for (note, start) in recorded_starts() {
        let decision = TaskDecision::PrAutoFixOutOfRunStart(start.clone());
        let written = serde_json::to_value(out_of_run_entry(Some(note), Some(decision))).unwrap();
        assert_eq!(written["note"], note);
        let mut expected: Value = serde_json::from_str(note).unwrap();
        expected["kind"] = json!("pr_auto_fix_out_of_run_start");
        assert_eq!(written["decision"], expected);

        // This build knows the kind, so stand in for one that does not by
        // giving the same payload a kind no build has.
        let mut unknown = written;
        unknown["decision"]["kind"] = json!("pr_auto_fix_out_of_run_start_unknown");
        let history = json!([
            {"at": "2026-12-19T00:00:00Z", "by": "system", "event": "created", "note": "legacy"},
            unknown,
            {"at": "2026-12-21T00:00:00Z", "by": "system", "event": "started", "note": null,
             "decision": {"kind": "workflow_admission", "workflow": "ship"}},
        ]);
        let loaded: Vec<TaskHistoryEntry> = serde_json::from_value(history.clone()).unwrap();
        assert_eq!(serde_json::to_value(&loaded).unwrap(), history);
        assert!(matches!(loaded[1].decision, Some(TaskDecision::Unknown(_))));
        let read: PrAutoFixOutOfRunStart =
            serde_json::from_str(loaded[1].note.as_deref().unwrap()).unwrap();
        assert_eq!(read, start, "the note alone still holds the record");
    }
}
