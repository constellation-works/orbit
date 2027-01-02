//! The typed fact that a leaf's `worktree_setup` refused its own input before
//! it admitted the task, read from the run that recorded it.

use chrono::{DateTime, Utc};
use orbit_store::V2AuditEventFilter;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{JobRun, StepFailureCode};
use serde::Deserialize;

use super::load_failure::leaf_task_ids;
use crate::app::run::read_run_state;
use crate::app::task::{get_dependency_history, get_dependency_task};
use crate::runtime::Stored;
use crate::unit::admission::PassError;

const FINISHED_STEP_EVENT_TYPE: &str = "step.finished";

const FINISHED_STEP_BODY_KIND: &str = "step_finished";

/// How many dispatches separate a leaf from the run that sets up the
/// worktree: wrapper, gate, delivery. The bound also ends a cyclic record.
const MAX_DISPATCH_DEPTH: usize = 2;

/// One setup that failed before it admitted its tasks.
pub(super) struct PreAdmissionSetupFailure {
    pub(super) task_ids: Vec<String>,
    /// The task whose record could not be read, where that is the cause.
    pub(super) unreadable_task_id: Option<String>,
    pub(super) error: String,
    /// When the delivery run recorded the setup failure's `step.finished`.
    pub(super) failed_at: DateTime<Utc>,
}

/// The `step.finished` fields that carry the fact.
#[derive(Deserialize)]
struct FinishedStep {
    error_message: Option<String>,
    error_diagnostic: Option<SetupDiagnostic>,
}

#[derive(Deserialize)]
struct SetupDiagnostic {
    code: Option<StepFailureCode>,
    unreadable_task_id: Option<String>,
}

/// The setups under `leaf` that failed before admission.
///
/// The setup runs in the delivery run, two dispatches below the leaf, and only
/// that run records the typed code, so this follows `child_dispatches` down.
/// The code is read from the step's diagnostic, which the host writes from its
/// typed error and no agent can declare. The newest finished step decides: a
/// run that went on after setup ended on another step.
pub(super) fn pre_admission_setup_failures(
    runtime: &Stored,
    action: &str,
    leaf: &JobRun,
) -> Result<Vec<PreAdmissionSetupFailure>, PassError> {
    let mut failures = Vec::new();
    let mut runs = vec![leaf.run_id.to_string()];
    for depth in 0..=MAX_DISPATCH_DEPTH {
        let mut children = Vec::new();
        for run_id in &runs {
            if let Some(failure) = setup_failure_of(runtime, action, run_id)? {
                failures.push(failure);
            } else if depth < MAX_DISPATCH_DEPTH {
                let state = read_run_state(runtime, run_id).map_err(|error| {
                    PassError::store(action, "read leaf lineage for setup hold", error)
                })?;
                children.extend(
                    state
                        .into_iter()
                        .flat_map(|state| state.child_dispatches)
                        .map(|dispatch| dispatch.child_run_id.to_string()),
                );
            }
        }
        runs = children;
    }
    Ok(failures)
}

fn setup_failure_of(
    runtime: &Stored,
    action: &str,
    run_id: &str,
) -> Result<Option<PreAdmissionSetupFailure>, PassError> {
    let rows = crate::runtime::list_v2_audit_events(
        runtime,
        V2AuditEventFilter {
            run_id: Some(run_id.to_string()),
            source: Some("v2_envelope".to_string()),
            event_type: Some(FINISHED_STEP_EVENT_TYPE.to_string()),
            body_kinds: vec![FINISHED_STEP_BODY_KIND.to_string()],
            limit: Some(1),
            ..Default::default()
        },
    )
    .map_err(|error| PassError::store(action, "read leaf audit for setup hold", error))?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let Some((message, diagnostic)) = serde_json::from_str::<FinishedStep>(&row.payload_json)
        .ok()
        .and_then(|step| Some((step.error_message, step.error_diagnostic?)))
        .filter(|(_, diagnostic)| {
            diagnostic.code == Some(StepFailureCode::PreAdmissionSetupFailed)
        })
    else {
        return Ok(None);
    };
    let Some(run) = runtime
        .stores()
        .jobs()
        .get_job_run(run_id)
        .map_err(|error| PassError::store(action, "read setup run for setup hold", error))?
    else {
        return Ok(None);
    };
    Ok(Some(PreAdmissionSetupFailure {
        task_ids: leaf_task_ids(&run),
        unreadable_task_id: diagnostic.unreadable_task_id,
        error: message.unwrap_or_else(|| format!("run {run_id} failed at worktree setup")),
        failed_at: row.ts,
    }))
}

/// Whether `worktree_setup` could read `id` now, asked the way setup asks:
/// the whole record, and the history of an archived task.
pub(super) fn dependency_is_readable(runtime: &Stored, id: &str) -> bool {
    match get_dependency_task(runtime, id) {
        Ok(Some(task)) if task.status == TaskStatus::Archived => {
            get_dependency_history(runtime, id).is_ok()
        }
        Ok(_) => true,
        Err(_) => false,
    }
}
