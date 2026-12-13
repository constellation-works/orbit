//! A backlog return an act proposes, judged against what the task's delivery
//! holds.
//!
//! `orbit.task.update` refuses to return a blocked or review task whose
//! delivery published a candidate it cannot authenticate, or whose run is held
//! on the forge: the move would strand the candidate. An act that proposes
//! that move can never apply, so the raise refuses it with the route that
//! keeps the candidate, and the approval reads the same judgment again, on
//! the task as it stands then, before any act is called.

use orbit_common::OrbitError;
use orbit_common::governance::task::task_id_alias_str;
use orbit_types::task::{DecisionAct, Task, TaskStatus};
use serde_json::Value;

use crate::app::task;
use crate::app::task::TaskPublicationPort;
use crate::runtime::Run;

/// The one tool whose status write returns a task to the backlog.
const TASK_UPDATE_TOOL: &str = "orbit.task.update";

/// Why the call `operation` with `call` (as resolved by the registry) would be
/// refused as a backlog return, and the route that keeps the candidate;
/// `None` when it is not a backlog return or nothing holds it back.
pub(super) fn backlog_return_refusal(rt: &Run, operation: &str, call: &Value) -> Option<String> {
    if operation != TASK_UPDATE_TOOL
        || call.get("status").and_then(Value::as_str).map(str::trim) != Some("backlog")
    {
        return None;
    }
    let id = task_id_alias_str(call)?;
    // An unreadable target is the raise's and the approval's own check.
    let target = task::get_task(rt.stored(), id).ok()?;
    if !matches!(target.status, TaskStatus::Blocked | TaskStatus::Review) {
        return None;
    }
    let params = match task::write::task_update_params_from_input(call, Some(TaskStatus::Backlog)) {
        Ok(params) => params,
        Err(error) => return Some(error.to_string()),
    };
    let edits = match task::update::validate_and_normalize_task_field_edits(
        rt,
        id,
        &target,
        params,
        task::update::TaskFieldWriter::Operator,
    ) {
        Ok(edits) => edits,
        Err(error) => return Some(error.to_string()),
    };
    let preview = task::update::publication_preview(&target, &edits.params, &edits.crew_source);
    // A run held on a read-only forge observation is not a requeue source:
    // the update refuses it whatever it records, and its resume is the route.
    let held = crate::app::port::TaskJob(rt)
        .held_forge_observation_resume(&target)
        .ok()
        .flatten();
    let refusal = match (
        &held,
        task::authenticate_published_backlog_return(rt, &preview),
    ) {
        (Some(run_id), _) => format!(
            "run `{run_id}` is held because completion could not read the forge \
             (delivery_forge_observation_unavailable), and a backlog return cannot adopt a held \
             run's publication"
        ),
        (None, Ok(_)) => return None,
        (None, Err(OrbitError::InvalidInput(reason))) => reason,
        (None, Err(error)) => format!("its candidate cannot be checked: {error}"),
    };
    Some(match held {
        Some(run_id) => format!(
            "{refusal}. Propose `orbit.run` action `resume` with id `{run_id}` instead: it reads \
             the pull request again at its published head and readmits `{id}` on the same \
             candidate.{}",
            dependency_constraints(rt, &target)
        ),
        None => refusal,
    })
}

/// What the resume of `task`'s delivery still waits on: each dependency that
/// is not yet done, or an empty string when none holds it.
fn dependency_constraints(rt: &Run, task: &Task) -> String {
    let dependencies = task.dependencies();
    if dependencies.is_empty() {
        return String::new();
    }
    let Ok(statuses) = task::dependency_status_index(rt.stored(), [task]) else {
        return " Its dependencies could not be read, so the resume may still wait on them."
            .to_string();
    };
    let pending: Vec<String> = dependencies
        .iter()
        .filter_map(|dependency| {
            let id = dependency.to_string();
            match statuses.get(&id) {
                Some(status) if status.satisfies_dependency() => None,
                Some(status) => Some(format!("{id} ({status})")),
                None => Some(format!("{id} (unknown)")),
            }
        })
        .collect();
    if pending.is_empty() {
        " Every dependency is done; the readmission still needs each one delivered into the \
         base."
            .to_string()
    } else {
        format!(
            " The readmission waits for its dependencies to be done and delivered into the \
             base: {}.",
            pending.join(", ")
        )
    }
}

/// One sentence for each act of `acts` whose backlog return the task's
/// delivery now refuses. Empty while every act can still apply.
pub(super) fn refused_backlog_returns(rt: &Run, acts: &[DecisionAct]) -> Vec<String> {
    let registry = rt.host().tool_registry();
    acts.iter()
        .filter_map(|act| match act {
            DecisionAct::Orbit(act) => Some(act),
            _ => None,
        })
        .filter_map(|act| {
            let (operation, call) = registry
                .resolve_tool_call(&act.tool, act.input.clone())
                .ok()?;
            backlog_return_refusal(rt, &operation, &call)
                .map(|refusal| format!("`{}` can no longer apply: {refusal}", act.tool))
        })
        .collect()
}
