//! PR branch freshness, rebasing and host-certified recovery.

mod checkpoint;
mod divergence;
mod pr_base;
mod preparation;
mod rebase;
mod rebase_recovery;

pub(in crate::executor::automation::vcs) use checkpoint::{
    recorded_workspace_matches, recovered_head_checkpoint, recovery_run_id,
};
pub(in crate::executor::automation::vcs) use divergence::{
    BranchFreshness, branch_freshness_against_ref, ensure_branch_fresh_against_base,
    original_base_sha, remote_branch_sha,
};
pub(in crate::executor::automation::vcs) use pr_base::{PrBase, PrBaseError, resolve_pr_base};
pub(crate) use preparation::refreshed_input;
pub(in crate::executor::automation::vcs) use rebase::{
    OntoBase, discard_rewrite, perform_rebase_onto_base,
};
pub(in crate::executor::automation) use rebase::{prepare_pr_handoff, rebase_pr_branch};
pub(in crate::executor::automation::vcs) use rebase_recovery::{
    abort_owned_rebase, ensure_clean_for_rewrite, rebase_belongs_to_attempt,
    rebase_provenance_summary, recovery_pinned_base, unmerged_paths,
};
