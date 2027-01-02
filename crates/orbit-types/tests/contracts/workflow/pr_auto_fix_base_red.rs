//! The inherited-failure hold's history note and identity.

use chrono::Utc;
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{PR_AUTO_FIX_BASE_RED_EVENT, PrAutoFixBaseRed};
use serde_json::json;

fn rich(job_log: &str) -> PrAutoFixBaseRed {
    let job = json!({"name": "Check / Clippy / Test", "pull_requests": [{"url": "x"}],
        "steps": [{"name": job_log}]});
    PrAutoFixBaseRed {
        failed_head: "a".repeat(40),
        reason: None,
        red_base: None,
        landed_base: Some("4d4b9eb0123456789".into()),
        base_branch: Some("agent-main".into()),
        source: Some("latest_push".into()),
        checks: Some(vec![json!({"failed_job": job, "base_job": job,
            "log_excerpt": job_log.repeat(500)})]),
        path: Some("known_red_base".into()),
        failures: Vec::new(),
    }
}

#[test]
fn note_is_one_short_line_and_payload_changes_are_the_same_hold() {
    let held = rich("first");
    let note = held.history_note();
    assert_eq!(
        note,
        "auto-fix held: 'Check / Clippy / Test' also red on base 4d4b9eb; waits for a green base"
    );
    assert!(note.chars().count() <= 200 && !note.contains('\n'));
    assert!(
        held.same_hold(&rich("second")),
        "evidence bytes are not identity"
    );

    let mut moved = rich("first");
    moved.landed_base = Some("5e5e5e5aaaaaaa".into());
    assert!(!held.same_hold(&moved), "another base is another hold");
    let mut other_head = rich("first");
    other_head.failed_head = "b".repeat(40);
    assert!(!held.same_hold(&other_head));
}

#[test]
fn minimal_hold_note_is_clipped_and_legacy_json_notes_still_decode() {
    let reason = format!("base_red: {}", "x".repeat(500));
    let minimal = PrAutoFixBaseRed::for_failed_head("c".repeat(40), reason);
    let note = minimal.history_note();
    assert!(
        note.chars().count() <= 200 && !note.contains('\n'),
        "{note}"
    );
    assert!(
        !minimal.same_hold(&PrAutoFixBaseRed::for_failed_head(
            "c".repeat(40),
            "other".into()
        )),
        "a hold with no named checks is told apart by its reason"
    );

    let legacy = TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_BASE_RED_EVENT)
        .with_note(Some(serde_json::to_string(&minimal).unwrap()));
    assert_eq!(PrAutoFixBaseRed::from_entry(&legacy), Some(minimal.clone()));

    let typed = TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_BASE_RED_EVENT)
        .with_note(Some(note))
        .with_decision(Some(TaskDecision::PrAutoFixBaseRed(minimal.clone())));
    assert_eq!(PrAutoFixBaseRed::from_entry(&typed), Some(minimal));
}

/// A wait ends only on a green commit that contains every recorded red one, so
/// each storage shape must name a commit at or after the red it stands for.
#[test]
fn red_commits_name_the_proven_base_then_the_poll_base_then_the_tip() {
    let mut both = proven(&[("test", "broken_base")], "4d4b9eb");
    both.checks.as_mut().unwrap().push(json!({
        "failed_job": {"name": "lint"}, "passing_job": {"name": "lint"},
        "base_commit": "5e5e5e5"}));
    assert_eq!(both.red_commits(), ["4d4b9eb"], "a passing job is not red");

    let mut minimal = PrAutoFixBaseRed::for_failed_head("a".repeat(40), "base_red".into());
    assert!(minimal.red_commits().is_empty());
    minimal.landed_base = Some("tip".into());
    assert_eq!(
        minimal.red_commits(),
        ["tip"],
        "an older hold names its tip"
    );
    minimal.red_base = Some("red".into());
    assert_eq!(minimal.red_commits(), ["red"]);
}

fn proven(checks: &[(&str, &str)], base: &str) -> PrAutoFixBaseRed {
    let mut record = rich("x");
    record.landed_base = Some(base.into());
    record.checks = Some(
        checks
            .iter()
            .map(|(name, signature)| {
                json!({"failed_job": {"name": name}, "signature": signature,
                    "base_commit": base})
            })
            .collect(),
    );
    record
}

#[test]
fn a_hold_covers_only_the_failures_it_proved() {
    let test = proven(&[("test", "broken_base")], "4d4b9eb");
    let both = proven(
        &[("lint", "broken_base"), ("test", "broken_base")],
        "4d4b9eb",
    );
    assert!(both.covers_failures(&test), "a re-read of fewer red checks");
    assert!(both.covers_failures(&both));
    assert!(!test.covers_failures(&both), "a new red check is new proof");
    assert!(
        !test.covers_failures(&proven(&[("test", "another")], "4d4b9eb")),
        "another signature is another proof"
    );
    assert!(
        !test.covers_failures(&proven(&[("test", "broken_base")], "5e5e5e5")),
        "another decisive commit is another proof"
    );
    let another = proven(&[("test", "another")], "4d4b9eb");
    assert!(
        test.same_hold(&another),
        "the same hold still carries the new proof the ledger must retain"
    );
    let mut with_sibling = test.clone();
    with_sibling.checks.as_mut().unwrap().push(json!({
        "failed_job": {"name": "lint"}, "passing_job": {"name": "lint"},
        "base_commit": "4d4b9eb", "fork_point_failed": true}));
    assert!(
        test.covers_failures(&with_sibling),
        "a passing-base sibling proves no failure, so it is covered"
    );
    assert!(
        with_sibling.covers_failures(&test),
        "a passing entry is not a held proof either"
    );
    let minimal = PrAutoFixBaseRed::for_failed_head("a".repeat(40), "base_red".into());
    assert!(
        test.covers_failures(&minimal),
        "a minimal hold proves nothing"
    );
    assert!(!minimal.covers_failures(&test));
}

#[test]
fn note_names_only_checks_proven_red_and_minimal_records_still_decode() {
    let mut mixed = proven(&[("lint", "broken_base")], "4d4b9eb");
    mixed.checks.as_mut().unwrap().push(json!({
        "failed_job": {"name": "test"}, "passing_job": {"name": "test"},
        "base_commit": "4d4b9eb", "fork_point_failed": true}));
    assert_eq!(mixed.failing_check_names(), ["lint"]);
    assert!(mixed.retains_failure_evidence());
    let note = mixed.history_note();
    assert_eq!(
        note,
        "auto-fix held: 'lint' also red on base 4d4b9eb; waits for a green base"
    );

    let mut passing_only = mixed.clone();
    passing_only.checks.as_mut().unwrap().remove(0);
    assert!(!passing_only.retains_failure_evidence());
    assert!(
        !passing_only.history_note().contains("'test'"),
        "{}",
        passing_only.history_note()
    );

    let wire = json!({"failed_head": "a".repeat(40)});
    let minimal: PrAutoFixBaseRed = serde_json::from_value(wire).unwrap();
    assert!(minimal.failing_check_names().is_empty());
}
