use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord, PR_AUTO_FIX_ADMITTED_EVENT,
    PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, PR_AUTO_FIX_OUT_OF_RUN_EVENT,
    PR_AUTO_FIX_PUSHED_EVENT, PR_CHECKS_RETRIGGER_EVENT, PrAutoFixAttempt, PrAutoFixBlocker,
    PrAutoFixClaim, PrAutoFixDecision, PrAutoFixNoEditRerun, PrAutoFixOutOfRunStart,
    PrAutoFixOutOfRunStartError, PrChecksRetrigger, PrLedgerError, decide_pr_auto_fix,
    decide_pr_auto_fix_settled, pr_auto_fix_attempts, pr_auto_fix_head_chain,
    pr_auto_fix_no_edit_reruns, pr_auto_fix_out_of_run_starts, pr_auto_fix_pushes,
};
use serde_json::{Value, json};

/// The note the first attempt on `h1` was recorded with before the typed
/// decision, which Orbit 0.62.0 still reads.
const ADMITTED_NOTE: &str = concat!(
    r#"{"pr_number":"7","head_sha":"h1","blocker":"failed_checks","attempt":1,"#,
    r#""budget":3,"run_id":"run-a","crew":"fixer","crew_source":"pool"}"#,
);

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
        failure: None,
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

fn admitted_entry(note: Option<&str>, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        event: PR_AUTO_FIX_ADMITTED_EVENT.into(),
        ..out_of_run_entry(note, decision)
    }
}

/// `recorded` as admission writes it (`typed`) or as it was written before the
/// typed decision.
fn recorded_attempt(recorded: &PrAutoFixAttempt, typed: bool) -> TaskHistoryEntry {
    let note = serde_json::to_string(recorded).unwrap();
    let decision = typed.then(|| TaskDecision::PrAutoFixAdmitted(recorded.clone()));
    admitted_entry(Some(&note), decision)
}

#[test]
fn pr_auto_fix_ledger_reads_an_attempt_from_its_decision_or_a_legacy_note() {
    let first = attempt(1, "h1", "run-a");
    assert_eq!(serde_json::to_string(&first).unwrap(), ADMITTED_NOTE);
    let legacy: TaskHistoryEntry = serde_json::from_value(json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": "pr_auto_fix_admitted",
        "note": ADMITTED_NOTE,
    }))
    .unwrap();
    assert_eq!(PrAutoFixAttempt::from_entry(&legacy), Some(first));

    let second = attempt(2, "h2", "run-b");
    for beside in [Some(ADMITTED_NOTE), Some("not json"), None] {
        let decision = TaskDecision::PrAutoFixAdmitted(second.clone());
        let typed = admitted_entry(beside, Some(decision));
        assert_eq!(
            PrAutoFixAttempt::from_entry(&typed),
            Some(second.clone()),
            "decision beside {beside:?}"
        );
        let read = pr_auto_fix_attempts(&[typed], "7").unwrap();
        assert_eq!(read, std::slice::from_ref(&second));
    }
}

