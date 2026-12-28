#![allow(missing_docs)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Runtime bound on the `workflow_run_failed` history note [ORB-10343].
//!
//! Measurement over 845 task bundles found that every history entry over 2 KB
//! was a `workflow_run_failed` note inlining a run's whole `error_message` — 9
//! entries carrying 16.6% of all history bytes, one of them 85 KB.
//! `scripts/history/check-history-note-size.sh` pins the structural side (one
//! threshold, one producer); these tests pin what the blocked-task updates
//! actually write.

use orbit_engine::{
    WORKFLOW_RUN_FAILED_EVENT, WORKFLOW_RUN_INTERRUPTED_EVENT, blocked_workflow_failure_update,
    blocked_workflow_held_update, blocked_workflow_interruption_update,
};
use orbit_types::task::{
    MissingLauncher, RunFailureBlock, TaskDecision, TaskHistoryEntry, TaskStatus,
    missing_launcher_message,
};

const JOB_ID: &str = "task_pr_pipeline";

const RUN_ID: &str = "jrun-20260720-0146-3";

/// The size the incident's oversized entries all exceeded.
const BULK_BYTES: usize = 2_000;

fn failure_note(error: &str) -> String {
    let update = blocked_workflow_failure_update(JOB_ID, RUN_ID, None, Some(error));
    assert_eq!(update.status, Some(TaskStatus::Blocked));
    assert_eq!(
        update.status_event.as_deref(),
        Some(WORKFLOW_RUN_FAILED_EVENT)
    );
    update.status_note.expect("blocked update carries a note")
}

/// An ordinary failure (the measured p95 is 676 B) reads verbatim. The
/// ORB-10332 shape — a worktree-integrity failure serializing its whole
/// `dirty_paths` list — stays bounded and says where the full text lives.
/// Error text is arbitrary subprocess bytes, so the cut must never land
/// mid-codepoint and panic the best-effort terminalization path.
fn a_failure_note_inlines_ordinary_errors_and_elides_bulk_with_its_retrieval_path() {
    let ordinary = format!("worktree integrity violation: {}", "p".repeat(640));
    let note = failure_note(&ordinary);
    assert_eq!(
        note,
        format!(
            "workflow run failed: job={JOB_ID}, run_id={RUN_ID}, error_code=-, error={ordinary}"
        )
    );

    let bulk = format!(
        "execution failed: v2 job dispatch: worktree integrity violation: {}",
        "\"crates/orbit-cli/src/command/task/command.rs\",".repeat(2_000)
    );
    assert!(bulk.len() > 80_000, "fixture must reproduce the real shape");
    let note = failure_note(&bulk);
    assert!(
        note.len() < BULK_BYTES,
        "note must stay bounded, got {} B",
        note.len()
    );
    assert!(note.contains("worktree integrity violation"), "{note}");
    assert!(
        note.contains(&format!("orbit run show {RUN_ID} --json")),
        "{note}"
    );
    assert!(note.contains(".run.steps[].error_message"), "{note}");
    assert!(
        note.contains(&format!("error_message is {} B", bulk.len())),
        "{note}"
    );

    // A run of 4-byte characters straddles any cut for one of these offsets.
    for pad in 0..4 {
        let error = format!("{}{}", "a".repeat(pad), "🛰".repeat(1_000));
        let note = failure_note(&error);
        assert!(note.contains("elided"), "pad={pad}");
        assert!(note.len() < BULK_BYTES, "pad={pad}");
    }
}

/// An interrupted run's block reads as an interruption with its resume
/// command, keeps the `run_id=…,` shape readers match on, and shares the cap.
fn an_interruption_note_names_its_resume_and_shares_the_cap() {
    let error = "z".repeat(50_000);
    let update = blocked_workflow_interruption_update(
        JOB_ID,
        RUN_ID,
        Some("process_not_found"),
        Some(&error),
    );

    assert_eq!(update.status, Some(TaskStatus::Blocked));
    assert_eq!(
        update.status_event.as_deref(),
        Some(WORKFLOW_RUN_INTERRUPTED_EVENT)
    );
    let note = update.status_note.expect("blocked update carries a note");
    assert!(note.starts_with("workflow run interrupted:"), "{note}");
    assert!(note.contains(&format!("run_id={RUN_ID},")), "{note}");
    assert!(note.contains("error_code=process_not_found"), "{note}");
    assert!(
        note.contains(&format!("orbit job resume {RUN_ID}")),
        "{note}"
    );
    assert!(note.contains("elided"), "{note}");
    assert!(
        note.len() < BULK_BYTES,
        "note must stay bounded, got {} B",
        note.len()
    );
}

