use orbit_types::task::{ExecutionLocation, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{JobRunState, JobV2, PipelineState};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::runtime::run::task_coupling::FINAL_RECOVERY_REQUEUED_EVENT;
use crate::runtime::run_input::carried_task_ids;

/// The batch/ownership id embedded in the earliest successful checkpoint that
/// carries one. `worktree_setup` is step 0 of every task pipeline and emits
/// both `job_run_id` and `batch_id`, so this resolves to the run that actually
/// owns the reused worktree — which is the id the resumed delivery tail keeps
/// templating into `git_push` / `pr_open` / `pr_promote`.
/// Checkpointed output fields that carry the batch/ownership identity a
/// resumed delivery tail keeps using (`worktree_setup` emits both).
const OWNERSHIP_ID_FIELDS: [&str; 2] = ["job_run_id", "batch_id"];

/// Fields that name the tasks a reused delivery checkpoint will act on.
const RESUME_TARGET_ID_FIELDS: &[&str] = &[
    "task_id",
    "task_ids",
    "performed_task_ids",
    "reused_task_ids",
];

/// Run ids are machine-local. For older runs without a recorded location,
/// retain the conservative refusal on any matching claim.
pub(super) fn claim_matches_run(
    bound: &orbit_store::contract::ClaimRun,
    run_id: &str,
    origin: Option<&ExecutionLocation>,
) -> bool {
    bound.run_id == run_id && origin.is_none_or(|origin| origin.machine_id == bound.machine_id)
}

/// The run a system block attributes itself to, when resume may undo it:
/// workflow failure or interruption, a final-recovery escalation, or the
/// run's own failure handoff or expired forge hold, as
/// [`TaskHistoryEntry::transition_run_id`] reads it. Any other block,
/// including an operator decision, returns `None` and stays put.
pub(super) fn blocking_run_id(entry: &TaskHistoryEntry) -> Option<&str> {
    if entry.by != SYSTEM_ACTOR_LABEL || entry.to_status != Some(TaskStatus::Blocked) {
        return None;
    }
    entry.transition_run_id()
}

/// The run a system final-recovery requeue to `backlog` attributes itself
/// to. An operator's move to `backlog` returns `None`.
pub(super) fn requeuing_run_id(entry: &TaskHistoryEntry) -> Option<&str> {
    if entry.by != SYSTEM_ACTOR_LABEL
        || entry.to_status != Some(TaskStatus::Backlog)
        || entry.event != FINAL_RECOVERY_REQUEUED_EVENT
    {
        return None;
    }
    entry.transition_run_id()
}

/// The run that shelved a task in `blocked` or `backlog`, when delivery or
/// final recovery did and resume may undo it; `None` for an operator's
/// decision. Only the task's latest status entry counts.
pub(crate) fn shelving_run_id(history: &[TaskHistoryEntry]) -> Option<&str> {
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())?;
    blocking_run_id(entry).or_else(|| requeuing_run_id(entry))
}

/// Resolve host actions, never agent claims or a step name alone. A promotion
/// must be in the reused prefix and name the task. Later failed steps and
/// exhaustion of the job do not discard the stage already reached.
pub(super) fn review_checkpoints(job: &JobV2, state: &PipelineState) -> BTreeMap<String, Value> {
    let mut promoted = BTreeMap::new();
    for (index, step) in job.steps.iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            break;
        };
        let action = step.deterministic_action();
        let status = state.step_states.get(&index);
        if action == Some("pr_complete") && status != Some(&JobRunState::Success) {
            return promoted;
        }
        if !matches!(status, Some(JobRunState::Success | JobRunState::Skipped)) {
            break;
        }
        if action != Some("pr_promote") || status != Some(&JobRunState::Success) {
            continue;
        }
        let Some(output) = state.step_outputs.get(&index) else {
            break;
        };
        // A false `when` is checkpointed as success with null output (for
        // example the alternate no-diff promotion in the shipped pipeline).
        if output.is_null() {
            continue;
        }
        if state.pipeline.get(&step.id) != Some(output)
            || output.get("phase").and_then(Value::as_str) != Some("promote")
        {
            break;
        }
        for field in ["performed_task_ids", "reused_task_ids"] {
            for id in output
                .get(field)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                promoted.insert(id.to_string(), output.clone());
            }
        }
    }
    promoted
}

