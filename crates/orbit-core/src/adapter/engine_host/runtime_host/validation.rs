//! Validation evidence and the bounded cache of validated trees.

use orbit_common::OrbitError;

use crate::app::review::flaky::record_frictions;
use crate::app::run::{current_claimed_leaf, ensure_run_not_terminal};
use crate::app::task;
use crate::app::task::TaskUpdateParams;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// Runs whose last validated tree one process keeps [ORB-16784].
const MAX_VALIDATED_TREE_RUNS: usize = 256;

pub(super) fn attach_claim_validation_log(
    runtime: &Run,
    path: &str,
    content: Vec<u8>,
) -> Result<(), OrbitError> {
    let leaf = current_claimed_leaf(runtime)?;
    orbit_types::task::validate_relative_artifact_path(path)?;
    // The same preloaded payload the spoke connector sends: bytes are read
    // on the executor and cross the coordination seam path-free, so the
    // evidence the owner later re-reads by digest lives in the owner's
    // store rather than on the executor's disk.
    runtime
        .route_worker_tool(
            "orbit.task.artifact.put",
            serde_json::json!({
                "id": leaf.claim.task_id,
                "artifacts": [{
                    "path": path,
                    "content": content,
                    "media_type": orbit_types::task::media_type_for_artifact_path(path),
                }],
            }),
            Default::default(),
        )
        .map(|_| ())
}

pub(super) fn attach_task_validation_log(
    runtime: &Run,
    task_id: &str,
    run_id: &str,
    path: &str,
    content: Vec<u8>,
) -> Result<(), OrbitError> {
    orbit_types::task::validate_relative_artifact_path(path)?;
    let task = task::get_task(runtime.stored(), task_id)?;
    if task.job_run_id.as_deref() != Some(run_id) {
        return Err(OrbitError::PolicyDenied(format!(
            "run '{run_id}' does not own task '{task_id}'; it cannot attach validation evidence"
        )));
    }
    task::update_task_as_system(
        runtime,
        task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![orbit_types::task::TaskArtifact {
                path: path.to_string(),
                content,
                media_type: "application/json".to_string(),
                created_by: None,
            }],
            ..Default::default()
        },
        Some(run_id.to_string()),
    )
    .map(|_| ())
}

pub(super) fn record_flaky_validation(
    runtime: &Run,
    task_id: &str,
    record: &orbit_types::workflow::FlakyValidation,
    bound_run_id: Option<&str>,
) -> Result<(), OrbitError> {
    if let Some(run_id) = bound_run_id {
        ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
    }
    record_frictions(runtime.host(), task_id, record)?;
    super::task_automation::apply_task_automation_update(
        runtime,
        task_id,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![
                orbit_types::task::TaskHistoryEntry::new(
                    chrono::Utc::now(),
                    "system",
                    orbit_types::workflow::FLAKY_VALIDATION_EVENT,
                )
                .with_note(Some(record.text()))
                .with_decision(Some(
                    orbit_types::task::TaskDecision::FlakyValidation(record.clone()),
                )),
            ],
            ..Default::default()
        },
        bound_run_id,
    )
}

pub(super) fn record_validated_tree(
    runtime: &Host,
    tree: &orbit_engine::ValidatedTree,
) -> Result<(), OrbitError> {
    // A claimed leaf's validation is its owner's evidence, not this host's.
    if runtime.base().role().is_worker() {
        return Ok(());
    }
    let mut trees = runtime
        .validated_trees()
        .lock()
        .map_err(|_| OrbitError::Execution("validated tree record is poisoned".into()))?;
    trees.insert(tree.run_id.clone(), tree.clone());
    // A long-lived host serves many runs; run IDs sort by start time.
    while trees.len() > MAX_VALIDATED_TREE_RUNS {
        trees.pop_first();
    }
    Ok(())
}

pub(super) fn validated_tree(
    runtime: &Host,
    run_id: &str,
) -> Result<Option<orbit_engine::ValidatedTree>, OrbitError> {
    if runtime.base().role().is_worker() {
        return Ok(None);
    }
    Ok(runtime
        .validated_trees()
        .lock()
        .map_err(|_| OrbitError::Execution("validated tree record is poisoned".into()))?
        .get(run_id)
        .cloned())
}

pub(super) fn admit_owed_criteria(
    runtime: &Stored,
    task_id: &str,
    run_id: &str,
    owed: &[orbit_types::workflow::OwedCriterion],
) -> Result<(), OrbitError> {
    task::admit_owed_criteria(runtime, task_id, run_id, owed)
}

pub(super) fn outstanding_owed_criteria(
    runtime: &Stored,
    task_id: &str,
    run_id: Option<&str>,
) -> Result<Vec<usize>, OrbitError> {
    task::outstanding_owed_criteria(runtime, task_id, run_id)
}