/// [ORB-23048] A token-shaped secret in the step error is redacted before
/// the note is persisted; ordinary error text is unchanged.
fn a_failure_note_redacts_token_shaped_secrets() {
    let secret = ["ghp", "_", "1234567890abcdefghijklmnopqrstuvwxyz"].concat();
    let note = failure_note(&format!("git failed with token {secret} in stderr"));
    assert!(!note.contains(&secret), "{note}");
    assert!(note.contains("git failed with token"), "{note}");
    let ordinary = failure_note("plain failure: file not found");
    assert!(
        ordinary.contains("plain failure: file not found"),
        "{ordinary}"
    );
}

/// All three blocked workflow writers populate typed `RunFailureBlock` on
/// `TaskDecision::RunTransition`, keep `transition_run_id` unchanged, and
/// capture `missing_launcher` from the redacted error message before elision.
fn blocked_workflow_writers_record_typed_failure_and_capture_elided_launcher() {
    let secret = ["ghp", "_", "1234567890abcdefghijklmnopqrstuvwxyz"].concat();
    let long_error = format!(
        "prefix with token {secret}: {} {}",
        "x".repeat(1_200),
        missing_launcher_message("/opt/bin/codex", "codex")
    );
    let failure_update =
        blocked_workflow_failure_update(JOB_ID, RUN_ID, Some(" STEP_FAILED "), Some(&long_error));
    let note = failure_update.status_note.as_deref().expect("note");
    assert!(!note.contains(&secret), "{note}");
    assert!(
        !note.contains("was not found"),
        "launcher sentence past 1,000 bytes is elided from the note: {note}"
    );
    assert_eq!(
        failure_update.status_decision,
        Some(TaskDecision::RunTransition {
            run_id: RUN_ID.to_string(),
            failure: Some(RunFailureBlock {
                job_id: JOB_ID.to_string(),
                error_code: Some("STEP_FAILED".to_string()),
                missing_launcher: Some(MissingLauncher {
                    program: "/opt/bin/codex".to_string(),
                    provider: "codex".to_string(),
                }),
            }),
        })
    );
    let entry = TaskHistoryEntry {
        actor: None,
        at: chrono::Utc::now(),
        by: "system".to_string(),
        event: WORKFLOW_RUN_FAILED_EVENT.to_string(),
        note: failure_update.status_note.clone(),
        from_status: Some(TaskStatus::InProgress),
        to_status: failure_update.status,
        operation_id: None,
        decision: failure_update.status_decision.clone(),
        surface: None,
        caller: None,
    };
    assert_eq!(entry.transition_run_id(), Some(RUN_ID));

    // Secret inside the launcher path is redacted before `missing_launcher` is parsed.
    let secret_program = format!("/tmp/{secret}/codex");
    let secret_launcher = blocked_workflow_failure_update(
        JOB_ID,
        RUN_ID,
        None,
        Some(&missing_launcher_message(&secret_program, "codex")),
    );
    let Some(TaskDecision::RunTransition {
        failure: Some(secret_failure),
        ..
    }) = secret_launcher.status_decision
    else {
        panic!("expected typed RunFailureBlock");
    };
    assert!(
        !secret_failure
            .missing_launcher
            .as_ref()
            .expect("redacted launcher captured")
            .program
            .contains(&secret),
        "{secret_failure:?}"
    );

    // Credential-shaped text in the typed fields is redacted like the message.
    let coded = blocked_workflow_failure_update(&secret, RUN_ID, Some(&secret), None);
    let persisted = format!("{:?} {:?}", coded.status_decision, coded.status_note);
    assert!(!persisted.contains(&secret), "{persisted}");

    // Recognised codes are recorded as they are.
    for code in [
        "owner_route_unavailable",
        "worktree_metadata_unavailable",
        "owner_signoff_required",
        "footprint_unavailable",
        "claimed_primary_checkout_moved",
        "muse_model_access_refused",
        "antigravity_model_access_refused",
        "inspection_crew_unavailable",
        "source_inspection_fetch_timeout",
        "image_not_seen",
        "baseline_red",
        "provider_limit",
        "upgrade_pending",
        "task_blocked_by_agent",
        "review_gate_blocked",
        "delivery_source_repair_decision",
    ] {
        let update = blocked_workflow_failure_update(JOB_ID, RUN_ID, Some(code), None);
        let Some(TaskDecision::RunTransition {
            failure: Some(failure),
            ..
        }) = update.status_decision
        else {
            panic!("expected typed RunFailureBlock");
        };
        assert_eq!(failure.error_code.as_deref(), Some(code));
        assert_eq!(failure.job_id, JOB_ID);
    }

    // Owner sign-off hold keeps `workflow run held:` note, `workflow_run_failed` event,
    // and typed `error_code`.
    let signoff = blocked_workflow_held_update(
        JOB_ID,
        RUN_ID,
        Some("owner_signoff_required"),
        Some("waiting on owner signoff"),
    );
    assert_eq!(
        signoff.status_event.as_deref(),
        Some(WORKFLOW_RUN_FAILED_EVENT)
    );
    assert_eq!(
        signoff.status_note.as_deref(),
        Some(
            format!(
                "workflow run held: job={JOB_ID}, run_id={RUN_ID}, error_code=owner_signoff_required, error=waiting on owner signoff"
            )
            .as_str()
        )
    );
    assert_eq!(
        signoff.status_decision,
        Some(TaskDecision::RunTransition {
            run_id: RUN_ID.to_string(),
            failure: Some(RunFailureBlock {
                job_id: JOB_ID.to_string(),
                error_code: Some("owner_signoff_required".to_string()),
                missing_launcher: None,
            }),
        })
    );

    // Interruption update populates typed failure with normalized None error_code for `-`.
    let interrupted =
        blocked_workflow_interruption_update("task_auto_pipeline", RUN_ID, Some("-"), None);
    assert_eq!(
        interrupted.status_event.as_deref(),
        Some(WORKFLOW_RUN_INTERRUPTED_EVENT)
    );
    assert_eq!(
        interrupted.status_decision,
        Some(TaskDecision::RunTransition {
            run_id: RUN_ID.to_string(),
            failure: Some(RunFailureBlock {
                job_id: "task_auto_pipeline".to_string(),
                error_code: None,
                missing_launcher: None,
            }),
        })
    );
}

