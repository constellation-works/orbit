//! Pipeline success guard and its terminal-result audit.
//!
//! [ORB-15202] A failed guard records the leaf it echoes on its own run
//! (`root_cause`) and names that leaf instead of nesting the child's text;
//! children that were all cancelled end the parent cancelled, not failed.

use orbit_common::text::floor_char_boundary;
use orbit_engine::DispatchError;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::RunRootCause;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::app::run::PipelineWaitStatus;
use crate::app::run::record_run_root_cause;
use crate::app::run::run_root_cause;
use crate::runtime::Stored;
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};

/// The child results a guard step checks: one `result`, a `results` list, or
/// both. A null either way is absent.
#[derive(Default, Deserialize)]
struct CheckedResults {
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    results: Field<Vec<Value>>,
}

impl CheckedResults {
    fn parse(input: &Value) -> Self {
        Self::deserialize(input).unwrap_or_default()
    }
}

/// One task outcome inside a task-pilot apply result.
#[derive(Default, Deserialize)]
struct CheckedTaskOutcome {
    #[serde(default)]
    outcome: Field<String>,
}

/// One partition decision inside a task-pilot apply result.
#[derive(Default, Deserialize)]
struct CheckedPartitionDecision {
    #[serde(default)]
    outcome: Field<String>,
    #[serde(default)]
    task_outcomes: Field<Vec<CheckedTaskOutcome>>,
}

/// One child result a guard checks, parsed once: a wait entry, an
/// `invoke_and_wait` summary, a synthetic admission stop or a task-pilot
/// apply result. A field of the wrong JSON type reads as absent to the guard;
/// the recording path still refuses a non-string `error`.
#[derive(Default, Deserialize)]
struct CheckedEntry {
    #[serde(default)]
    run_id: Field<String>,
    #[serde(default)]
    status: Field<PipelineWaitStatus>,
    #[serde(default)]
    error: Field<String>,
    #[serde(default)]
    error_code: Field<String>,
    #[serde(default)]
    failure_kind: Field<String>,
    /// A task-pilot apply result, named by its counts instead of a run.
    #[serde(default)]
    partition_decisions: Field<Vec<CheckedPartitionDecision>>,
    #[serde(default)]
    task_outcomes: Field<Vec<CheckedTaskOutcome>>,
    #[serde(default)]
    applied_count: Field<u64>,
    #[serde(default)]
    unresolved_count: Field<u64>,
}

impl CheckedEntry {
    /// A non-object entry has none of the fields.
    fn parse(entry: &Value) -> Self {
        if entry.is_object() {
            Self::deserialize(entry).unwrap_or_default()
        } else {
            Self::default()
        }
    }

    fn has_partition_decisions(&self) -> bool {
        self.partition_decisions.valid().is_some()
    }

    /// A task-pilot apply that applied at least one task while leaving
    /// others unresolved: its applied results stand, and the unresolved
    /// tasks are held for the operator rather than failing the siblings'
    /// results [ORB-21172].
    fn is_partial_apply(&self) -> bool {
        self.has_partition_decisions()
            && self
                .status
                .valid()
                .is_some_and(|status| status.as_str() == "failed")
            && self.applied_count.valid().copied().unwrap_or(0) > 0
            && self.unresolved_count.valid().copied().unwrap_or(0) > 0
    }

    /// A failed task-pilot apply whose every unresolved task is an
    /// apply-rejected assessment (`invalid` after the targeted repair
    /// round): the refusal is fail-closed by design and its tasks are
    /// already held for the operator, so the run is held regardless of
    /// how many tasks applied [ORB-24083]. Any other failure — a failed
    /// or skipped partition whose tasks are not all `invalid`, a missing
    /// apply envelope, or no unresolved tasks — still fails the guard.
    fn is_rejected_apply_hold(&self) -> bool {
        if !self.has_partition_decisions()
            || !self
                .status
                .valid()
                .is_some_and(|status| status.as_str() == "failed")
        {
            return false;
        }
        let unresolved_count = self.unresolved_count.valid().copied().unwrap_or(0);
        if unresolved_count == 0 {
            return false;
        }
        let Some(partitions) = self.partition_decisions.valid() else {
            return false;
        };
        // A skipped partition settled its tasks stale, not rejected.
        if partitions
            .iter()
            .any(|partition| partition.outcome.valid().map(String::as_str) == Some("skipped_stale"))
        {
            return false;
        }
        // The unresolved task outcomes, from the rolled-up list when the
        // apply carries one and otherwise from its partition decisions.
        match self.task_outcomes.valid() {
            Some(outcomes) if !outcomes.is_empty() => {
                Self::outcomes_all_rejected(outcomes, unresolved_count)
            }
            _ => self.partitions_all_rejected(unresolved_count),
        }
    }

