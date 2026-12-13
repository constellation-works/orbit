//! Linked-worktree workspace resolution and the provider boundary guard.

mod boundary_guard;
mod claimed_primary_move;
mod cwd;
mod declared_pair;
pub(crate) mod fingerprint;
pub(crate) mod generated_paths;
mod rebase_recovery;
mod rebase_repairs;
mod recovery;

pub(crate) use declared_pair::WorktreeDispatch;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use super::audit_writer::V2AuditWriter;
use super::dispatcher::DispatchError;
use fingerprint::GitWorktreeFingerprint;
use rebase_recovery::RebaseRecoveryCheckpoint;

pub(crate) use cwd::canonicalize_dir;
pub use cwd::resolve_subprocess_cwd;
pub(crate) use declared_pair::validate_declared_worktree_pair;
pub(crate) use rebase_recovery::allocate_resolution_intent;

/// A pipeline-declared linked-worktree assignment that has been validated
/// against the runtime's registered primary checkout before provider setup.
#[derive(Debug, Clone)]
pub(crate) struct DeclaredWorktreePair {
    requested_workspace_path: String,
    requested_repo_root: String,
    assigned_root: PathBuf,
    primary_root: PathBuf,
}

/// Pre-spawn boundary guard for a linked-worktree provider invocation.
///
/// The registered primary checkout comes from the runtime's tool context; the
/// assigned checkout comes from the rendered `workspace_path`. The guard is
/// enabled only for a validated declared worktree pair. A direct invocation
/// may bypass the guard only when its cwd and registered root are the same
/// checkout; distinct roots without the pair fail before spawn.
pub(crate) struct WorktreeBoundaryGuard {
    process_env: crate::context::DeliverySettings,
    task_id: String,
    run_id: String,
    provider: String,
    requested_workspace_path: String,
    requested_repo_root: Option<String>,
    assigned_root: PathBuf,
    primary_root: PathBuf,
    assigned_before: GitWorktreeFingerprint,
    primary_before: GitWorktreeFingerprint,
    /// What a primary move is judged against: `workflow.base_branch` and its
    /// tip at capture, never whichever branch the primary had checked out.
    primary_baseline: boundary_guard::PrimaryBaseline,
    /// Declared paths, present only for an OS-sandboxed, host-bound claim.
    claimed_paths: Option<Vec<PathBuf>>,
    rebase_recovery: Option<RebaseRecoveryCheckpoint>,
    /// The dispatched activity, whose changed paths widen its task's
    /// selectors when it is an implementer or recovery agent.
    activity: String,
    /// Sink for the full fingerprint evidence a violation would otherwise have
    /// to inline into its error string. Absent only where no run audit exists.
    audit: Option<Arc<V2AuditWriter>>,
}