#[test]
fn pr_auto_fix_ledger_finds_no_attempt_in_an_unreadable_note_or_another_decision() {
    let foreign = TaskDecision::RunTransition {
        run_id: "run-a".into(),
        failure: None,
    };
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    let mut other_event = recorded_attempt(&attempt(1, "h1", "run-a"), true);
    other_event.event = PR_AUTO_FIX_OUT_OF_RUN_EVENT.into();
    for entry in [
        admitted_entry(None, None),
        admitted_entry(Some("{"), None),
        admitted_entry(Some(r#"{"pr_number":"7","head_sha":"h1"}"#), None),
    ] {
        assert_eq!(PrAutoFixAttempt::from_entry(&entry), None, "{entry:?}");
        // The budget reader refuses what a reporting reader leaves out.
        pr_auto_fix_attempts(&[entry], "7").unwrap_err();
    }
    for entry in [
        admitted_entry(Some(ADMITTED_NOTE), Some(foreign)),
        admitted_entry(Some(ADMITTED_NOTE), Some(unknown)),
        other_event,
    ] {
        assert_eq!(PrAutoFixAttempt::from_entry(&entry), None, "{entry:?}");
        assert_eq!(pr_auto_fix_attempts(&[entry], "7").unwrap(), []);
    }
}

/// A missing or malformed note is an error naming its event and time from
/// every ledger reader, whichever pull request is asked about, and beside
/// readable entries written before the typed decisions.
#[test]
fn pr_auto_fix_ledger_refuses_an_unreadable_note_by_event_and_time() {
    type Reader = fn(&[TaskHistoryEntry], &str) -> Result<usize, PrLedgerError>;
    let readers: [(&str, &str, Reader); 6] = [
        (PR_AUTO_FIX_ADMITTED_EVENT, ADMITTED_NOTE, |history, pr| {
            pr_auto_fix_attempts(history, pr).map(|read| read.len())
        }),
        (
            PR_AUTO_FIX_PUSHED_EVENT,
            r#"{"pr_number":"7","from_head_sha":"h1","to_head_sha":"h2","blocker":"conflict","run_id":"run-a"}"#,
            |history, pr| pr_auto_fix_pushes(history, pr).map(|read| read.len()),
        ),
        (
            PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
            r#"{"pr_number":"7","head_sha":"h1","run_id":"run-a","attempt":1}"#,
            |history, pr| pr_auto_fix_no_edit_reruns(history, pr).map(|read| read.len()),
        ),
        (
            PR_AUTO_FIX_OUT_OF_RUN_EVENT,
            r#"{"pr_number":"7","head_sha":"h1","source_run_id":"run-a","resumed_run_id":"run-b"}"#,
            |history, pr| pr_auto_fix_out_of_run_starts(history, pr).map(|read| read.len()),
        ),
        (
            MERGE_QUOTA_RECOVERY_EVENT,
            r#"{"pr_number":"7","source_run_id":"run-a","resumed_run_id":"run-b","reset_epoch_seconds":1,"reset_at":"1970-01-01T00:00:01Z","attempt":1,"drain_run_id":"run-c"}"#,
            |history, _| {
                let mut read = 0;
                for entry in history {
                    read += MergeQuotaRecoveryRecord::from_ledger_entry(entry)?
                        .iter()
                        .count();
                }
                Ok(read)
            },
        ),
        (
            PR_CHECKS_RETRIGGER_EVENT,
            r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1700000000000,"run_id":null}"#,
            |history, _| {
                let mut read = 0;
                for entry in history {
                    read += PrChecksRetrigger::from_ledger_entry(entry)?.iter().count();
                }
                Ok(read)
            },
        ),
    ];
    for (event, legacy, read) in readers {
        let entry = |note: Option<&str>| TaskHistoryEntry {
            event: event.into(),
            ..out_of_run_entry(note, None)
        };
        assert_eq!(read(&[entry(Some(legacy))], "7"), Ok(1), "{event}");
        for note in [None, Some("{"), Some("{}"), Some("one line")] {
            let unreadable = entry(note);
            let at = unreadable.at.to_rfc3339();
            for pr in ["7", "8"] {
                let history = [entry(Some(legacy)), unreadable.clone()];
                let error = read(&history, pr).unwrap_err().to_string();
                assert!(
                    error.contains(event) && error.contains(&at),
                    "{event} {note:?} #{pr}: {error}"
                );
            }
        }
    }
}

#[test]
fn pr_auto_fix_ledger_spends_one_budget_across_legacy_and_typed_attempts() {
    let attempts = [
        attempt(1, "h1", "run-a"),
        attempt(2, "h2", "run-b"),
        attempt(3, "h3", "run-c"),
    ];
    for shapes in [[false, true, false], [true, false, true]] {
        let history: Vec<_> = attempts
            .iter()
            .zip(shapes)
            .map(|(attempt, typed)| recorded_attempt(attempt, typed))
            .collect();
        let decide = |history: &[TaskHistoryEntry]| {
            decide_pr_auto_fix(
                &pr_auto_fix_attempts(history, "7").unwrap(),
                &claim("h4", "run-d"),
                PR_AUTO_FIX_BUDGET,
                "c",
                "s",
            )
        };
        match decide(&history[..2]) {
            PrAutoFixDecision::Admit(last) => assert_eq!(last.attempt, PR_AUTO_FIX_BUDGET),
            other => panic!("two attempts leave one repair: {other:?}"),
        }
        assert_eq!(
            decide(&history),
            PrAutoFixDecision::Exhausted(attempts.to_vec()),
            "typed: {shapes:?}"
        );
    }
}

/// A build that does not know this decision kind (Orbit 0.62.0) loads the
/// whole history, keeps the entry unchanged and still finds the note it reads.
#[test]
fn pr_auto_fix_ledger_attempt_survives_a_reader_that_does_not_know_it() {
    let first = attempt(1, "h1", "run-a");
    let written = serde_json::to_value(recorded_attempt(&first, true)).unwrap();
    assert_eq!(written["note"], ADMITTED_NOTE);
    let mut expected: Value = serde_json::from_str(ADMITTED_NOTE).unwrap();
    expected["kind"] = json!("pr_auto_fix_admitted");
    assert_eq!(written["decision"], expected);

    // This build knows the kind, so stand in for one that does not by giving
    // the same payload a kind no build has.
    let mut unknown = written;
    unknown["decision"]["kind"] = json!("pr_auto_fix_admitted_unknown");
    let history = json!([
        {"at": "2026-12-19T00:00:00Z", "by": "system", "event": "created", "note": "legacy"},
        unknown,
        {"at": "2026-12-21T00:00:00Z", "by": "system", "event": "started", "note": null,
         "decision": {"kind": "workflow_admission", "workflow": "ship"}},
    ]);
    let loaded: Vec<TaskHistoryEntry> = serde_json::from_value(history.clone()).unwrap();
    assert_eq!(serde_json::to_value(&loaded).unwrap(), history);
    assert!(matches!(loaded[1].decision, Some(TaskDecision::Unknown(_))));
    let read: PrAutoFixAttempt = serde_json::from_str(loaded[1].note.as_deref().unwrap()).unwrap();
    assert_eq!(read, first, "the note alone still holds the attempt");
}

fn retrigger_entry(note: Option<&str>, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        event: PR_CHECKS_RETRIGGER_EVENT.into(),
        ..out_of_run_entry(note, decision)
    }
}

