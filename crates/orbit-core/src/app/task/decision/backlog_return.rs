//! A backlog return an act proposes, judged against what the task's delivery
//! holds.
//!
//! `orbit.task.update` refuses to return a blocked or review task whose
//! delivery published a candidate it cannot authenticate, or whose run is held
//! on the forge: the move would strand the candidate. An act that proposes
//! that move can never apply, so the raise refuses it with the route that
//! keeps the candidate, and the approval reads the same judgment again, on
//! the task as it stands then, before any act is called.

use orbit_common::governance::task::task_id_alias_str;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{DecisionAct, Task, TaskStatus};
use serde_json::Value;

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskPublicationPort;
use crate::runtime::Run;

/// The one tool whose status write returns a task to the backlog.
const TASK_UPDATE_TOOL: &str = "orbit.task.update";

/// Why the call `operation` with `call` (as resolved by the registry) would be
/// refused as a backlog return, and the route that keeps the candidate;
/// `None` when it is not a backlog return or nothing holds it back.
///
/// The judgment reads the forge and the remote, so no task lock may be held
/// across it. It is observational: it never resolves a claim. A refusal is
/// the delivery's verdict; an error (a store or forge that could not be
/// read) is not a verdict and is returned as itself.
pub(super) fn backlog_return_refusal(
    rt: &Run,
    operation: &str,
    call: &Value,
) -> Result<Option<String>, OrbitError> {
    if operation != TASK_UPDATE_TOOL
        || call.get("status").and_then(Value::as_str).map(str::trim) != Some("backlog")
    {
        return Ok(None);
    }
    let Some(id) = task_id_alias_str(call) else {
        return Ok(None);
    };
    // A missing target is the raise's and the approval's own check.
    let target = match task::get_task(rt.stored(), id) {
        Ok(target) => target,
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !matches!(target.status, TaskStatus::Blocked | TaskStatus::Review) {
        return Ok(None);
    }
    let params = match task::write::task_update_params_from_input(call, Some(TaskStatus::Backlog)) {
        Ok(params) => params,
        Err(error) => return refusal_or_error(error),
    };
    let edits = match task::update::validate_and_normalize_task_field_edits(
        rt,
        id,
        &target,
        params,
        task::update::TaskFieldWriter::Operator,
    ) {
        Ok(edits) => edits,
        Err(error) => return refusal_or_error(error),
    };
    let preview = task::update::publication_preview(&target, &edits.params, &edits.crew_source);
    // A run held on a read-only forge observation is not a requeue source:
    // the update refuses it whatever it records, and its resume is the route.
    // It is read first, so a held run never authenticates a candidate.
    if let Some(run_id) = TaskJob(rt).held_forge_observation_resume(&target)? {
        return Ok(Some(format!(
            "run `{run_id}` is held because completion could not read the forge \
             (delivery_forge_observation_unavailable), and a backlog return cannot adopt a held \
             run's publication. Propose `orbit.run` action `resume` with id `{run_id}` instead: it \
             reads the pull request again at its published head and readmits `{id}` on the same \
             candidate.{}",
            dependency_constraints(rt, &target)
        )));
    }
    let history = task::get_task_history(rt.stored(), id)?;
    match task::authenticate_published_backlog_return_with(rt, &preview, Some(&history), true) {
        Ok(_) => Ok(None),
        Err(OrbitError::InvalidInput(reason)) => Ok(Some(reason)),
        Err(error) => Err(error),
    }
}

/// `error` as the delivery's verdict, or as itself when it is operational: a
/// store, I/O, process or forge failure that kept the judgment from being
/// read says nothing about the move, so it never reads as a superseded
/// request. Every other error is the refusal `orbit.task.update` would give.
fn refusal_or_error(error: OrbitError) -> Result<Option<String>, OrbitError> {
    if error.storage_layer().is_some()
        || error.is_lock_busy()
        || error.is_timeout()
        || error.private_vcs_failure().is_some()
        || matches!(error, OrbitError::Execution(_))
    {
        Err(error)
    } else {
        Ok(Some(error.to_string()))
    }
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
/// delivery now refuses. Empty while every act can still apply. Reads the
/// forge (see [`backlog_return_refusal`]), so it runs with no task lock held.
pub(super) fn refused_backlog_returns(
    rt: &Run,
    acts: &[DecisionAct],
) -> Result<Vec<String>, OrbitError> {
    let registry = rt.host().tool_registry();
    let mut refused = Vec::new();
    for act in acts {
        let DecisionAct::Orbit(act) = act else {
            continue;
        };
        let Ok((operation, call)) = registry.resolve_tool_call(&act.tool, act.input.clone()) else {
            continue;
        };
        if let Some(refusal) = backlog_return_refusal(rt, &operation, &call)? {
            refused.push(format!("`{}` can no longer apply: {refusal}", act.tool));
        }
    }
    Ok(refused)
}
