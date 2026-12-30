//! The guarded `review -> done` completion transition [ORB-11187].
//!
//! This is the single canonical path a completion-authorized run takes to move
//! delivered work to `done`, shared by local delivery and PR delivery. Keeping
//! it in one place is what makes the authorization invariant testable: the
//! transition refuses any source status other than `review`, so an opt-in
//! `--complete` run can never make a `proposed` task shippable, and it never
//! writes a review verdict, so no independent-review signal is fabricated.
//! A task that still owes a criterion after deploy stays in `review`, and so
//! does one whose implementer handed off a criterion unmet or partly met,
//! unless each such criterion is a `partial` owed to post-handoff evidence the
//! route observed on the head it landed: those are recorded met.
//!
//! `completion.hold` [ORB-23365]: a task whose complexity, type or tags
//! match a rule is held here too, at the canonical transition, so no path
//! through it reaches `done` without a person. Path rules need the diff a
//! route has before its merge — `pr_complete` and local delivery's
//! `git_merge` decide those before anything lands — so this last guard
//! carries no diff of its own.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskDecision, TaskStatus};
use orbit_types::workflow::{MetByPipelineRecord, ObservedEvidence};
use serde_json::{Value, json};

use crate::context::{HostEnvironment, RunLifecycle, TaskActivityUpdate};
use crate::executor::automation::input::{input_string_field, required_job_run_id};
use crate::executor::automation::vcs;
use crate::executor::automation::vcs::{
    ChangedPaths, evaluate_completion_hold, record_completion_hold, record_met_by_pipeline,
    record_unmet_criteria_hold, unmet_criteria_settlement,
};

/// Apply the guarded completion transition to every task named by the input.
///
/// `task_ids` (or the single `task_id`) selects the tasks. Already-`done` tasks
/// are skipped so a resumed run is idempotent; any task that is neither `review`
/// nor `done` is an error, because reaching completion from there would skip the
/// delivery the authorization was granted for.
pub fn task_complete<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let run_id = required_job_run_id(input, "task_complete")?;
    let task_ids = completion_task_ids(input)?;
    // This action observes no post-handoff evidence of its own.
    complete_tasks(
        host,
        run_id,
        &task_ids,
        &authorization_note(input, run_id),
        None,
        &[],
    )
}