pub(super) fn checkpoint_ownership_id(state: &PipelineState) -> Option<String> {
    state
        .step_states
        .iter()
        .filter(|(_, step_state)| **step_state == JobRunState::Success)
        .filter_map(|(index, _)| state.step_outputs.get(index))
        .find_map(|output| {
            OWNERSHIP_ID_FIELDS.iter().find_map(|field| {
                output
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
            })
        })
}

/// Tasks this resume must compare with the lineage binding.
///
/// The run input always counts. Checkpoint outputs count only when they carry
/// a batch id, which is the delivery tail that skips `worktree_setup`. A drain
/// checkpoint without that id is left to its own admission.
pub(super) fn resume_binding_task_ids(
    input: &Value,
    resume_state: Option<&PipelineState>,
) -> BTreeSet<String> {
    let mut ids = task_ids_from_input(input).unwrap_or_default();
    let Some(state) = resume_state else {
        return ids;
    };
    // The typed hold records the delivery's admitted targets, which can differ
    // from the submitted job's task set. Check their bindings before reuse.
    if let Some(hold) = &state.pull_drain.pr_open_graphql_quota_hold {
        ids.extend(hold.delivery_task_ids.iter().cloned());
    }
    if checkpoint_ownership_id(state).is_none() {
        return ids;
    }
    collect_resume_task_ids(&state.initial_input, &mut ids);
    collect_resume_task_ids(&state.pipeline, &mut ids);
    for output in state.step_outputs.values() {
        collect_resume_task_ids(output, &mut ids);
    }
    ids
}

fn collect_resume_task_ids(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if RESUME_TARGET_ID_FIELDS.contains(&key.as_str()) {
                    push_resume_task_ids(child, ids);
                } else {
                    collect_resume_task_ids(child, ids);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_resume_task_ids(item, ids);
            }
        }
        _ => {}
    }
}

fn push_resume_task_ids(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::String(id) => insert_resume_task_id(id, ids),
        Value::Array(items) => {
            for item in items {
                if let Some(id) = item.as_str() {
                    insert_resume_task_id(id, ids);
                }
            }
        }
        _ => {}
    }
}

fn insert_resume_task_id(id: &str, ids: &mut BTreeSet<String>) {
    let id = id.trim();
    if !id.is_empty() {
        ids.insert(id.to_string());
    }
}

/// Why resume will not adopt `task_id`'s current binding.
pub(super) fn foreign_binding_message(
    task_id: &str,
    source_run_id: &str,
    bound_run: Option<&str>,
    machine: Option<&ExecutionLocation>,
) -> String {
    let binding = match (bound_run, machine) {
        (Some(run_id), Some(location)) => {
            let name = location.machine_name.as_deref().unwrap_or("unnamed");
            format!("job run '{run_id}' on {name} ({})", location.machine_id)
        }
        (Some(run_id), None) => format!("job run '{run_id}'"),
        (None, Some(location)) => {
            let name = location.machine_name.as_deref().unwrap_or("unnamed");
            format!("machine {name} ({})", location.machine_id)
        }
        (None, None) => "no run".to_string(),
    };
    let next = if machine.is_some() {
        "Continue that binding on its machine, or admit a new attempt after an authorized rebind"
    } else {
        "Admit a new attempt after an authorized rebind"
    };
    format!(
        "task '{task_id}' is bound to {binding}, not resume source '{source_run_id}'. \
         Resume refuses before reusing this lineage's checkpoints or rendering its validation input. \
         {next}; resume does not overwrite a foreign claim"
    )
}

/// Task ids the run input explicitly targets, if any. An auto-discovery run
/// names none, in which case lineage ownership is the only scope.
pub(crate) fn task_ids_from_input(input: &Value) -> Option<BTreeSet<String>> {
    let ids = carried_task_ids(input);
    (!ids.is_empty()).then_some(ids)
}
