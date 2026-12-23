//! PR branch freshness, rebasing and host-certified recovery.

mod base_merge;
mod checkpoint;
mod divergence;
mod pr_base;
mod preparation;
mod rebase;
mod rebase_recovery;

pub(in crate::executor::automation::vcs) use base_merge::BaseMerge;
pub(in crate::executor::automation::vcs) use checkpoint::{
    recorded_workspace_matches, recovered_head_checkpoint,
};
pub(in crate::executor::automation::vcs) use divergence::{
    BranchFreshness, branch_freshness_against_ref, ensure_branch_fresh_against_base,
    original_base_sha, remote_branch_sha, remote_branch_sha_within, render_freshness_list,
};
pub(in crate::executor::automation::vcs) use pr_base::{
    BaseTip, PrBase, PrBaseError, base_branch_name, base_sync, fork_point, refreshed_base_ref,
    refreshed_base_tip, resolve_pr_base,
};
pub(crate) use preparation::refreshed_input;
pub(in crate::executor::automation) use rebase::{prepare_pr_handoff, rebase_pr_branch};
pub(in crate::executor::automation::vcs) use rebase_recovery::{
    abort_owned_handoff_rebase, rebase_belongs_to_attempt, rebase_provenance_summary,
    recovery_pinned_base, unmerged_paths,
};
