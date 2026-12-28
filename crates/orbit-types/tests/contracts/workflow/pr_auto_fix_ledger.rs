use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord, PR_AUTO_FIX_ADMITTED_EVENT,
    PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, PR_AUTO_FIX_OUT_OF_RUN_EVENT,
    PR_AUTO_FIX_PUSHED_EVENT, PR_CHECKS_RETRIGGER_EVENT, PrAutoFixAttempt, PrAutoFixBlocker,
    PrAutoFixClaim, PrAutoFixDecision, PrAutoFixOutOfRunStart, PrAutoFixOutOfRunStartError,
    PrChecksRetrigger, PrLedgerError, decide_pr_auto_fix, decide_pr_auto_fix_settled,
    pr_auto_fix_attempts, pr_auto_fix_no_edit_reruns, pr_auto_fix_out_of_run_starts,
    pr_auto_fix_pushes,
};
use serde_json::{Value, json};

/// The note the first attempt on `h1` was recorded with before the typed
/// decision, which Orbit 0.62.0 still reads.
const ADMITTED_NOTE: &str = concat!(
    r#"{"pr_number":"7","head_sha":"h1","blocker":"failed_checks","attempt":1,"#,
    r#""budget":3,"run_id":"run-a","crew":"fixer","crew_source":"pool"}"#,
);

/// The note a re-trigger was recorded with before the typed decision.
const RETRIGGER_NOTE: &str =
    r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1,"run_id":null}"#;

const RETRIGGER_NOTE_WITH_RUN: &str =
    r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1,"run_id":"run-a"}"#;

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

fn retrigger(run_id: Option<&str>) -> PrChecksRetrigger {
    PrChecksRetrigger {
        pr_number: "7".into(),
        head_sha: "h1".into(),
        requested_at_ms: 1,
        run_id: run_id.map(str::to_string),
    }
}

fn retrigger_entry(note: Option<&str>, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        event: PR_CHECKS_RETRIGGER_EVENT.into(),
        ..out_of_run_entry(note, decision)
    }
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
            r#"{"pr_number":"7","head_sha":"h1","requested_at_ms":1,"run_id":null}"#,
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

/// An old JSON note with no decision still decodes. A matching decision wins
/// over a disagreeing, missing or malformed note. Another decision is not a
/// re-trigger. A missing or malformed note with no decision is refused. A
/// host that does not know the kind keeps the decision and still has the note.
#[test]
fn pr_checks_retrigger_ledger_reads_decision_or_legacy_note_and_survives_unknown_kind() {
    let legacy_record = retrigger(None);
    let with_run = retrigger(Some("run-a"));
    assert_eq!(
        serde_json::to_string(&legacy_record).unwrap(),
        RETRIGGER_NOTE
    );
    assert_eq!(
        serde_json::to_string(&with_run).unwrap(),
        RETRIGGER_NOTE_WITH_RUN
    );

    let legacy: TaskHistoryEntry = serde_json::from_value(json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": PR_CHECKS_RETRIGGER_EVENT,
        "note": RETRIGGER_NOTE,
    }))
    .unwrap();
    assert_eq!(
        PrChecksRetrigger::from_ledger_entry(&legacy).unwrap(),
        Some(legacy_record.clone())
    );
    let legacy_with_run = retrigger_entry(Some(RETRIGGER_NOTE_WITH_RUN), None);
    assert_eq!(
        PrChecksRetrigger::from_ledger_entry(&legacy_with_run).unwrap(),
        Some(with_run)
    );

    let authoritative = PrChecksRetrigger {
        head_sha: "h2".into(),
        requested_at_ms: 9,
        ..legacy_record.clone()
    };
    for beside in [
        Some(RETRIGGER_NOTE),
        Some(RETRIGGER_NOTE_WITH_RUN),
        Some("not json"),
        Some("{"),
        None,
    ] {
        let typed = retrigger_entry(
            beside,
            Some(TaskDecision::PrChecksRetrigger(authoritative.clone())),
        );
        assert_eq!(
            PrChecksRetrigger::from_ledger_entry(&typed).unwrap(),
            Some(authoritative.clone()),
            "decision beside {beside:?}"
        );
    }

    let foreign = TaskDecision::RunTransition {
        run_id: "run-a".into(),
        failure: None,
    };
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    let mut other_event = retrigger_entry(
        Some(RETRIGGER_NOTE),
        Some(TaskDecision::PrChecksRetrigger(authoritative.clone())),
    );
    other_event.event = PR_AUTO_FIX_ADMITTED_EVENT.into();
    for entry in [
        retrigger_entry(Some(RETRIGGER_NOTE), Some(foreign)),
        retrigger_entry(Some(RETRIGGER_NOTE), Some(unknown)),
        other_event,
    ] {
        assert_eq!(
            PrChecksRetrigger::from_ledger_entry(&entry).unwrap(),
            None,
            "{entry:?}"
        );
    }

    for note in [None, Some("{"), Some("{}"), Some("one line")] {
        let unreadable = retrigger_entry(note, None);
        let error = PrChecksRetrigger::from_ledger_entry(&unreadable)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(PR_CHECKS_RETRIGGER_EVENT)
                && error.contains(&unreadable.at.to_rfc3339()),
            "{note:?}: {error}"
        );
    }

    let written = serde_json::to_value(retrigger_entry(
        Some(RETRIGGER_NOTE),
        Some(TaskDecision::PrChecksRetrigger(legacy_record.clone())),
    ))
    .unwrap();
    assert_eq!(written["note"], RETRIGGER_NOTE);
    let mut expected: Value = serde_json::from_str(RETRIGGER_NOTE).unwrap();
    expected["kind"] = json!("pr_checks_retrigger");
    assert_eq!(written["decision"], expected);

    let mut unknown_kind = written;
    unknown_kind["decision"]["kind"] = json!("pr_checks_retrigger_unknown");
    let history = json!([
        {"at": "2026-12-19T00:00:00Z", "by": "system", "event": "created", "note": "legacy"},
        unknown_kind,
    ]);
    let loaded: Vec<TaskHistoryEntry> = serde_json::from_value(history.clone()).unwrap();
    assert_eq!(serde_json::to_value(&loaded).unwrap(), history);
    assert!(matches!(loaded[1].decision, Some(TaskDecision::Unknown(_))));
    assert_eq!(loaded[1].note.as_deref(), Some(RETRIGGER_NOTE));
    let mut note_only = loaded[1].clone();
    note_only.decision = None;
    assert_eq!(
        PrChecksRetrigger::from_ledger_entry(&note_only).unwrap(),
        Some(legacy_record),
        "a host that does not know the kind still reads the note"
    );
}
