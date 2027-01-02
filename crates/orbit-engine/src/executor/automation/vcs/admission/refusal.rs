//! Which setup failures before admission are decided by the run's own input.
//!
//! A failure counts only when the run input, the task record or a task bundle
//! decides it, because then the same start fails the same way until one of
//! them changes. A fetch, a lock, the origin, the landing checkout, existing
//! refs and worktrees, and admission's own refusals depend on state that can
//! change without either, so they stay as raised and the drain retries them.

use orbit_common::{NotFoundKind, OrbitError, PreAdmissionSetupFailure, RemoteToolCode};
use orbit_types::task::TaskStatus;
use serde_json::Value;

use crate::context::RunLifecycle;
use crate::executor::automation::vcs::worktree::WorktreeIdentity;

/// Mark `error` as a refusal of the run's input.
pub(super) fn input_refused(error: OrbitError) -> OrbitError {
    marked(error, None)
}

/// Mark a dependency lookup that answered "no such task" with the dependency
/// it asked for. Any other lookup failure is returned as raised: an owner that
/// could not be asked may answer the next run.
pub(super) fn dependency_lookup_failed(dependency_id: &str, error: OrbitError) -> OrbitError {
    match error {
        OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }
        | OrbitError::RemoteTool {
            code: RemoteToolCode::NotFound,
            ..
        } => marked(error, Some(dependency_id.to_string())),
        other => other,
    }
}

/// Settle the type of a failure met before the run admitted a task.
///
/// A corrupt bundle is marked here, whichever read met it. A run whose task an
/// earlier run already admitted keeps ordinary failure handling, so its failure
/// carries no mark.
pub(super) fn pre_admission_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    error: OrbitError,
) -> OrbitError {
    let marked = match error {
        OrbitError::TaskBundleCorrupt { ref task_id, .. } => {
            let unreadable = task_id.clone();
            marked(error, Some(unreadable))
        }
        other => other,
    };
    match marked {
        OrbitError::PreAdmissionSetupFailed(failure) if admitted_earlier(host, input) => {
            failure.error
        }
        other => other,
    }
}

fn marked(error: OrbitError, unreadable_task_id: Option<String>) -> OrbitError {
    OrbitError::PreAdmissionSetupFailed(Box::new(PreAdmissionSetupFailure {
        error,
        unreadable_task_id,
    }))
}

/// Whether an earlier run left a task of this one in progress. A task that
/// cannot be read says nothing.
fn admitted_earlier<H: RunLifecycle + ?Sized>(host: &H, input: &Value) -> bool {
    WorktreeIdentity::from_input(input, None).is_ok_and(|identity| {
        identity.task_ids.iter().any(|task_id| {
            host.get_task(task_id)
                .is_ok_and(|task| task.status == TaskStatus::InProgress)
        })
    })
}