#[test]
fn pr_checks_retrigger_ledger_reads_decision_or_legacy_note_and_survives_unknown_kind() {
    let cases = [
        (
            r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1700000000000,"run_id":null}"#,
            PrChecksRetrigger {
                pr_number: "7".into(),
                head_sha: "h1".into(),
                requested_at_ms: 1_700_000_000_000,
                run_id: None,
            },
        ),
        (
            r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1700000000000,"run_id":"run-a"}"#,
            PrChecksRetrigger {
                pr_number: "7".into(),
                head_sha: "h1".into(),
                requested_at_ms: 1_700_000_000_000,
                run_id: Some("run-a".into()),
            },
        ),
    ];

    for (note, record) in &cases {
        assert_eq!(
            serde_json::to_string(record).unwrap(),
            *note,
            "the record serializes to the exact legacy note bytes"
        );
        let legacy: TaskHistoryEntry = serde_json::from_value(json!({
            "at": "2026-12-20T00:00:00Z",
            "by": "system",
            "event": "pr_checks_retrigger_requested",
            "note": note,
        }))
        .unwrap();
        assert_eq!(
            PrChecksRetrigger::from_ledger_entry(&legacy).unwrap(),
            Some(record.clone())
        );

        let disagreeing =
            r#"{"pr_number":"99","head_sha":"other","requested_at_ms":1,"run_id":"other"}"#;
        for beside in [Some(*note), Some(disagreeing), Some("not json"), None] {
            let typed = retrigger_entry(
                beside,
                Some(TaskDecision::PrChecksRetrigger(record.clone())),
            );
            assert_eq!(
                PrChecksRetrigger::from_ledger_entry(&typed).unwrap(),
                Some(record.clone()),
                "matching decision wins over note {beside:?}"
            );
        }

        // Unknown kind preserves the entry unchanged and still exposes the note.
        let written = serde_json::to_value(retrigger_entry(
            Some(note),
            Some(TaskDecision::PrChecksRetrigger(record.clone())),
        ))
        .unwrap();
        assert_eq!(written["note"], *note);
        let mut expected: Value = serde_json::from_str(note).unwrap();
        expected["kind"] = json!("pr_checks_retrigger");
        assert_eq!(written["decision"], expected);

        let mut unknown = written;
        unknown["decision"]["kind"] = json!("pr_checks_retrigger_unknown");
        let loaded: Vec<TaskHistoryEntry> = serde_json::from_value(json!([unknown])).unwrap();
        assert!(matches!(loaded[0].decision, Some(TaskDecision::Unknown(_))));
        let from_note: PrChecksRetrigger =
            serde_json::from_str(loaded[0].note.as_deref().unwrap()).unwrap();
        assert_eq!(&from_note, record);
    }

    let (note, record) = &cases[0];
    let foreign = TaskDecision::RunTransition {
        run_id: "run-a".into(),
        failure: None,
    };
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    let mut other_event = retrigger_entry(
        Some(note),
        Some(TaskDecision::PrChecksRetrigger(record.clone())),
    );
    other_event.event = PR_AUTO_FIX_ADMITTED_EVENT.into();
    for entry in [
        retrigger_entry(Some(note), Some(foreign)),
        retrigger_entry(Some(note), Some(unknown)),
        other_event,
    ] {
        assert_eq!(PrChecksRetrigger::from_ledger_entry(&entry).unwrap(), None);
    }

    for bad_note in [
        None,
        Some("{"),
        Some(r#"{"pr_number":"7","head_sha":"h1"}"#),
    ] {
        let entry = retrigger_entry(bad_note, None);
        PrChecksRetrigger::from_ledger_entry(&entry).unwrap_err();
    }
}

