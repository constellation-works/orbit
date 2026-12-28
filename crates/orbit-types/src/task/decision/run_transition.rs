//! The run that wrote a status transition, read from
//! [`TaskDecision::RunTransition`] (or the run a [`TaskDecision::FinalRecovery`]
//! decision belongs to), together with the structured failure metadata carried
//! by workflow-failure blocks ([`RunFailureBlock`], [`MissingLauncher`]) and
//! the one legacy reader for entries written before the decision existed.

use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::task::TaskHistoryEntry;

const MISSING_LAUNCHER_PREFIX: &str = "provider launcher `";

const MISSING_LAUNCHER_PROVIDER: &str = "` for provider `";

const MISSING_LAUNCHER_SUFFIX: &str = "` was not found";

/// A provider launcher that dispatch could not find, as named by the
/// permanent spawn error provider launcher lookup returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingLauncher {
    /// Configured launcher program name or path.
    pub program: String,
    /// Provider whose launcher could not be resolved.
    pub provider: String,
}

/// Structured failure metadata carried on a [`TaskDecision::RunTransition`]
/// that blocked a task after a workflow run failed, held on owner sign-off,
/// or was interrupted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFailureBlock {
    /// Workflow job that blocked the task.
    pub job_id: String,
    /// Normalized step or run error code, when one was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// Provider launcher named by the redacted step error message, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_launcher: Option<MissingLauncher>,
}

impl TaskHistoryEntry {
    /// The run this entry attributes itself to: the run that shelved the task
    /// in `blocked` or `backlog`, or the final-recovery run that settled it.
    ///
    /// Reads the typed decision. An entry with no decision was written before
    /// it existed (or by an older binary or replica) and names the run only
    /// in its note; the legacy note reader below reads that. Callers decide which
    /// actor, status and event they trust.
    pub fn transition_run_id(&self) -> Option<&str> {
        match &self.decision {
            Some(
                TaskDecision::RunTransition { run_id, .. }
                | TaskDecision::FinalRecovery { run_id, .. },
            ) => Some(run_id),
            Some(_) => None,
            None => legacy_note_run_id(&self.event, self.note.as_deref()?),
        }
    }
}

/// Format the canonical "provider launcher not found" sentence. Kept beside
/// [`missing_launcher_in`] so the writer and reader cannot drift.
#[must_use]
pub fn missing_launcher_message(program: &str, provider: &str) -> String {
    format!(
        "{MISSING_LAUNCHER_PREFIX}{program}{MISSING_LAUNCHER_PROVIDER}{provider}{MISSING_LAUNCHER_SUFFIX}"
    )
}

/// The launcher a "provider launcher not found" failure names, wherever that
/// error appears in `text` — a run step's error message or a legacy
/// task-history note that quotes it. The failure is permanent for its run but
/// not for its task: installing the launcher fixes it, so callers that
/// re-check blocked tasks need the program back out of the recorded text.
/// Parsed here, beside [`missing_launcher_message`], so the format and its
/// reader cannot drift.
#[must_use]
pub fn missing_launcher_in(text: &str) -> Option<MissingLauncher> {
    let (_, rest) = text.split_once(MISSING_LAUNCHER_PREFIX)?;
    let (program, rest) = rest.split_once(MISSING_LAUNCHER_PROVIDER)?;
    let (provider, _) = rest.split_once(MISSING_LAUNCHER_SUFFIX)?;
    if program.is_empty() || program.contains('`') || provider.contains('`') {
        return None;
    }
    Some(MissingLauncher {
        program: program.to_string(),
        provider: provider.to_string(),
    })
}

/// Compatibility reader for status notes written before
/// [`TaskDecision::RunTransition`]. Each producer named its run in its own
/// grammar, which new entries keep writing byte for byte:
///
/// - workflow failure and interruption: `…, run_id=<id>, …`;
/// - a final-recovery escalation: `final recovery (run_id=<id>) escalated: …`;
/// - a final-recovery requeue, completion, rejection or archive:
///   `final recovery (run_id=<id>): …`;
/// - a run's failure handoff and an expired forge hold: `…: run=<id>,` or
///   `…: run=<id>;`.
///
/// Any other event names no run here.
// compat-until: 2026-12-07 (d9e52e798432)
fn legacy_note_run_id<'a>(event: &str, note: &'a str) -> Option<&'a str> {
    const FINAL_RECOVERY_PREFIX: &str = "final recovery (run_id=";
    match event {
        "workflow_run_failed" | "workflow_run_interrupted" => {
            note.split_once(", run_id=")?.1.split(',').next()
        }
        "final_recovery_escalated" => note
            .strip_prefix(FINAL_RECOVERY_PREFIX)?
            .split_once(") escalated:")
            .map(|(id, _)| id),
        "final_recovery_requeued"
        | super::FINAL_RECOVERY_COMPLETED_EVENT
        | "final_recovery_rejected"
        | "final_recovery_archived" => note
            .strip_prefix(FINAL_RECOVERY_PREFIX)?
            .split_once("):")
            .map(|(id, _)| id),
        "pr_failure_handoff"
        | "pr_conflict_blocked"
        | "validation_environment_blocked"
        | "review_gate_escalation"
        | crate::workflow::FORGE_UNAVAILABLE_EXPIRED_EVENT => {
            let id = note
                .split_once(": run=")?
                .1
                .split([',', ';'])
                .next()?
                .trim();
            (!id.is_empty()).then_some(id)
        }
        _ => None,
    }
}