    fn partitions_all_rejected(&self, unresolved_count: u64) -> bool {
        let Some(partitions) = self.partition_decisions.valid() else {
            return false;
        };
        let outcomes = partitions
            .iter()
            .filter_map(|partition| partition.task_outcomes.valid())
            .flatten()
            .collect::<Vec<_>>();
        if outcomes.is_empty() {
            return false;
        }
        let unresolved = outcomes
            .iter()
            .filter(|task| {
                !matches!(
                    task.outcome.valid().map(String::as_str),
                    Some("applied" | "already_applied" | "superseded" | "escalated")
                )
            })
            .collect::<Vec<_>>();
        unresolved.len() as u64 == unresolved_count
            && unresolved
                .iter()
                .all(|task| task.outcome.valid().map(String::as_str) == Some("invalid"))
    }

    fn outcomes_all_rejected(outcomes: &[CheckedTaskOutcome], unresolved_count: u64) -> bool {
        let unresolved = outcomes
            .iter()
            .filter(|task| {
                !matches!(
                    task.outcome.valid().map(String::as_str),
                    Some("applied" | "already_applied" | "superseded" | "escalated")
                )
            })
            .collect::<Vec<_>>();
        !unresolved.is_empty()
            && unresolved.len() as u64 == unresolved_count
            && unresolved
                .iter()
                .all(|task| task.outcome.valid().map(String::as_str) == Some("invalid"))
    }

    fn run_id(&self) -> Option<&str> {
        self.run_id
            .valid()
            .map(String::as_str)
            .filter(|run_id| !run_id.trim().is_empty())
    }
}

/// An entry field that is absent or null, holds the expected type, or holds
/// some other JSON value.
#[derive(Default)]
enum Field<T> {
    #[default]
    Absent,
    Valid(T),
    Invalid,
}

impl<T> Field<T> {
    fn valid(&self) -> Option<&T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Absent | Self::Invalid => None,
        }
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(deserializer)? {
            Value::Null => Self::Absent,
            value => T::deserialize(value).map_or(Self::Invalid, Self::Valid),
        })
    }
}

pub(crate) fn pipeline_success_guard(
    runtime: &Stored,
    action: &str,
    input: &Value,
) -> Result<Value, DispatchError> {
    let allow_non_success = input
        .get("allow_non_success")
        .map(|value| {
            value.as_bool().ok_or_else(|| {
                DispatchError::action_failed(
                    action,
                    "`allow_non_success` must be a boolean".to_string(),
                )
            })
        })
        .transpose()?
        .unwrap_or(false);
    if allow_non_success {
        return record_pipeline_results(action, input);
    }

    let context = input
        .get("context")
        .and_then(Value::as_str)
        .unwrap_or("pipeline child run");
    let checked = CheckedResults::parse(input);
    let mut entries = Vec::new();
    if let Some(result) = &checked.result {
        entries.push(("result".to_string(), CheckedEntry::parse(result)));
    }
    match &checked.results {
        Field::Absent => {}
        Field::Valid(results) => entries.extend(
            results
                .iter()
                .enumerate()
                .map(|(idx, entry)| (format!("results[{idx}]"), CheckedEntry::parse(entry))),
        ),
        Field::Invalid => {
            return Err(DispatchError::action_failed(
                action,
                "`results` must be an array".to_string(),
            ));
        }
    }
    if entries.is_empty() {
        return Err(DispatchError::action_failed(
            action,
            "expected `result` or `results` to check".to_string(),
        ));
    }

    let held_count = entries
        .iter()
        .filter(|(_, entry)| {
            entry
                .status
                .valid()
                .is_some_and(PipelineWaitStatus::is_held)
                || entry.is_partial_apply()
                || entry.is_rejected_apply_hold()
        })
        .count();
    let rejected_apply_held_count = entries
        .iter()
        .filter(|(_, entry)| entry.is_rejected_apply_hold())
        .count();
    let mut failures = Vec::new();
    let mut root_causes = Vec::new();
    let mut all_cancelled = true;
    for (label, entry) in &entries {
        let cancelled = entry.status.valid() == Some(&PipelineWaitStatus::Cancelled);
        // [ORB-15202] A failed child stands for the leaf it echoes: name that
        // leaf instead of nesting its parents' copies of the leaf's text.
        let root_cause = (!cancelled)
            .then(|| entry_root_cause(runtime, entry))
            .flatten();
        let Some(failure) = pipeline_wait_entry_failure(label, entry, root_cause.as_ref()) else {
            continue;
        };
        all_cancelled &= cancelled;
        failures.push(failure);
        root_causes.extend(root_cause);
    }

    if !failures.is_empty() && all_cancelled {
        // An operator cancelled every child that did not succeed: the parent
        // ends cancelled with them, not failed.
        return Err(DispatchError::ChildRunCancelled {
            message: bounded_guard_text(&format!("{context} cancelled: {}", failures.join("; "))),
        });
    }
    if !failures.is_empty() {
        if let (Some(parent), Some(cause)) = (parent_run_id(input), root_causes.first()) {
            record_run_root_cause(runtime, parent, cause);
        }
        return Err(DispatchError::action_failed(
            action,
            bounded_guard_text(&format!(
                "{context} did not succeed: {}",
                failures.join("; ")
            )),
        ));
    }

    Ok(serde_json::json!({
        "succeeded": true,
        "checked_count": entries.len(),
        "held_count": held_count,
        "rejected_apply_held_count": rejected_apply_held_count,
    }))
}

