use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus, canonical_artifact_path};
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED,
    SourceRepairLink,
};
use serde_json::Value;

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskResidentPort, TaskRunReadPort, TaskUpdateParams};
use crate::runtime::Run;

/// Whether `params` may reach the seat check in
/// [`update_task_locked`](super::write::update_task_locked): a
/// mandate artifact upsert, or a tag or status write on a task that is or
/// becomes `resident`. A move to `review` or a terminal status never reaches
/// the seat check, so it takes no admission (a handoff settles under the
/// assignment's lock, which the keeper's scan waits on). A superset by design;
/// the locked check itself refuses a write this misjudged rather than waiting
/// on the boundary.
pub(crate) fn may_publish_live_mandate(
    params: &TaskUpdateParams,
    stored_task_is_resident: impl FnOnce() -> bool,
) -> bool {
    let mandate_upsert = params.upsert_artifacts.iter().any(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(RESIDENT_MANDATE_ARTIFACT)
    });
    if !mandate_upsert && params.tags.is_none() && params.status.is_none() {
        return false;
    }
    if params
        .status
        .is_some_and(|status| status == TaskStatus::Review || status.is_terminal())
    {
        return false;
    }
    match params.tags.as_ref() {
        Some(tags) => orbit_types::task::normalize_task_tags(tags.clone())
            .iter()
            .any(|tag| tag == RESIDENT_TAG),
        None => stored_task_is_resident(),
    }
}

/// Refuse a write that would leave `task` a live seated mandate while its
/// seat already has another. Runs under the seat admission boundary that
/// [`may_publish_live_mandate`] asks for; a mandate upsert is checked by its
/// new bytes, a tag or status write by the stored mandate. Shared by the
/// ordinary update and the guarded start, so neither can publish a second
/// live mandate the other would refuse.
pub(crate) fn ensure_seat_admitted(
    resident: &dyn TaskResidentPort,
    id: &str,
    task: &Task,
    params: &TaskUpdateParams,
) -> Result<(), OrbitError> {
    let resident_after_write = match params.tags.as_ref() {
        Some(tags) => orbit_types::task::normalize_task_tags(tags.clone())
            .iter()
            .any(|tag| tag == RESIDENT_TAG),
        None => task.tags.iter().any(|tag| tag == RESIDENT_TAG),
    };
    let status_after_write = params.status.unwrap_or(task.status);
    if !resident_after_write
        || status_after_write.is_terminal()
        || status_after_write == TaskStatus::Review
    {
        return Ok(());
    }
    if let Some(artifact) = params.upsert_artifacts.iter().rev().find(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(RESIDENT_MANDATE_ARTIFACT)
    }) {
        resident.ensure_seat_mandate_bytes_allowed(id, &artifact.content)
    } else if params.tags.is_some() || params.status.is_some() {
        resident.ensure_stored_seat_mandate_allowed(id)
    } else {
        Ok(())
    }
}

/// The refusal of a move to `done` of a human `crew`'s task by a caller that
/// is not an operator.
pub(in crate::app::task) fn human_crew_close_refusal(id: &str, crew: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "task {id} is assigned to human crew '{crew}': only an operator may move it to done"
    ))
}

/// Hold a forced status and a discarded candidate to an operator, whichever
/// entry point asks for them.
///
/// Each is judged by the caller its entry point resolved, not by what this
/// process's environment declares: a dashboard's operator session outranks the
/// shell its server was started from. An answered decision may discard too, and
/// Orbit may apply one it answered itself, so a discard needs its entry point's
/// authority and no more.
pub(super) fn refuse_operator_only_write(
    id: &str,
    unproven_force: bool,
    unproven_discard: bool,
) -> Result<(), OrbitError> {
    let act = if unproven_force {
        "force a status change on"
    } else if unproven_discard {
        "discard the preserved candidate of"
    } else {
        return Ok(());
    };
    Err(OrbitError::CapabilityDenied(format!(
        "only an operator can {act} task {id}, so nothing was written. Run `orbit task update` \
         from the operator's own terminal without naming an agent or a model, set \
         `ORBIT_OPERATOR=1` to act as the operator, or use a dashboard started with \
         `orbit web serve --operator`. An agent asks the operator and does not set the override"
    )))
}

/// Whether `owner` is the live source-repair run this task's history
/// links to it [ORB-21019].
///
/// Read under the task's write lock from the run store and the system
/// `source_repair_linked` history entry; request input and actor labels
/// contribute nothing. A run that is terminal, carries no source-repair
/// admission for this task, or was never linked by the system is not one.
pub(super) fn live_source_repair_owned_by(
    rt: &Run,
    task: &Task,
    owner: &str,
) -> Result<bool, OrbitError> {
    let Some(run) = TaskJob(rt).stored_job_run(owner)? else {
        return Ok(false);
    };
    if run.state.is_terminal() {
        return Ok(false);
    }
    let Some(admission) = run
        .input
        .as_ref()
        .and_then(|input| input.get(SOURCE_REPAIR_KEY))
    else {
        return Ok(false);
    };
    let Some(request_key) = admission.get("request_key").and_then(Value::as_str) else {
        return Ok(false);
    };
    if admission["binding"]["task_id"].as_str() != Some(task.id.as_str()) {
        return Ok(false);
    }
    Ok(task::get_task_history(rt.stored(), &task.id)?
        .iter()
        .any(|entry| {
            entry.event == SOURCE_REPAIR_LINKED
                && entry.by == SYSTEM_ACTOR_LABEL
                && SourceRepairLink::from_history_entry(entry)
                    .is_ok_and(|link| link.run_id == owner && link.request_key == request_key)
        }))
}
