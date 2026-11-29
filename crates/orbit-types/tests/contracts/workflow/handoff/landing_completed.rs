use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::handoff::{
    LANDING_COMPLETED_EVENT, LandingCompletedDelivery, LandingCompletedLocalDelivery,
    LandingCompletedNote, LandingFrictionResolution, LandingReconciled,
};

const MERGE: &str = "1111111111111111111111111111111111111111";

const CANDIDATE: &str = "2222222222222222222222222222222222222222";

const COVERING: &str = "3333333333333333333333333333333333333333";

fn entry(event: &str, note: &str) -> TaskHistoryEntry {
    serde_json::from_value(serde_json::json!({
        "at": Utc::now(),
        "by": "orbit",
        "event": event,
        "note": note,
    }))
    .expect("history entry")
}

fn parse(note: &str) -> LandingCompletedNote {
    LandingCompletedNote::from_history_entry(&entry(LANDING_COMPLETED_EVENT, note))
        .expect("landing note parses")
}

#[test]
fn landing_completed_note_reads_every_written_shape() {
    // Pull-request merge, with the friction resolution the owner appends.
    let pr = parse(&format!(
        r#"{{"delivery":{{"pr_number":"42","merged_at":"2026-11-28T00:00:00Z","head_ref":"orbit/x","base_ref":"agent-main","head_sha":"{CANDIDATE}","merge_commit":"{MERGE}"}},"pull_request":42,"candidate":"{CANDIDATE}","updated_head":"{CANDIDATE}","check_recovery":[],"external_merge":false,"friction_resolution":{{"commit":"{MERGE}","pr_number":42}}}}"#
    ));
    assert_eq!(pr.merge_commit(), Some(MERGE));
    assert_eq!(pr.landed_commit(), Some(MERGE));
    assert_eq!(pr.landed_branch(), Some("agent-main"));
    assert!(!pr.is_local_landing() && !pr.is_clean_tree());
    assert_eq!(
        pr.friction_resolution,
        Some(LandingFrictionResolution {
            commit: MERGE.into(),
            pr_number: Some(42),
        })
    );

    // Local candidate, with a friction resolution that names no pull request.
    let local = parse(&format!(
        r#"{{"delivery":"local_candidate","landing_ref":"refs/heads/agent-main","candidate":"{CANDIDATE}","fast_forwarded":true,"verified":"landing_ref_contains_candidate","friction_resolution":{{"commit":"{CANDIDATE}","pr_number":null}}}}"#
    ));
    assert!(local.is_local_landing());
    assert_eq!(local.landed_commit(), Some(CANDIDATE));
    assert_eq!(local.landed_branch(), Some("refs/heads/agent-main"));
    assert_eq!(
        local.friction_resolution.map(|r| (r.commit, r.pr_number)),
        Some((CANDIDATE.to_string(), None))
    );

    // A reconciled local merge intent.
    let reconciled = parse(&format!(
        r#"{{"reconciled":"local_target_contains_candidate","landing_ref":"refs/heads/main","candidate":"{CANDIDATE}"}}"#
    ));
    assert_eq!(
        reconciled.reconciled,
        Some(LandingReconciled::LocalTargetContainsCandidate)
    );
    assert_eq!(reconciled.delivery, None);
    assert_eq!(reconciled.landed_commit(), Some(CANDIDATE));
    assert_eq!(reconciled.landed_branch(), Some("refs/heads/main"));
    let unchanged = parse(&format!(
        r#"{{"reconciled":"local_target_unchanged","landing_ref":"refs/heads/main","candidate":"{CANDIDATE}"}}"#
    ));
    assert_eq!(unchanged.landed_commit(), None);

    // Already landed and no diff land no commit of their own.
    let already = parse(&format!(
        r#"{{"delivery":"already_landed","landing_ref":"refs/heads/main","landing_ref_refreshed":true,"covering_commit":"{COVERING}","verified":"landing_ref_contains_covering_commit","external_merge":false,"friction_resolution":{{"commit":"{COVERING}","pr_number":null}}}}"#
    ));
    assert_eq!(
        already.delivery,
        Some(LandingCompletedDelivery::Local(
            LandingCompletedLocalDelivery::AlreadyLanded
        ))
    );
    assert!(already.is_clean_tree());
    assert_eq!(already.landed_commit(), None);
    assert_eq!(
        already.friction_resolution.map(|r| r.commit),
        Some(COVERING.to_string())
    );
    let no_diff = parse(
        r#"{"delivery":"no_diff","landing_ref":"refs/heads/main","verified":"clean_base_checkpoint","external_merge":false}"#,
    );
    assert!(no_diff.is_clean_tree());
    assert_eq!(no_diff.landed_commit(), None);
    assert_eq!(no_diff.landed_branch(), None);
}

#[test]
fn landing_completed_note_reads_mismatched_fields_as_absent() {
    // A field of another shape is absent, not a failed note.
    let note = parse(&format!(
        r#"{{"delivery":"somewhere_else","reconciled":7,"candidate":{{"x":1}},"landing_ref":null,"friction_resolution":{{"pr_number":3}},"merge":"{MERGE}"}}"#
    ));
    assert_eq!(note, LandingCompletedNote::default());
    // A delivery object without a merge commit is no pull-request delivery.
    let note = parse(&format!(
        r#"{{"delivery":{{"base_ref":"main"}},"reconciled":"local_target_contains_candidate","candidate":"{CANDIDATE}","landing_ref":"main"}}"#
    ));
    assert_eq!(note.pull_request(), None);
    assert_eq!(note.landed_commit(), Some(CANDIDATE));
}

#[test]
fn landing_completed_note_parses_only_its_event_and_json_objects() {
    let note = format!(r#"{{"delivery":"local_candidate","candidate":"{CANDIDATE}"}}"#);
    assert!(LandingCompletedNote::from_history_entry(&entry("done", &note)).is_none());
    for bad in ["not json", "[]", r#""local_candidate""#, "null"] {
        assert!(
            LandingCompletedNote::from_history_entry(&entry(LANDING_COMPLETED_EVENT, bad))
                .is_none(),
            "{bad}"
        );
    }
}
