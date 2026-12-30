//! Workflow-failure / interruption status events and history-note helpers.

use orbit_common::text::floor_char_boundary;
use orbit_types::task::{RunFailureBlock, TaskDecision, TaskStatus, missing_launcher_in};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedHold, HeldFailure, ReviewGateRefusal, StepFailureCode,
    TASK_AUTO_PIPELINE_JOB, TASK_GATE_PIPELINE_JOB,
};

use super::hosts::TaskAutomationUpdate;

pub const WORKFLOW_RUN_FAILED_EVENT: &str = "workflow_run_failed";

/// Status event for a task blocked because its run was reconciled
/// `interrupted` (the worker died under it). Distinct from
/// [`WORKFLOW_RUN_FAILED_EVENT`] so an operator can tell "resume it" apart
/// from "diagnose it".
pub const WORKFLOW_RUN_INTERRUPTED_EVENT: &str = "workflow_run_interrupted";

/// Maximum bytes of a run's `error_message` inlined verbatim into the
/// `workflow_run_failed` / `workflow_run_interrupted` history note. Beyond this the note keeps the leading
/// bytes and points at the run record for the rest.
///
/// This is the only size threshold on the history-note surface and it is
/// declared exactly once on purpose — `scripts/history/check-history-note-size.sh`
/// fails the build if a second one appears, because a threshold copied into a
/// second writer is a threshold that drifts.
///
/// 1000 was chosen from the real distribution of `job_run_steps.error_message`
/// (497 recorded step errors, 2026-08-09): p50=183 B, p95=676 B, p99=14,720 B,
/// max=80,939 B. It leaves the p95 message fully inline and elides 18 of 497
/// (3.6%) — the genuine bulk only. [ORB-10343]
pub const MAX_NOTE_ERROR_BYTES: usize = 1_000;

