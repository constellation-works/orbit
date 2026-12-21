//! Candidate identity, validation, recovery and publication for one checkout.
//! Claim authority comes from the bound runtime. Delivery retains settlement.

mod checkout;
pub(crate) mod claim;
mod freshness;
mod identity;
mod publication;
mod resume;
mod source_identity;
mod validate;

use identity::{Identity, Summary};

pub(super) use checkout::require_clean_checkout;
pub(crate) use freshness::refreshed_input;
pub(super) use freshness::{
    BranchFreshness, OntoBase, PrBase, PrBaseError, abort_owned_rebase,
    branch_freshness_against_ref, discard_rewrite, ensure_branch_fresh_against_base,
    ensure_clean_for_rewrite, original_base_sha, perform_rebase_onto_base,
    rebase_belongs_to_attempt, rebase_provenance_summary, recorded_workspace_matches,
    recovered_head_checkpoint, recovery_pinned_base, recovery_run_id, remote_branch_sha,
    resolve_pr_base, unmerged_paths,
};
pub(in crate::executor::automation) use freshness::{prepare_pr_handoff, rebase_pr_branch};
pub use publication::push_batch_changes;
pub(super) use publication::{push_batch_changes_inner, record_published_pr_head};
pub(in crate::executor::automation) use resume::candidate_resume;
pub(super) use resume::{publication_admission, published_head_in_run};
pub(super) use source_identity::verify_publication;
pub(super) use validate::Repair;
pub(in crate::executor::automation) use validate::candidate_validate;
