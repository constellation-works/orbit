//! Worktree failures in the public run projection retain their raw details.

use orbit_core::app::run::{job_run_to_json, run_display_steps};
use orbit_core::runtime::audit::run::{AuditStepOutcome, RunAuditStep};
use orbit_types::workflow::{JobRun, JobRunStep};
use serde_json::{Value, json};

#[test]
fn historical_and_audited_worktree_failures_keep_reachable_diagnostics() {
    let diagnostic = json!({
        "code": "worktree_mismatch",
        "reason": "distinct checkouts require a declared, matching workspace_path/repo_root pair",
        "requested_repo_root": null,
        "requested_workspace_path": "/work/candidate",
        "automatic_reconciliation": false,
    });
    let message = format!(
        "execution failed: v2 job dispatch: worktree integrity violation `worktree_mismatch`: {diagnostic}"
    );
    let mut run: JobRun = serde_json::from_value(json!({
        "run_id": "jrun-historical", "job_id": "resident_cycle_pipeline", "attempt": 1,
        "state": "failed", "scheduled_at": "2026-11-15T20:52:00Z", "created_at": "2026-11-15T20:52:00Z"
    })).unwrap();
    let step: JobRunStep = serde_json::from_value(json!({
        "step_index": 0, "target_type": "job", "target_id": "resident_cycle_pipeline",
        "state": "failed", "error_message": message,
    }))
    .unwrap();
    run.steps.push(step);
    let row = job_run_to_json(&run, None);
    let readable = row["error_message"].as_str().unwrap();
    assert!(
        readable.contains("no repo root") && !readable.contains('{'),
        "historical JSON must be separated from the readable failure: {readable}"
    );
    assert_eq!(row["error_diagnostic"], diagnostic);
    assert_eq!(row["steps"][0]["error_diagnostic"], diagnostic);
    // The new audit field also reaches the public detail projection without
    // requiring a schema change to the stored job-run step.
    let displayed = run_display_steps(&run, || {
        vec![RunAuditStep {
            lock_wait_ms: None,
            step_index: 0,
            step_id: "implement".into(),
            started_at: None,
            finished_at: None,
            outcome: Some(AuditStepOutcome::Error),
            error_message: Some(readable.into()),
            error_code: None,
            error_diagnostic: Some(diagnostic.clone()),
        }]
    });
    assert_eq!(
        displayed.records[0].to_json()["error_diagnostic"],
        diagnostic
    );
    assert_eq!(displayed.records[0].to_json()["state"], "error");
    // Historical events with no diagnostic still project normally.
    run.steps[0].error_message = Some("legacy plain error".into());
    let legacy = job_run_to_json(&run, None);
    assert_eq!(legacy["error_message"], "legacy plain error");
    assert_eq!(legacy["error_diagnostic"], Value::Null);
}

/// The sentence is written from the typed code. A failure without a code, or
/// with one an agent made up, keeps its raw text alone, whatever that says.
#[test]
fn a_stopped_run_says_in_words_only_what_its_code_says() {
    let limit = "held on a provider usage limit. step `implement_one`: [provider_limit] \
                 provider=antigravity window=weekly resets_at=2026-12-26T06:49:00Z quota";
    for (code, message, sentence) in [
        (
            Some("provider_limit"),
            limit,
            Some("Antigravity's usage limit was reached; it resets on 26 December, 06:49 UTC"),
        ),
        (
            Some("provider_limit"),
            "a record without the fields",
            Some("The provider's usage limit was reached"),
        ),
        (
            Some("delivery_pr_draft"),
            limit,
            Some("The pull request is still a draft"),
        ),
        (Some("failing_test_unidentified"), limit, None),
        (None, limit, None),
    ] {
        let mut run: JobRun = serde_json::from_value(json!({
            "run_id": "jrun-stopped", "job_id": "task_pr_pipeline", "attempt": 1, "state": "held",
            "scheduled_at": "2026-12-20T20:21:00Z", "created_at": "2026-12-20T20:21:00Z",
        }))
        .unwrap();
        let step: JobRunStep = serde_json::from_value(json!({
            "step_index": 0, "target_type": "job", "target_id": "task_pr_pipeline",
            "state": "held", "error_code": code, "error_message": message,
        }))
        .unwrap();
        run.steps.push(step);
        let row = job_run_to_json(&run, None);
        assert_eq!(row["error_sentence"], json!(sentence), "{code:?}");
        assert_eq!(row["steps"][0]["error_sentence"], json!(sentence));
        assert_eq!(
            row["error_message"], message,
            "the raw text stays beside it"
        );
    }
}

/// A step read from the run log says the same sentence a stored step does.
#[test]
fn a_step_read_from_the_run_log_says_its_code_in_words() {
    let run: JobRun = serde_json::from_value(json!({
        "run_id": "jrun-logged", "job_id": "task_pr_pipeline", "attempt": 1, "state": "failed",
        "scheduled_at": "2026-12-20T20:21:00Z", "created_at": "2026-12-20T20:21:00Z",
    }))
    .unwrap();
    for (code, sentence) in [
        (
            Some("image_not_seen"),
            Some("The agent did not see the picture it was given"),
        ),
        (None, None),
    ] {
        let displayed = run_display_steps(&run, || {
            vec![RunAuditStep {
                lock_wait_ms: None,
                step_index: 0,
                step_id: "implement".into(),
                started_at: None,
                finished_at: None,
                outcome: Some(AuditStepOutcome::Error),
                error_message: Some("the picture was not read".into()),
                error_code: code.map(str::to_string),
                error_diagnostic: None,
            }]
        });
        let step = displayed.records[0].to_json();
        assert_eq!(step["error_code"], json!(code));
        assert_eq!(step["error_sentence"], json!(sentence));
    }
}

/// An audit-held step carries its typed hold code into the display
/// projection, sentence included: the dashboard's held-step lookup reads
/// this code first, so it must be the typed code the engine recorded, not
/// the generic pipeline code.
#[test]
fn a_held_step_read_from_the_run_log_keeps_its_typed_hold_code_and_sentence() {
    let run: JobRun = serde_json::from_value(json!({
        "run_id": "jrun-held", "job_id": "task_pr_pipeline", "attempt": 1, "state": "held",
        "scheduled_at": "2026-12-20T20:21:00Z", "created_at": "2026-12-20T20:21:00Z",
    }))
    .unwrap();
    for (code, message, sentence) in [
        (
            "forge_unavailable",
            "forge_unavailable: the forge refused the push of abc123 to refs/heads/agent-main 3 times",
            "The push did not go through, because the remote repository did not take it",
        ),
        (
            "git_object_link_escape",
            "policy denied: Git protection refuses symlink entry <primary>/.git/objects/ab/cdef",
            "Files of the repository's Git store are linked to another place, so the agent did not start",
        ),
    ] {
        let displayed = run_display_steps(&run, || {
            vec![RunAuditStep {
                lock_wait_ms: None,
                step_index: 0,
                step_id: "push".into(),
                started_at: None,
                finished_at: None,
                outcome: Some(AuditStepOutcome::Held),
                error_message: Some(message.into()),
                error_code: Some(code.into()),
                error_diagnostic: None,
            }]
        });
        let step = displayed.records[0].to_json();
        assert_eq!(step["state"], "held", "{code}");
        assert_eq!(step["error_code"], json!(code));
        assert_eq!(step["error_sentence"], json!(sentence));
    }
}