/// The run this guard step belongs to. The dispatcher exposes it as
/// `job_run_id` when the input already carried a `run_id` of its own.
fn parent_run_id(input: &Value) -> Option<&str> {
    ["job_run_id", "run_id"]
        .iter()
        .find_map(|field| input.get(*field).and_then(Value::as_str))
        .filter(|run_id| !run_id.trim().is_empty())
}

/// The leaf failure a failed child entry stands for: the root cause its run
/// recorded, else the child run itself. A child whose run is not recorded
/// still stands for itself; an entry without a run id stands for nothing.
fn entry_root_cause(runtime: &Stored, entry: &CheckedEntry) -> Option<RunRootCause> {
    let status = entry.status.valid()?;
    if status.is_success() || status.is_held() {
        return None;
    }
    let run_id = entry.run_id()?;
    let recorded = run_root_cause(runtime, run_id).unwrap_or_else(|error| {
        tracing::warn!(run_id, %error, "could not read a failed child's root cause");
        None
    });
    let mut cause = recorded.unwrap_or_else(|| RunRootCause {
        leaf_run_id: run_id.to_string(),
        task_id: None,
        step: None,
        code: None,
    });
    // An unrecorded child may still carry a typed code from the wait result.
    // Its terminal outcome is the fallback, never its message body.
    if cause.leaf_run_id == run_id && cause.code.is_none() {
        cause.code = entry
            .error_code
            .valid()
            .or_else(|| entry.failure_kind.valid())
            .filter(|code| !code.trim().is_empty())
            .cloned()
            .or_else(|| Some(status.to_string()));
    }
    Some(cause)
}

/// Validate and retain terminal child results without converting a child
/// failure into a failure of the workspace-level sequencer.
///
/// This is deliberately an opt-in policy on the existing guard action. Gate
/// and wrapper pipelines keep their fail-fast behavior; only a caller
/// that explicitly asks to record terminal non-successes receives counts and
/// the exact entries it supplied. Structural problems remain errors because a
/// missing run id or non-terminal status is not an observed leaf outcome.
fn record_pipeline_results(action: &str, input: &Value) -> Result<Value, DispatchError> {
    let results = match CheckedResults::parse(input).results {
        Field::Valid(results) => results,
        Field::Absent => {
            return Err(DispatchError::action_failed(
                action,
                "expected `results` to record".to_string(),
            ));
        }
        Field::Invalid => {
            return Err(DispatchError::action_failed(
                action,
                "`results` must be an array".to_string(),
            ));
        }
    };
    if results.is_empty() {
        return Err(DispatchError::action_failed(
            action,
            "expected at least one `results` entry to record".to_string(),
        ));
    }

    let mut succeeded_count = 0usize;
    let mut non_success_count = 0usize;
    let mut held_count = 0usize;
    for (idx, entry) in results.iter().enumerate() {
        let label = format!("results[{idx}]");
        let entry = CheckedEntry::parse(entry);
        let run_id = entry.run_id().ok_or_else(|| {
            DispatchError::action_failed(action, format!("{label} missing non-empty string run_id"))
        })?;
        let status = entry.status.valid().ok_or_else(|| {
            DispatchError::action_failed(action, format!("{label} missing string status"))
        })?;
        if matches!(entry.error, Field::Invalid) {
            return Err(DispatchError::action_failed(
                action,
                format!("{label} run {run_id} has non-string error"),
            ));
        }
        match status {
            PipelineWaitStatus::Success | PipelineWaitStatus::Succeeded => succeeded_count += 1,
            PipelineWaitStatus::Held => held_count += 1,
            PipelineWaitStatus::Failed
            | PipelineWaitStatus::Cancelled
            | PipelineWaitStatus::Interrupted
            | PipelineWaitStatus::Timeout => non_success_count += 1,
            other => {
                return Err(DispatchError::action_failed(
                    action,
                    format!("{label} run {run_id} has non-terminal status {other}"),
                ));
            }
        }
    }

    Ok(serde_json::json!({
        "succeeded": non_success_count == 0,
        "checked_count": results.len(),
        "succeeded_count": succeeded_count,
        "non_success_count": non_success_count,
        "held_count": held_count,
        "results": results,
    }))
}

