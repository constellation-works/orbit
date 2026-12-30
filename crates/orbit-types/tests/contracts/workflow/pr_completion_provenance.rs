//! Which write-ahead completion mutations may have reached the forge.

use chrono::Utc;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    PR_COMPLETION_MUTATION_STARTED_EVENT, PR_COMPLETION_MUTATION_UNSENT_EVENT,
    PrCompletionMutationUnsent, UnsentMergeCause, pr_completion_has_merge_provenance,
    pr_completion_has_mutation_provenance,
};
use serde_json::json;

fn started(note: Option<String>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_STARTED_EVENT)
        .with_note(note)
}

fn started_with_operation(operation: &str) -> TaskHistoryEntry {
    started(Some(
        json!({"run_id": "run-1", "operation": operation, "pr_number": "42", "head_sha": "a"})
            .to_string(),
    ))
}

#[test]
fn local_base_refresh_merge_and_rebase_are_not_forge_merge_provenance() {
    for operation in ["base_refresh_merge", "rebase"] {
        let history = vec![started_with_operation(operation)];
        assert!(
            !pr_completion_has_merge_provenance(&history),
            "{operation} sends no forge merge"
        );
        assert!(
            pr_completion_has_mutation_provenance(&history),
            "{operation} still disqualifies an unchanged-publication retry"
        );
    }
}

#[test]
fn forge_merges_and_unreadable_writes_stay_fail_closed() {
    let cases = [
        ("merge", started_with_operation("merge")),
        ("auto_merge", started_with_operation("auto_merge")),
        ("unknown operation", started_with_operation("squash_later")),
        (
            "missing operation",
            started(Some(json!({"run_id": "run-1"}).to_string())),
        ),
        ("malformed note", started(Some("{not json".into()))),
        ("no note", started(None)),
    ];
    for (label, entry) in cases {
        let history = vec![entry];
        assert!(
            pr_completion_has_merge_provenance(&history),
            "{label} may have sent a merge"
        );
        assert!(
            pr_completion_has_mutation_provenance(&history),
            "{label} is mutation provenance"
        );
    }
}

#[test]
fn a_merge_discharged_by_a_matching_unsent_proof_is_not_merge_provenance() {
    let merge = started(Some(
        json!({
            "run_id": "run-1",
            "attempt_id": "attempt-1",
            "operation": "merge",
            "pr_number": "42"
        })
        .to_string(),
    ));
    let proof = TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_UNSENT_EVENT)
        .with_note(Some(
            serde_json::to_string(&PrCompletionMutationUnsent {
                attempt_id: "attempt-1".into(),
                run_id: "run-1".into(),
                pr_number: "42".into(),
                cause: UnsentMergeCause::Quota {
                    resource: "core".into(),
                    reset_epoch_seconds: 1_900_000_000,
                },
            })
            .unwrap(),
        ));
    assert!(!pr_completion_has_merge_provenance(&[merge, proof]));
}
