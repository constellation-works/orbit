//! The local ref that keeps an interrupted review's repair commit.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::operations::{CANDIDATE_REF_PREFIX, valid_candidate_ref};

/// The ref a stopped review's repair commit is kept under, for `task_id`'s
/// run `run_id`: beside the ref the run's failure hook carries its candidate
/// to, never the same one.
pub fn interrupted_review_ref(task_id: &str, run_id: &str) -> String {
    format!("{CANDIDATE_REF_PREFIX}{task_id}/{run_id}-review")
}

/// [`interrupted_review_ref`], refused when the names do not make a plain ref.
pub(in crate::executor::automation::vcs) fn plain_interrupted_review_ref(
    task_id: &str,
    run_id: &str,
) -> Result<String, OrbitError> {
    let repair_ref = interrupted_review_ref(task_id, run_id);
    if !valid_candidate_ref(&repair_ref) {
        return Err(OrbitError::InvalidInput(format!(
            "interrupted review: task '{task_id}' and run '{run_id}' do not name a plain ref"
        )));
    }
    Ok(repair_ref)
}

/// Point [`interrupted_review_ref`] at `commit` in the local repository.
pub(in crate::executor::automation::vcs) fn pin_interrupted_review(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    task_id: &str,
    run_id: &str,
    commit: &str,
) -> Result<(), OrbitError> {
    let repair_ref = plain_interrupted_review_ref(task_id, run_id)?;
    git_output(
        process_env,
        workspace_path,
        &["update-ref", &repair_ref, commit],
    )
    .map(|_| ())
}
