//! Candidate identity, validation, recovery and publication for one checkout.
//! Claim authority comes from the bound runtime. Delivery retains settlement.

pub(crate) mod absorbed;
mod checkout;
pub(crate) mod claim;
mod commit_action;
mod failure_handoff;
mod freshness;
mod identity;
pub(super) mod light_delivery;
mod publication;
mod publication_hold;
mod repair_ref;
mod replay;
mod resume;
mod source_identity;
mod validate;

use identity::{Identity, Summary};

pub(super) use checkout::require_clean_checkout;
pub(super) use commit_action::commit_failure_candidate;
pub use commit_action::git_commit;
pub(crate) use failure_handoff::reconcile_resumed_failure_handoff;
pub(crate) use freshness::refreshed_input;
pub(super) use freshness::{
    BaseMerge, BaseTip, BranchFreshness, PrBase, PrBaseError, abort_owned_handoff_rebase,
    base_branch_name, base_sync, branch_freshness_against_ref, ensure_branch_fresh_against_base,
    fork_point, original_base_sha, rebase_belongs_to_attempt, rebase_provenance_summary,
    recorded_workspace_matches, recovered_head_checkpoint, recovery_pinned_base,
    refreshed_base_ref, refreshed_base_tip, remote_branch_sha, remote_branch_sha_within,
    render_freshness_list, resolve_pr_base, unmerged_paths,
};
pub(in crate::executor::automation) use freshness::{prepare_pr_handoff, rebase_pr_branch};
pub(super) use identity::{Revision, ValidationRecord};
pub(super) use publication::{
    delete_merged_branch, push_batch_changes_inner, record_published_pr_head,
};
pub use publication::{push_batch_changes, push_batch_changes_with_prepare};
pub(super) use publication_hold::ReadHold;
pub use repair_ref::interrupted_review_ref;
pub(super) use repair_ref::{pin_interrupted_review, plain_interrupted_review_ref};
pub(super) use replay::kept as kept_deferral;
pub(in crate::executor::automation) use resume::candidate_resume;
pub(super) use resume::{publication_admission, published_head_in_run};
pub(super) use source_identity::verify_publication;
pub(super) use validate::Repair;
pub(in crate::executor::automation) use validate::candidate_validate;