fn workflow_run_outcome(
    outcome: &str,
    job_id: &str,
    run_id: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> (String, RunFailureBlock) {
    // The typed block is persisted as built, so its text is redacted here.
    let note_job_id = orbit_common::security::redaction::redact_all(job_id);
    let error_code = error_code
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(recorded_failure_code);
    let note_error_code = error_code.as_deref().unwrap_or("-");
    let error_message = error_message
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    let redacted_error = orbit_common::security::redaction::redact_all(error_message);
    let missing_launcher = missing_launcher_in(&redacted_error);
    let elided_error = elide_note_error(run_id, &redacted_error);

    let note = format!(
        "workflow run {outcome}: job={note_job_id}, run_id={run_id}, error_code={note_error_code}, error={elided_error}"
    );
    let failure = RunFailureBlock {
        job_id: recorded_job_id(job_id),
        error_code: error_code.filter(|value| value != "-"),
        missing_launcher,
    };
    (note, failure)
}

/// The job id as it is recorded. Recovery tells a gate failure from a run
/// failure by these two built-in ids; any other id is free text.
fn recorded_job_id(job_id: &str) -> String {
    if [TASK_AUTO_PIPELINE_JOB, TASK_GATE_PIPELINE_JOB].contains(&job_id) {
        job_id.to_string()
    } else {
        orbit_common::security::redaction::redact_all(job_id)
    }
}

/// The code as it is recorded. One Orbit defines is a constant, not a secret,
/// and its readers need it exact, while redaction also replaces a sensitive
/// value found inside a longer word. Any other code is free text.
fn recorded_failure_code(code: &str) -> String {
    let held = HeldFailure::of_local(Some(code), None)
        .or_else(|| HeldFailure::of_claimed_leaf(Some(code), None));
    let defined = held.is_some_and(|held| held.error_code() == code)
        || ReviewGateRefusal::from_error_code(code).is_some()
        || !matches!(StepFailureCode::parse(code), StepFailureCode::Other(_));
    if defined {
        code.to_string()
    } else {
        orbit_common::security::redaction::redact_all(code)
    }
}

/// Keep the head of an oversized `error_message` and replace the tail with the
/// command that reads the full text back.
///
/// This is not lossy truncation. `job_run_steps.error_message` persists the
/// whole message for the life of the run record, so the note was carrying a
/// duplicate of an already-durable value; the elision drops the copy, not the
/// original. The retrieval command is written into the note itself so a reader
/// who hits the elision does not have to know where run records live.
///
/// A worktree-integrity failure serializes its entire `dirty_paths` list into
/// this field, which is how one ORB-10332 note reached 85 KB — 8% of all task
/// history bytes in the workspace, in a single entry. [ORB-10343]
fn elide_note_error(run_id: &str, error_message: &str) -> String {
    if error_message.len() <= MAX_NOTE_ERROR_BYTES {
        return error_message.to_string();
    }
    let head = &error_message[..floor_char_boundary(error_message, MAX_NOTE_ERROR_BYTES)];
    let total = error_message.len();
    format!(
        "{head}… [elided: error_message is {total} B; full text: \
         `orbit run show {run_id} --json`, field .run.steps[].error_message]"
    )
}

pub fn blocked_workflow_failure_update(
    job_id: &str,
    run_id: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> TaskAutomationUpdate {
    let (note, failure) = workflow_run_outcome("failed", job_id, run_id, error_code, error_message);
    TaskAutomationUpdate {
        status: Some(TaskStatus::Blocked),
        status_event: Some(WORKFLOW_RUN_FAILED_EVENT.to_string()),
        status_note: Some(note),
        status_decision: Some(TaskDecision::RunTransition {
            run_id: run_id.to_string(),
            failure: Some(failure),
        }),
        ..TaskAutomationUpdate::default()
    }
}

/// Block for a run that held for the operator: on recorded owner approval
/// (`owner_signoff_required`) or on a refused source repair. The run did not
/// fail; its task waits for that decision, so the note says `held`, not
/// `failed`. [ORB-23967] [ORB-42769]
pub fn blocked_workflow_held_update(
    job_id: &str,
    run_id: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> TaskAutomationUpdate {
    let (note, failure) = workflow_run_outcome("held", job_id, run_id, error_code, error_message);
    TaskAutomationUpdate {
        status: Some(TaskStatus::Blocked),
        status_event: Some(WORKFLOW_RUN_FAILED_EVENT.to_string()),
        status_note: Some(note),
        status_decision: Some(TaskDecision::RunTransition {
            run_id: run_id.to_string(),
            failure: Some(failure),
        }),
        ..TaskAutomationUpdate::default()
    }
}

pub fn blocked_workflow_interruption_update(
    job_id: &str,
    run_id: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> TaskAutomationUpdate {
    let (note, failure) =
        workflow_run_outcome("interrupted", job_id, run_id, error_code, error_message);
    TaskAutomationUpdate {
        status: Some(TaskStatus::Blocked),
        status_event: Some(WORKFLOW_RUN_INTERRUPTED_EVENT.to_string()),
        status_note: Some(format!("{note}; resume with `orbit job resume {run_id}`")),
        status_decision: Some(TaskDecision::RunTransition {
            run_id: run_id.to_string(),
            failure: Some(failure),
        }),
        ..TaskAutomationUpdate::default()
    }
}

/// [ORB-14258] Hold a task whose run failed because a required command fails
/// on its base exactly as on the candidate: back to `backlog` under
/// [`BASELINE_RED_HOLD_EVENT`], with the hold as its decision and in the note, rather than
/// `blocked`. Admission withholds the task until the required command passes
/// on a new base tip.
pub fn baseline_red_hold_update(job_id: &str, hold: &BaselineRedHold) -> TaskAutomationUpdate {
    TaskAutomationUpdate {
        status: Some(TaskStatus::Backlog),
        status_event: Some(BASELINE_RED_HOLD_EVENT.to_string()),
        status_note: Some(hold.text(&format!(
            "workflow run held: job={job_id}, run_id={}; required validation `{}` is red on base \
             {}{}, so the task waits in the backlog until the command passes on a new base tip",
            hold.run_id,
            hold.command,
            hold.base_sha,
            hold.failures_clause()
        ))),
        status_decision: Some(TaskDecision::BaselineRedHold(hold.clone())),
        ..TaskAutomationUpdate::default()
    }
}