/// The transition itself, over an already-resolved task selection.
///
/// PR-mode completion resolves and validates its bundle through the shared
/// handoff context first, so it calls this directly rather than re-deriving the
/// selection from raw input. `observed` is the post-handoff evidence the
/// route observed on the head it landed; it meets only `partial` criteria
/// owed to its kinds.
pub(in crate::executor::automation) fn complete_tasks<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    run_id: &str,
    task_ids: &[String],
    authorization: &str,
    status_decision: Option<TaskDecision>,
    observed: &[ObservedEvidence],
) -> Result<Value, OrbitError> {
    // Validate the whole batch before mutating any task: a refusal for a
    // later task must not leave earlier tasks already completed behind a
    // failed result [ORB-17622].
    let mut skipped_task_ids = Vec::new();
    let mut owed_task_ids = Vec::new();
    let mut unmet_holds: Vec<(String, String)> = Vec::new();
    let mut met_records: Vec<(String, MetByPipelineRecord)> = Vec::new();
    let mut planned: Vec<Task> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for task_id in task_ids {
        if !seen.insert(task_id.clone()) {
            continue;
        }
        let task = host.get_task(task_id)?;
        match task.status {
            TaskStatus::Done => {
                skipped_task_ids.push(task_id.clone());
                continue;
            }
            TaskStatus::Review => {}
            other => {
                return Err(OrbitError::Execution(format!(
                    "task_complete: task '{task_id}' must be in review to be completed; current status is {other}"
                )));
            }
        }
        // The latest delivery's unresolved criteria survive candidate reuse
        // by a fresh run, which may skip implementation and create no new
        // owed record. Keep the task in review until they are recorded met.
        let owed = !host.outstanding_owed_criteria(task_id, None)?.is_empty();
        if owed {
            owed_task_ids.push(task_id.clone());
        }
        // The implementer's own report that a criterion is unmet or partly
        // met is a person's decision, not the run's: hold the task. An owed
        // task is checked too, so the hold stays on record beside it. Only a
        // partial owed to evidence this route observed is met instead.
        let settlement = unmet_criteria_settlement(host, task_id, observed)?;
        let held = settlement.hold.is_some();
        if let Some(reason) = settlement.hold {
            unmet_holds.push((task_id.clone(), reason));
        }
        if let Some(met) = settlement.met {
            met_records.push((task_id.clone(), met));
        }
        if owed || held {
            continue;
        }
        planned.push(task);
    }

    for (task_id, record) in &met_records {
        record_met_by_pipeline(host, task_id, record)?;
    }
    for (task_id, reason) in &unmet_holds {
        record_unmet_criteria_hold(host, task_id, run_id, reason)?;
    }

    // [ORB-23365] Hold the whole planned bundle when any planned task's
    // complexity, type or tags match a rule, exactly as a route's own
    // pre-merge decision holds its bundle. `paths` rules cannot match
    // here: the route that merged already read the diff it landed.
    let mut held_task_ids = Vec::new();
    let mut completion_hold = None;
    if !planned.is_empty() {
        let rules = &host.run_settings().completion_hold_rules;
        if let Some(hold) =
            evaluate_completion_hold(rules, &planned, &ChangedPaths::NoDiff, run_id)?
        {
            held_task_ids = planned.iter().map(|task| task.id.clone()).collect();
            record_completion_hold(host, &held_task_ids, &hold)?;
            completion_hold = Some(hold);
        }
    }

    let mut completed_task_ids = Vec::new();
    for task in &planned {
        if !held_task_ids.is_empty() {
            break;
        }
        host.update_task_from_activity(
            &task.id,
            TaskActivityUpdate {
                status: TaskStatus::Done,
                expected_status: task.status,
                // A completion transition delivers work someone else authored;
                // it must not overwrite that record.
                execution_summary: None,
                comment: None,
                note: Some(authorization.to_string()),
                status_decision: status_decision.clone(),
                agent: None,
                model: vcs::ship_done_attribution(task),
                calling_run_id: Some(run_id.to_string()),
            },
        )?;
        completed_task_ids.push(task.id.clone());
    }

    let unmet_task_ids: Vec<&String> = unmet_holds.iter().map(|(task_id, _)| task_id).collect();
    let met_task_ids: Vec<&String> = met_records.iter().map(|(task_id, _)| task_id).collect();
    Ok(json!({
        "phase": "complete",
        "completed_task_ids": completed_task_ids,
        "skipped_task_ids": skipped_task_ids,
        "owed_task_ids": owed_task_ids,
        "unmet_criteria_task_ids": unmet_task_ids,
        "criteria_met_by_pipeline_task_ids": met_task_ids,
        "held_task_ids": held_task_ids,
        "completion_hold": completion_hold,
        "authorization": authorization,
    }))
}

/// The durable authorization provenance recorded on each transition.
///
/// The run id is always present and links the transition back to the run whose
/// persisted input carries `completion: done`; `authorized_by` names the
/// submitting operator when the submission surface supplied one.
pub(in crate::executor::automation) fn authorization_note(input: &Value, run_id: &str) -> String {
    match input_string_field(input, "authorized_by") {
        Some(actor) => {
            format!("completion authorized by operator '{actor}' for run {run_id}")
        }
        None => format!("completion authorized by run {run_id}"),
    }
}

fn completion_task_ids(input: &Value) -> Result<Vec<String>, OrbitError> {
    let mut task_ids = Vec::new();
    for key in ["task_ids", "completed_task_ids"] {
        if let Some(values) = input.get(key).and_then(Value::as_array) {
            task_ids.extend(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned),
            );
        }
    }
    if let Some(task_id) = input_string_field(input, "task_id") {
        task_ids.push(task_id);
    }
    let mut seen = std::collections::HashSet::new();
    task_ids.retain(|task_id| seen.insert(task_id.clone()));
    if task_ids.is_empty() {
        return Err(OrbitError::InvalidInput(
            "task_complete requires a non-empty input.task_ids or input.task_id".to_string(),
        ));
    }
    Ok(task_ids)
}
