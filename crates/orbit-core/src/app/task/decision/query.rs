//! Read a task's effective decisions from one bundle snapshot.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionRequest, Task, TaskComment, TaskHistoryEntry, TaskStatus,
};

use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::TaskResidentPort;

/// Where a decision read takes artifact manifests from: the manifest it has
/// already loaded, if any, and whether it observes those artifacts.
#[derive(Clone, Copy)]
struct ArtifactReads<'a> {
    manifest: Option<&'a [ArtifactManifestFileV2]>,
    observational: bool,
}

/// Read effective human-decision requests, rechecking the current task,
/// block episode and pilot admission hold without changing task records.
pub fn get_task_decision_requests(
    rt: &OrbitRuntime,
    id: &str,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    // Owner-routed reads retain their authority and transport contract.
    if rt.stored().task().held_by_owner() {
        let task = task::get_task(rt, id)?;
        let history = task::get_task_history(rt, id)?;
        let comments = task::get_task_comments(rt, id)?;
        return task_decision_requests_in(rt, &task, &history, &comments, chrono::Utc::now());
    }
    let stamps = task::task_bundle_stamps(rt, &[id.to_string()]);
    let (requests, observed_at) = get_task_decision_requests_for_scan(rt, id)?;
    if !requests.is_empty() || stamps.contains_key(id) {
        super::listing::record_decision_snapshots(
            rt,
            &[orbit_store::contract::TaskDecisionSnapshot {
                task_id: id.to_string(),
                // An unstampable observation can still index the owner;
                // an empty stamp never matches a real bundle proof.
                stamp: stamps.get(id).cloned().unwrap_or_default(),
                projection_key: super::listing::decision_projection_key(rt),
                observed_at,
                requests: requests.clone(),
                history: requests
                    .iter()
                    .map(orbit_types::task::DecisionHistoryProjection::of)
                    .collect(),
            }],
        );
    }
    Ok(requests)
}

/// One lightweight bundle read supplies the current task, history and
/// comments together. Worker reads stay on the owner's existing route.
pub(crate) fn get_task_decision_requests_for_scan(
    rt: &OrbitRuntime,
    id: &str,
) -> Result<(Vec<DecisionRequest>, chrono::DateTime<chrono::Utc>), OrbitError> {
    if rt.stored().task().held_by_owner() {
        return Ok((get_task_decision_requests(rt, id)?, chrono::Utc::now()));
    }
    // Keep the row and its immutable payload checks in one task read
    // section, so an ordinary bundle rewrite cannot interleave them.
    // Bypass the listed-row cache: decision scans reuse cross-process
    // proofs and assert exact bundle reads, while readiness shares the
    // in-process cache across requests.
    task::in_task_read_section(rt, || {
        let row = rt
            .stores()
            .tasks()
            .get_task_row_uncached(id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, id.to_string()))?;
        // A lightweight row deliberately defers payload validation. Decisions
        // historically warn for any corrupt blob, including unrelated evidence,
        // so authenticate its manifest entries without reopening the bundle.
        for file in &row.artifacts {
            rt.stores()
                .task_artifacts()
                .read_manifest_artifact(id, file)?;
        }
        let observed_at = chrono::Utc::now();
        let requests = task_decision_requests_with_audit(
            rt,
            &row.task,
            &row.history,
            &row.comments,
            observed_at,
            ArtifactReads {
                manifest: Some(&row.artifacts),
                observational: false,
            },
            &|receipt| {
                crate::app::task::pilot::task_pilot_audit_with_reader(rt, id, receipt, &|path| {
                    match row.artifacts.iter().find(|file| file.path == path) {
                        Some(file) => rt
                            .stores()
                            .task_artifacts()
                            .read_manifest_artifact(id, file)
                            .map(Some),
                        None => Ok(None),
                    }
                })
            },
        )?;
        Ok((requests, observed_at))
    })
}

/// Effective decision requests over records a read-only aggregate already loaded.
/// `task` must include its requirements: revision-bound requests cannot be
/// checked against bodyless task-index metadata.
pub(crate) fn task_decision_requests_in(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    task_decision_requests_with_audit(
        rt,
        task,
        history,
        comments,
        now,
        ArtifactReads {
            manifest: None,
            observational: false,
        },
        &|receipt| crate::app::task::pilot::task_pilot_audit(rt, &task.id, receipt),
    )
}

/// Observational [`task_decision_requests_in`]: resolves any
/// artifact-backed pilot receipt and block-triage candidate/review reads
/// from the already-loaded records and settled bundles without entering
/// the task-commit boundary.
pub(crate) fn observe_task_decision_requests_in(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    artifacts: &[ArtifactManifestFileV2],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    task_decision_requests_with_audit(
        rt,
        task,
        history,
        comments,
        now,
        ArtifactReads {
            manifest: Some(artifacts),
            observational: true,
        },
        &|receipt| crate::app::task::pilot::observe_task_pilot_audit(rt, &task.id, receipt),
    )
}

fn task_decision_requests_with_audit(
    rt: &OrbitRuntime,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
    reads: ArtifactReads<'_>,
    audit: &dyn Fn(orbit_types::task::CommentReceipt<'_>) -> Result<serde_json::Value, OrbitError>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    let ArtifactReads {
        manifest,
        observational,
    } = reads;
    let pilot_operation = if task.status == TaskStatus::Backlog
        && crate::app::task::pilot::pilot_admission_hold_with_audit(
            rt,
            task,
            comments,
            &|| Ok(history.to_vec()),
            audit,
        )?
        .is_some()
    {
        crate::app::task::pilot::latest_pilot_operation_id(comments)
    } else {
        None
    };
    let mut requests =
        orbit_types::task::decision_requests_from_history(task, history, pilot_operation, now);
    super::raise::refresh_plugin_decision_states(rt, &mut requests)?;
    crate::app::port::TaskResident(rt).refresh_consensus_call_states(&mut requests)?;
    super::handoff_landing::add_handoff_landing_answers_with(
        rt,
        task,
        &mut requests,
        manifest,
        observational,
    )?;
    super::candidate_disposition::add_candidate_disposition_answers_with(
        rt,
        task,
        history,
        comments,
        manifest,
        &mut requests,
        observational,
    )?;
    Ok(requests)
}
