//! Committing a recovery's working-tree repair on the host.
//!
//! The recovery sandbox mounts the worktree's Git metadata read-only, so a
//! recovery agent can repair files but never commit them. When the recovered
//! retry or final resume follows a committed candidate, Orbit commits the
//! repair as the new head before validation reruns. The repair passes the same
//! path checks owner footprint
//! widening applies; a repair that fails one is refused before the index is
//! touched.

use orbit_common::OrbitError;
use orbit_common::fs::selector::claim_new_path_is_safe;
use orbit_types::workflow::CommitEmails;
use std::path::Path;

use super::author::recovery_author;
use super::git_ops::{
    Index, ensure_named_branch, ensure_no_unmerged_changes, staged_changed_files,
};
use super::message::recovery_commit_message;
use super::scope::{NewPathPolicy, irregular_candidate_paths, task_candidate_paths};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{IndexWriter, git_output};

/// The recovered step and what the run already decided about its candidate.
pub(crate) struct RecoveryCommitRequest<'a> {
    pub(crate) workspace_path: &'a Path,
    pub(crate) run_id: &'a str,
    pub(crate) failed_step_id: &'a str,
    pub(crate) recovery_activity: &'a str,
    /// Exact paths explained by an admitted CI repair, if applicable.
    pub(crate) repair_paths: Option<&'a [String]>,
    pub(crate) task_ids: &'a [String],
    /// The commit type of the tasks the repair belongs to.
    pub(crate) commit_type: orbit_types::workflow::CommitType,
    /// The recovery activity's resolved crew model, which authors the repair
    /// commit [ORB-16768]. `None` keeps the historical role identity.
    pub(crate) recovery_model: Option<String>,
    /// Workspace-configured commit email overrides.
    pub(crate) commit_emails: &'a CommitEmails,
    /// The commit step skipped a clean, no-diff-expected candidate: this run
    /// has no route that delivers a change.
    pub(crate) no_diff_route: bool,
    /// Heads a before-PR review attempt was admitted on or settled.
    pub(crate) reviewed_heads: &'a [String],
}

/// What the host did with the repair.
#[derive(Debug)]
pub(crate) enum RecoveryCommit {
    /// Recovery left nothing to commit.
    Clean,
    /// The repair is the new candidate head.
    Committed {
        commit_sha: String,
        paths: Vec<String>,
    },
}

/// Why a repair was not committed. Every refusal but `Uncommittable` is
/// decided before anything is staged. The message leads with
/// `recovery_commit_refused:<code>:`, which operators and tests match on.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RecoveryCommitRefusal {
    /// Git or `.orbit` metadata, an environment file, or a malformed path.
    #[error(
        "recovery_commit_refused:protected_path: the repair changes protected paths {0:?}; a \
         recovery may not change Git or `.orbit` metadata or environment files. Orbit \
         committed nothing and left the repair in the worktree"
    )]
    ProtectedPath(Vec<String>),
    /// A symlink or gitlink: footprint widening accepts only regular files.
    #[error(
        "recovery_commit_refused:outside_footprint: the repair leaves non-regular files {0:?}; \
         the task footprint widens only over regular files, never a symlink or gitlink. Orbit \
         committed nothing and left the repair in the worktree"
    )]
    OutsideFootprint(Vec<String>),
    /// CI repair changed a path absent from its evidence record.
    #[error(
        "recovery_commit_refused:unexplained_paths: the CI repair has unexplained paths {0:?}. \
         Orbit committed nothing and left the repair in the worktree"
    )]
    UnexplainedPaths(Vec<String>),
    /// The run committed to delivering no change.
    #[error(
        "recovery_commit_refused:no_diff_route: the commit step skipped this no-diff-expected \
         candidate, so the run has no route that delivers the repair. Orbit committed nothing \
         and left the repair in the worktree"
    )]
    NoDiffRoute,
    /// The candidate is the head a before-PR review was admitted on or
    /// settled; a repair commit would bypass that review.
    #[error(
        "recovery_commit_refused:reviewed_candidate: candidate {0} is under before-PR review; \
         a repair commit would bypass that review. Orbit committed nothing and left the repair \
         in the worktree"
    )]
    ReviewedCandidate(String),
    /// The worktree could not be inspected or committed.
    #[error(
        "recovery_commit_refused:uncommittable: {0}. Orbit stopped recovery; inspect the \
         retained worktree and HEAD"
    )]
    Uncommittable(String),
}