fn no_edit_rerun_entry(note: Option<&str>, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        event: PR_AUTO_FIX_NO_EDIT_RERUN_EVENT.into(),
        ..out_of_run_entry(note, decision)
    }
}

#[test]
fn pr_auto_fix_no_edit_rerun_ledger_reads_decision_or_legacy_note_and_refuses_mismatch() {
    let note = r#"{"pr_number":"7","head_sha":"h1","run_id":"run-a","attempt":1}"#;
    let record = PrAutoFixNoEditRerun {
        pr_number: "7".into(),
        head_sha: "h1".into(),
        run_id: "run-a".into(),
        attempt: 1,
    };
    assert_eq!(
        serde_json::to_string(&record).unwrap(),
        note,
        "the record serializes to the exact legacy note bytes"
    );

    let legacy: TaskHistoryEntry = serde_json::from_value(json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
        "note": note,
    }))
    .unwrap();
    assert_eq!(
        PrAutoFixNoEditRerun::from_ledger_entry(&legacy).unwrap(),
        Some(record.clone())
    );
    assert_eq!(
        pr_auto_fix_no_edit_reruns(&[legacy], "7").unwrap(),
        std::slice::from_ref(&record)
    );

    let disagreeing = r#"{"pr_number":"99","head_sha":"other","run_id":"other","attempt":2}"#;
    for beside in [Some(note), Some(disagreeing), Some("not json"), None] {
        let typed = no_edit_rerun_entry(
            beside,
            Some(TaskDecision::PrAutoFixNoEditRerun(record.clone())),
        );
        assert_eq!(
            PrAutoFixNoEditRerun::from_ledger_entry(&typed).unwrap(),
            Some(record.clone()),
            "matching decision wins over note {beside:?}"
        );
        assert_eq!(
            pr_auto_fix_no_edit_reruns(&[typed], "7").unwrap(),
            std::slice::from_ref(&record),
            "typed decision wins in pr_auto_fix_no_edit_reruns beside {beside:?}"
        );
    }

    // Unknown kind preserves the entry unchanged and still exposes the note.
    let written = serde_json::to_value(no_edit_rerun_entry(
        Some(note),
        Some(TaskDecision::PrAutoFixNoEditRerun(record.clone())),
    ))
    .unwrap();
    assert_eq!(written["note"], note);
    let mut expected: Value = serde_json::from_str(note).unwrap();
    expected["kind"] = json!("pr_auto_fix_no_edit_rerun");
    assert_eq!(written["decision"], expected);

    let mut unknown_written = written;
    unknown_written["decision"]["kind"] = json!("pr_auto_fix_no_edit_rerun_unknown");
    let loaded: Vec<TaskHistoryEntry> = serde_json::from_value(json!([unknown_written])).unwrap();
    assert!(matches!(loaded[0].decision, Some(TaskDecision::Unknown(_))));
    let from_note: PrAutoFixNoEditRerun =
        serde_json::from_str(loaded[0].note.as_deref().unwrap()).unwrap();
    assert_eq!(from_note, record);

    // Wrong event returns Ok(None).
    let mut other_event = no_edit_rerun_entry(
        Some(note),
        Some(TaskDecision::PrAutoFixNoEditRerun(record.clone())),
    );
    other_event.event = PR_AUTO_FIX_ADMITTED_EVENT.into();
    assert_eq!(
        PrAutoFixNoEditRerun::from_ledger_entry(&other_event).unwrap(),
        None
    );

    // Foreign or unknown decision on this event is refused as MismatchedDecision.
    let foreign = TaskDecision::RunTransition {
        run_id: "run-a".into(),
        failure: None,
    };
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    for decision in [foreign, unknown] {
        let entry = no_edit_rerun_entry(Some(note), Some(decision));
        assert!(matches!(
            PrAutoFixNoEditRerun::from_ledger_entry(&entry),
            Err(PrLedgerError::MismatchedDecision { ref event, at })
                if event == PR_AUTO_FIX_NO_EDIT_RERUN_EVENT && at == entry.at
        ));
        for pr in ["7", "8"] {
            assert!(matches!(
                pr_auto_fix_no_edit_reruns(std::slice::from_ref(&entry), pr),
                Err(PrLedgerError::MismatchedDecision { ref event, at })
                    if event == PR_AUTO_FIX_NO_EDIT_RERUN_EVENT && at == entry.at
            ));
        }
    }

    // Missing or malformed legacy note is refused with PrLedgerError.
    for bad_note in [
        None,
        Some("{"),
        Some(r#"{"pr_number":"7","head_sha":"h1"}"#),
    ] {
        let entry = no_edit_rerun_entry(bad_note, None);
        assert!(PrAutoFixNoEditRerun::from_ledger_entry(&entry).is_err());
        assert!(pr_auto_fix_no_edit_reruns(std::slice::from_ref(&entry), "7").is_err());
    }
}

