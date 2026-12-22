//! Keep a reviewer's uncommitted repair when its run is stopped mid-review
//! [ORB-15314].
//!
//! A run cancelled or interrupted while a review gate's reviewer is working
//! leaves the reviewer's edits uncommitted in the run's worktree, where no
//! later run looks. [`preserve_interrupted_review`] commits them as one
//! reviewer-authored partial-repair commit on top of the candidate head —
//! the subject and trailers a timed-out review's preservation uses, plus the
//! step and attempt — and points [`interrupted_review_ref`] at it. The
//! candidate's branch, index and files are left as they were, so the
//! published branch and any pull request on it are unaffected.
//! [`carry_interrupted_review`] pushes that ref to `origin`, where a run on
//! any host can fetch it; the candidate head is the commit's parent.
//!
//! The run that resumes the candidate squash-merges the repair commit instead
//! of the head, after candidate recovery proves it is that run's
//! repair on that head.
//!
//! [`interrupted_review_ref`]: crate::executor::automation::vcs::candidate::interrupted_review_ref

use orbit_common::OrbitError;
use orbit_types::workflow::CommitEmails;
use serde_json::Value;
use std::path::Path;

use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::candidate::claim::push_candidate_ref;
use crate::executor::automation::vcs::candidate::{
    pin_interrupted_review, plain_interrupted_review_ref,
};
use crate::executor::automation::vcs::commit::partial_repair_message;
use crate::executor::automation::vcs::commit::{
    commit_snapshot_detached, commit_worktree_detached,
};
use crate::executor::automation::vcs::review::interruption::ReviewInFlight;
use crate::executor::automation::vcs::worktree::{
    commit_at, head_branch, pin_rescue_candidate, refuse_distinct_staged_candidate,
    rescue_candidate_ref, working_tree,
};

/// The pipeline-state key under which the host that stopped a run records
/// what [`preserve_interrupted_review`] kept: `run_id`, `step_id`, `attempt_id`,
/// `repair_ref` and `repair_commit` (null when nothing was kept), whether it
/// was `carried` to `origin`, and `carry_failure` or `failure` when not.
pub const INTERRUPTED_REVIEW_KEY: &str = "interrupted_review";

/// The pipeline-state key under which the host that stopped a run records
/// what [`preserve_rescue_candidate`] kept: `run_id`, `rescue_ref` and
/// `rescue_commit` (null when nothing was kept), `partial_commit` when
/// uncommitted changes were committed, and `failure` when keeping failed.
pub const RESCUE_CANDIDATE_KEY: &str = "rescue_candidate";

/// What [`preserve_interrupted_review`] kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreservedReviewRepair {
    /// The candidate-namespace ref that names the repair commit.
    pub repair_ref: String,
    /// The repair commit; `None` when the reviewer left nothing uncommitted.
    pub commit: Option<String>,
}

/// What [`preserve_rescue_candidate`] kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreservedRescueCandidate {
    /// The ref that names the kept candidate commit.
    pub rescue_ref: String,
    /// The kept commit: the partial commit when the worktree was dirty,
    /// otherwise the worktree's `HEAD`.
    pub commit: String,
    /// The commit of uncommitted changes, when the worktree was dirty.
    pub partial_commit: Option<String>,
}

/// Keep `workspace_path`'s candidate — its `HEAD` plus every uncommitted
/// change, as one detached commit when dirty — under
/// [`rescue_candidate_ref`] in the local repository, before the worktree
/// is torn down. The candidate's branch, index and files are left as they
/// were. The ref keeps the commit reachable after the run branch and
/// worktree are removed.
///
/// A path whose real index differs from both `HEAD` and that working-tree
/// commit cannot be kept in one snapshot. Preservation fails before any ref
/// is written, leaving both versions in the worktree. A clean tree, a change
/// that is only unstaged, and a staged change that matches the working tree
/// still keep the single documented commit (or `HEAD` when nothing differs).
pub fn preserve_rescue_candidate(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    run_id: &str,
    commit_emails: &CommitEmails,
) -> Result<PreservedRescueCandidate, OrbitError> {
    let rescue_ref = rescue_candidate_ref(run_id)?;
    let head = commit_at(process_env, workspace_path, "HEAD")?;
    // One snapshot serves both the staged-path check and the commit.
    let tree = working_tree(process_env, workspace_path)?;
    refuse_distinct_staged_candidate(process_env, workspace_path, &head, &tree)?;
    let message = format!(
        "rescue: candidate preserved when its worker stopped\n\nOrbit-Rescue-Run: {run_id}"
    );
    let partial_commit = commit_snapshot_detached(
        process_env,
        workspace_path,
        None,
        &message,
        &tree,
        commit_emails,
    )?;
    let commit = partial_commit.clone().unwrap_or(head);
    pin_rescue_candidate(process_env, workspace_path, run_id, &commit)?;
    Ok(PreservedRescueCandidate {
        rescue_ref,
        commit,
        partial_commit,
    })
}

/// The latest review gate in `pipeline` (a run's pipeline state) whose
/// admission applied and whose settlement has not run.
pub fn review_in_flight(pipeline: &Value) -> Option<ReviewInFlight> {
    ReviewInFlight::latest(pipeline)
}

/// Commit the reviewer's uncommitted edits in `workspace_path` as a partial
/// repair of `review`, detached from the candidate branch, and point
/// [`interrupted_review_ref`] at it in the local repository.
///
/// [`interrupted_review_ref`]: crate::executor::automation::vcs::candidate::interrupted_review_ref
pub fn preserve_interrupted_review(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    task_id: &str,
    commit_type: orbit_types::workflow::CommitType,
    run_id: &str,
    review: &ReviewInFlight,
    commit_emails: &CommitEmails,
) -> Result<PreservedReviewRepair, OrbitError> {
    let repair_ref = plain_interrupted_review_ref(task_id, run_id)?;
    let message = partial_repair_message(
        commit_type,
        task_id,
        run_id,
        &review.step_id,
        Some(&review.attempt_id),
    );
    let commit = commit_worktree_detached(
        process_env,
        workspace_path,
        review.reviewer_model.as_deref(),
        &message,
        commit_emails,
    )?;
    if let Some(commit) = &commit {
        pin_interrupted_review(process_env, workspace_path, task_id, run_id, commit)?;
    }
    Ok(PreservedReviewRepair { repair_ref, commit })
}

/// Push a kept repair commit to its ref on `origin`. The error is the
/// bounded push diagnostic.
pub fn carry_interrupted_review<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    preserved: &PreservedReviewRepair,
) -> Result<(), String> {
    let Some(commit) = &preserved.commit else {
        return Ok(());
    };
    let branch = head_branch(&host.run_settings().execution.delivery, workspace_path)
        .map_err(|error| error.to_string())?;
    push_candidate_ref(host, workspace_path, &branch, commit, &preserved.repair_ref)
}
