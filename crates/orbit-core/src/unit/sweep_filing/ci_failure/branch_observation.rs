//! Per-observation retention for task-branch CI failures.
//!
//! One owner being under an execution claim, or one write failing, must not
//! abort filing of the rest of the snapshot. A protecting claim queues the
//! receipt and reports it as deferred; settlement writes the artifact. The
//! store makes that decision against the current claim inside its boundary.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_store::contract::{BranchObservationOutcome, DeferredBranchObservation};
use orbit_types::workflow::CiFailureRow;
use serde_json::{Value, json};

use crate::app::task;
use crate::runtime::Stored;
use crate::unit::sweep_filing::bounded_error;

/// What one retention pass did. `observation_errors` are recorded and do not
/// fail the sweep; `deferred_attribution` is only the receipts that were queued.
pub(super) struct BranchRetention {
    pub attributed: Vec<Value>,
    pub deferred_attribution: Vec<Value>,
    pub observation_errors: Vec<Value>,
}

pub(super) fn note_branch_retention(audit: &mut Value, retention: &BranchRetention) {
    let Some(object) = audit.as_object_mut() else {
        return;
    };
    object.insert(
        "deferred_attribution".to_string(),
        json!(&retention.deferred_attribution),
    );
    object.insert(
        "branch_observation_errors".to_string(),
        json!(&retention.observation_errors),
    );
}

/// Retain each observation on its own. Never returns an error for one item.
pub(super) fn retain_branch_observations(
    runtime: &Stored,
    observations: &[(String, CiFailureRow)],
) -> BranchRetention {
    let mut attributed = Vec::new();
    let mut deferred_attribution = Vec::new();
    let mut observation_errors = Vec::new();
    if observations.is_empty() {
        return BranchRetention {
            attributed,
            deferred_attribution,
            observation_errors,
        };
    }
    for (owner, failure) in observations {
        let Some(content) = observation_content(failure) else {
            observation_errors.push(observation_error(
                owner,
                failure,
                "branch observation could not be encoded",
            ));
            continue;
        };
        let path = format!(
            "ci-branch-observations/{}.json",
            sha256_hex(content.as_bytes())
        );
        match task::get_task_artifact(runtime, owner, &path) {
            Ok(Some(_)) => {
                attributed.push(attributed_entry(owner, failure, &path));
                continue;
            }
            Ok(None) => {}
            Err(error) => {
                observation_errors.push(observation_error(owner, failure, &error.to_string()));
                continue;
            }
        }
        match retain_owner_receipt(runtime, owner, Some(failure), path.clone(), content, None) {
            Ok(BranchObservationOutcome::Retained) => {
                attributed.push(attributed_entry(owner, failure, &path));
            }
            Ok(BranchObservationOutcome::Deferred { .. }) => {
                deferred_attribution.push(claimed_entry(owner, failure, &path));
            }
            Err(error) => {
                observation_errors.push(observation_error(owner, failure, &error.to_string()));
            }
        }
    }
    BranchRetention {
        attributed,
        deferred_attribution,
        observation_errors,
    }
}

/// Retain one receipt for a failing `run` on `owner`, or queue it for settlement
/// when a claim protects the owner. The store decides under the claim boundary,
/// so an unscoped write can neither race a new claim nor pass the fence.
pub(super) fn retain_owner_receipt(
    runtime: &Stored,
    owner: &str,
    run: Option<&CiFailureRow>,
    artifact_path: String,
    content: String,
    comment: Option<String>,
) -> Result<BranchObservationOutcome, OrbitError> {
    task::record_deferred_branch_observation(
        runtime,
        &DeferredBranchObservation {
            schema_version: 1,
            task_id: owner.to_string(),
            run_id: run.map_or(Value::Null, |row| row.run.run_id.to_json()),
            job_id: run.map_or(Value::Null, |row| row.job_id.to_json()),
            artifact_path,
            content,
            claiming_run_id: None,
            comment,
            applied: false,
        },
    )
}

/// The `deferred_attribution` entry for a receipt a claim is holding.
pub(super) fn claimed_entry(owner: &str, run: &CiFailureRow, path: &str) -> Value {
    json!({
        "task_id": owner,
        "run_id": run.run.run_id.to_json(),
        "artifact": path,
        "reason": "claimed",
    })
}

fn observation_content(failure: &CiFailureRow) -> Option<String> {
    if let Some(row) = &failure.receipt_json {
        return Some(format!(
            r#"{{"schema_version":1,"kind":"task_branch_ci_failure","failure":{row}}}"#
        ));
    }
    serde_json::to_string(&json!({
        "schema_version": 1,
        "kind": "task_branch_ci_failure",
        "failure": failure,
    }))
    .ok()
}

fn attributed_entry(owner: &str, failure: &CiFailureRow, path: &str) -> Value {
    json!({
        "task_id": owner,
        "run_id": failure.run.run_id,
        "job_id": failure.job_id,
        "artifact": path,
    })
}

fn observation_error(owner: &str, failure: &CiFailureRow, message: &str) -> Value {
    json!({
        "task_id": owner,
        "run_id": failure.run.run_id.to_json(),
        "job_id": failure.job_id.to_json(),
        "message": bounded_error(message),
    })
}