#[test]
fn the_published_head_chain_follows_only_host_records_in_order() {
    let push = |by: &str, pr: &str, from: &str, to: &str, run: &str| {
        TaskHistoryEntry::new(chrono::Utc::now(), by, PR_AUTO_FIX_PUSHED_EVENT).with_note(Some(
            json!({"pr_number": pr, "from_head_sha": from, "to_head_sha": to,
                "blocker": "failed_checks", "run_id": run})
            .to_string(),
        ))
    };
    let chain = |history: &[TaskHistoryEntry]| {
        pr_auto_fix_head_chain(history, "7", "h1", |run| run == "run-a").unwrap()
    };
    let first = push("system", "7", "h1", "h2", "run-a");
    let second = push("system", "7", "h2", "h3", "run-a");
    assert_eq!(chain(&[first.clone(), second.clone()]), ["h1", "h2", "h3"]);
    assert_eq!(
        chain(&[second, first]),
        ["h1", "h2"],
        "records out of order"
    );
    for (case, entry) in [
        ("writer", push("human:someone", "7", "h1", "h2", "run-a")),
        ("pull request", push("system", "8", "h1", "h2", "run-a")),
        ("run", push("system", "7", "h1", "h2", "run-b")),
        ("disconnected", push("system", "7", "h0", "h2", "run-a")),
    ] {
        assert_eq!(chain(&[entry]), ["h1"], "{case}");
    }
    let unreadable = |by: &str| {
        let mut entry = push(by, "7", "h1", "h2", "run-a");
        entry.note = Some("{".into());
        pr_auto_fix_head_chain(&[entry], "7", "h1", |_| true)
    };
    unreadable("system").unwrap_err();
    assert_eq!(unreadable("human:someone").unwrap(), ["h1"]);
}