impl RecoveryCommitRefusal {
    /// The stable reason code.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::ProtectedPath(_) => "protected_path",
            Self::OutsideFootprint(_) => "outside_footprint",
            Self::UnexplainedPaths(_) => "unexplained_paths",
            Self::NoDiffRoute => "no_diff_route",
            Self::ReviewedCandidate(_) => "reviewed_candidate",
            Self::Uncommittable(_) => "uncommittable",
        }
    }
}

/// The one boundary translation of a refusal into the crate's error type.
impl From<RecoveryCommitRefusal> for OrbitError {
    fn from(refusal: RecoveryCommitRefusal) -> Self {
        Self::Execution(refusal.to_string())
    }
}

/// Commit what recovery left in the worktree as a new candidate head with
/// recovery provenance, or refuse it before any Git mutation.
pub(crate) fn commit_recovery_repair(
    process_env: &dyn VcsEnvironment,
    request: &RecoveryCommitRequest<'_>,
) -> Result<RecoveryCommit, RecoveryCommitRefusal> {
    commit_recovery_repair_with_writer(None, process_env, request)
}

/// A replay within `git_commit` retains the action's index writer.
pub(in crate::executor::automation::vcs) fn commit_recovery_repair_with_writer(
    writer: Option<&dyn IndexWriter>,
    process_env: &dyn VcsEnvironment,
    request: &RecoveryCommitRequest<'_>,
) -> Result<RecoveryCommit, RecoveryCommitRefusal> {
    let uncommittable =
        |error: orbit_common::OrbitError| RecoveryCommitRefusal::Uncommittable(error.to_string());
    let workspace_path = request.workspace_path.canonicalize().map_err(|error| {
        RecoveryCommitRefusal::Uncommittable(format!(
            "workspace '{}' is not readable: {error}",
            request.workspace_path.display()
        ))
    })?;
    let paths = task_candidate_paths(process_env, &workspace_path, NewPathPolicy::Recovery)
        .map_err(uncommittable)?
        .into_iter()
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Ok(RecoveryCommit::Clean);
    }
    if request.no_diff_route {
        return Err(RecoveryCommitRefusal::NoDiffRoute);
    }
    let head = git_output(
        process_env,
        &workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
    .map_err(uncommittable)?;
    if request.reviewed_heads.contains(&head) {
        return Err(RecoveryCommitRefusal::ReviewedCandidate(head));
    }
    let protected = paths
        .iter()
        .filter(|path| !claim_new_path_is_safe(path))
        .cloned()
        .collect::<Vec<_>>();
    if !protected.is_empty() {
        return Err(RecoveryCommitRefusal::ProtectedPath(protected));
    }
    let irregular = irregular_candidate_paths(&workspace_path, &paths);
    if !irregular.is_empty() {
        return Err(RecoveryCommitRefusal::OutsideFootprint(irregular));
    }
    if let Some(explained) = request.repair_paths {
        let unexplained = paths
            .iter()
            .filter(|path| !explained.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        if !unexplained.is_empty() || explained.iter().any(|path| !paths.contains(path)) {
            return Err(RecoveryCommitRefusal::UnexplainedPaths(paths));
        }
    }
    ensure_named_branch(process_env, &workspace_path).map_err(uncommittable)?;
    ensure_no_unmerged_changes(process_env, &workspace_path).map_err(uncommittable)?;

    let index = Index::new(writer, process_env, &workspace_path, request.commit_emails);
    index.stage_paths(&paths).map_err(uncommittable)?;
    let staged = staged_changed_files(process_env, &workspace_path).map_err(uncommittable)?;
    if staged.is_empty() {
        return Ok(RecoveryCommit::Clean);
    }
    index
        .commit_as(
            &message(request),
            &recovery_author(request.recovery_model.as_deref(), request.commit_emails),
            None,
        )
        .map_err(uncommittable)?;
    let commit_sha = git_output(
        process_env,
        &workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
    .map_err(uncommittable)?;
    Ok(RecoveryCommit::Committed {
        commit_sha,
        // The pre-stage inventory has rename detection disabled, retaining
        // both endpoints for scope evidence and task-context reconciliation.
        paths,
    })
}

fn message(request: &RecoveryCommitRequest<'_>) -> String {
    recovery_commit_message(
        request.commit_type,
        request.task_ids,
        request.run_id,
        request.failed_step_id,
        request.recovery_activity,
    )
}