/// A code Orbit defines is recorded as it is, even where a sensitive value
/// occurs inside it. Any other text is still masked.
fn a_defined_code_survives_a_value_inside_it() {
    let _env = orbit_common::test_env::scoped([("EXAMPLE_TOKEN", Some("repair"))]);
    let recorded = |code: &str| {
        let update = blocked_workflow_held_update(JOB_ID, RUN_ID, Some(code), None);
        let Some(TaskDecision::RunTransition {
            failure: Some(failure),
            ..
        }) = update.status_decision
        else {
            panic!("expected typed RunFailureBlock");
        };
        failure.error_code.expect("a code is recorded")
    };
    let defined = "delivery_source_repair_decision";
    assert_eq!(recorded(defined), defined);
    assert_eq!(recorded("custom_repair_code"), "custom_[REDACTED_ENV]_code");
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn history_note_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "history_note_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "a_failure_note_inlines_ordinary_errors_and_elides_bulk_with_its_retrieval_path",
                a_failure_note_inlines_ordinary_errors_and_elides_bulk_with_its_retrieval_path,
            ),
            (
                "an_interruption_note_names_its_resume_and_shares_the_cap",
                an_interruption_note_names_its_resume_and_shares_the_cap,
            ),
            (
                "a_failure_note_redacts_token_shaped_secrets",
                a_failure_note_redacts_token_shaped_secrets,
            ),
            (
                "blocked_workflow_writers_record_typed_failure_and_capture_elided_launcher",
                blocked_workflow_writers_record_typed_failure_and_capture_elided_launcher,
            ),
            (
                "a_defined_code_survives_a_value_inside_it",
                a_defined_code_survives_a_value_inside_it,
            ),
        ]);
    });
}