/// Persist each opt-in result-accounting batch independently of the loop's
/// same-id pipeline key, which is overwritten by the next iteration.
/// Parent run state still owns child linkage; this audit row owns the batch's
/// exact result list and aggregate counts for durable history readers.
pub(crate) fn record_pipeline_results_audit(
    runtime: &Stored,
    action: &str,
    input: &Value,
    output: &Value,
) -> Result<(), DispatchError> {
    if input.get("allow_non_success").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }

    let parent_run_id = input
        .get("run_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let payload = serde_json::json!({
        "parent_run_id": parent_run_id,
        "parent_step_id": input.get("step_id"),
        "context": input.get("context"),
        "checked_count": output.get("checked_count"),
        "succeeded_count": output.get("succeeded_count"),
        "non_success_count": output.get("non_success_count"),
        "held_count": output.get("held_count"),
        "results": output.get("results"),
    });
    let arguments_json = serde_json::to_string(&payload).map_err(|error| {
        DispatchError::action_failed(
            action,
            format!("serialize pipeline.child_results payload: {error}"),
        )
    })?;

    record_system_audit_event(
        runtime,
        SystemAuditEvent {
            execution_id_prefix: "audit-pipeline-child-results",
            command: "pipeline.child_results",
            subcommand: None,
            tool_name: None,
            target_type: "job_run",
            target_id: parent_run_id.as_deref(),
            role: "admin",
            status: AuditEventStatus::Success,
            arguments_json,
            error_message: None,
            workspace_id: None,
            task_id: None,
            attribution: AuditRunAttribution::Run(parent_run_id.clone()),
        },
    )
    .map_err(|error| {
        DispatchError::action_failed(
            action,
            format!("record pipeline.child_results audit: {error}"),
        )
    })
}

fn pipeline_wait_entry_failure(
    label: &str,
    entry: &CheckedEntry,
    root_cause: Option<&RunRootCause>,
) -> Option<String> {
    let Some(status) = entry.status.valid() else {
        return Some(format!("{label} missing string status"));
    };
    if status.is_success()
        || status.is_held()
        || entry.is_partial_apply()
        || entry.is_rejected_apply_hold()
    {
        return None;
    }

    let run_id = entry.run_id.valid().map_or("<unknown>", String::as_str);
    if let Some(cause) = root_cause {
        let known = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".to_string());
        return Some(format!(
            "{label} run {} status {status}: echoes leaf run {} (task {}, step {}, code {})",
            bounded_guard_text(run_id),
            bounded_guard_text(&cause.leaf_run_id),
            bounded_guard_text(&known(&cause.task_id)),
            bounded_guard_text(&known(&cause.step)),
            bounded_guard_text(&known(&cause.code)),
        ));
    }
    let error = entry
        .error
        .valid()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty());
    if entry.has_partition_decisions() {
        let applied = entry.applied_count.valid().copied().unwrap_or(0);
        let unresolved = entry.unresolved_count.valid().copied().unwrap_or(0);
        let counts = format!("{applied} applied, {unresolved} unresolved");
        return Some(match error {
            // The apply step's own error already carries these counts.
            Some(error) if error.contains(&counts) => {
                format!("{label} task-pilot apply status {status}: {error}")
            }
            Some(error) => format!("{label} task-pilot apply status {status}: {error} ({counts})"),
            None => format!("{label} task-pilot apply status {status} ({counts})"),
        });
    }
    Some(match error {
        Some(error) => format!(
            "{label} run {run_id} status {status}: {}",
            bounded_guard_text(error)
        ),
        None => format!("{label} run {run_id} status {status}"),
    })
}

/// Parent echoes stay bounded even for malformed identities or many children.
fn bounded_guard_text(text: &str) -> String {
    const LIMIT: usize = 4096;
    if text.len() <= LIMIT {
        return text.to_string();
    }
    format!("{}…", &text[..floor_char_boundary(text, LIMIT - 3)])
}
