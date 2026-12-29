//! Entry points: the runtime-bound `file_ci_failure_tasks`, which records a
//! deferred outcome as a run incident, and `file_ci_failure_tasks_with_ops`,
//! which runs the filing phases in order.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use super::assess::{ClusterAssessments, assess_clusters};
use super::file_clusters::{dependency_fold, file_clusters};
use super::report::{current_failures_outcome, empty_clusters_outcome};
use super::snapshot::{SnapshotPreparation, prepare_snapshot, register_clusters};
use super::{FilingDeferral, FilingOutcome, OUTCOME_DEFERRED};
use crate::app::run::record_run_deferral;
use crate::app::task;
use crate::app::task::TaskAddParams;
use crate::runtime::Run;
use crate::unit::sweep_filing::ci_failure::branch_observation::{
    note_branch_retention, retain_branch_observations,
};
use crate::unit::sweep_filing::duplicate_task::DuplicateTaskLookup;

pub(crate) fn file_ci_failure_tasks(runtime: &Run, input: &Value) -> Result<Value, OrbitError> {
    let output = file_ci_failure_tasks_with_ops(runtime, input, runtime, |params| {
        task::add_task(runtime, params).map(|task| task.id)
    })?;
    if let Some(deferral) = output.deferral {
        let run_id = ["job_run_id", "run_id"]
            .into_iter()
            .find_map(|key| input.get(key).and_then(Value::as_str));
        let (message, details) = match deferral {
            FilingDeferral::CollectionIncomplete {
                retryable_errors,
                audit,
            } => (
                "ci_failure_sweep deferred because collection was incomplete due to retryable errors",
                json!({
                    "stage": "collection_or_investigation",
                    "retryable_errors": retryable_errors,
                    "audit": audit,
                }),
            ),
            FilingDeferral::RateLimited { rate_limit } => (
                "ci_failure_sweep deferred to GitHub's rate-limit reset",
                json!({"rate_limit": rate_limit}),
            ),
            FilingDeferral::RunEvidenceIncomplete {
                deferred_count,
                run_ids,
            } => (
                "ci_failure_sweep deferred current failures with incomplete evidence to a later sweep",
                json!({"deferred_count": deferred_count, "deferred_failure_run_ids": run_ids}),
            ),
        };
        record_run_deferral(runtime.stored(), run_id, OUTCOME_DEFERRED, message, details);
    }
    Ok(output.report)
}

fn file_ci_failure_tasks_with_ops<L, F>(
    runtime: &Run,
    input: &Value,
    lookup: &L,
    mut add_task: F,
) -> Result<FilingOutcome, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
    F: FnMut(TaskAddParams) -> Result<String, OrbitError>,
{
    let now = runtime
        .base()
        .ci_failure_time()
        .unwrap_or_else(chrono::Utc::now);
    let mut snapshot = match prepare_snapshot(runtime.stored(), input, lookup, &mut add_task, now)?
    {
        SnapshotPreparation::Finished(output) => return Ok(*output),
        SnapshotPreparation::Ready(snapshot) => *snapshot,
    };
    let clusters = register_clusters(&snapshot)?;

    // Retain before either return. One claimed owner or one bad receipt must
    // not drop landing repairs, and a later lookup failure must not lose the
    // observations already classified.
    let retention = retain_branch_observations(runtime.stored(), &snapshot.branch_observations);
    note_branch_retention(&mut snapshot.audit, &retention);

    if clusters.is_empty() {
        return empty_clusters_outcome(snapshot, retention);
    }

    let ClusterAssessments {
        owners,
        repair_assessments,
    } = assess_clusters(runtime, lookup, &clusters, &snapshot.audit)?;
    let fold = dependency_fold(&clusters, &owners, snapshot.max_tasks);
    let mut deferred_attribution = retention.deferred_attribution;
    let filed = file_clusters(
        runtime.stored(),
        &clusters,
        owners,
        &fold,
        &mut snapshot,
        &mut deferred_attribution,
        &mut add_task,
    )?;
    current_failures_outcome(
        snapshot,
        &clusters,
        &fold,
        filed,
        retention.attributed,
        deferred_attribution,
        repair_assessments,
    )
}
