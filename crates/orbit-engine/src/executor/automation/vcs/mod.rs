mod admission;
pub(crate) mod candidate;
mod checks;
mod cleanup;
mod commit;
mod deferral_probe;
mod deferred_sandbox;
mod delivery;
pub mod git;
mod operations;
mod owed_criteria;
pub mod pr;
mod review;
pub mod review_gate;
mod review_skip;
pub mod validation;
pub(crate) mod worktree;

pub(super) use admission::setup_worktree;
pub use admission::{
    DependencyDeliveryEvidence, DependencyDeliveryScan, undelivered_dependency_for_admission,
};
pub(super) use candidate::candidate_resume;
pub(super) use candidate::candidate_validate;
pub(super) use candidate::claim::{claim_candidate_carry, claim_handoff, claim_validate};
pub use candidate::light_delivery::judge_light_delivery;
pub(crate) use candidate::reconcile_resumed_failure_handoff;
pub(crate) use candidate::refreshed_input;
pub use candidate::{git_commit, push_batch_changes_with_prepare};
pub(super) use candidate::{prepare_pr_handoff, rebase_pr_branch};
pub use checks::verify_refreshed_head_from_base;
pub use checks::{HandoffHeadVerificationError, MergedBaseRefresh, verify_merged_base_refresh};
pub use cleanup::{collect_worktrees, run_worktree_has_reclaim_output};
pub(crate) use commit::handoff::completed_task_ids_from_input;
pub(crate) use commit::{
    PUBLISHED_REPLAY_STEPS, published_candidate_matches, require_implementer_no_diff_artifacts,
};
pub(crate) use commit::{
    RecoveryCommit, RecoveryCommitRefusal, RecoveryCommitRequest, commit_recovery_repair,
    persist_uncommitted_diff_artifact, record_repairs,
};
pub use commit::{
    capture_uncommitted_diff, compose_squash_merge_message, delivery_commit,
    validate_claim_new_paths,
};
pub use deferral_probe::run_deferral_probe;
pub(crate) use deferred_sandbox::{ImplementerLane, accept_implementer_deferral};
pub(crate) use delivery::{
    AUTHENTICATED_PUBLISHED_HEAD_SHA, admitted_conflict_repair, apply_authenticated_published_head,
    provider_authenticated_published_head, recovery_published_head,
};
pub(crate) use delivery::{
    ChangedPaths, evaluate_completion_hold, reassess_landing_push_completion_hold,
    record_completion_hold,
};
pub(crate) use delivery::{CompletionRecoveryChecks, completion_recovery_checks};
pub use delivery::{
    MergedPullDiff, approved_candidate_hold, candidate_commit_completion_hold,
    candidate_completion_hold, fetch_merged_pull_for_completion_hold, merged_pull_completion_hold,
    merged_pull_completion_hold_local, paths_have_unresolved_adoption_conflicts,
    prepare_landing_push_completion_hold_for_head,
};
pub(crate) use delivery::{
    adapt_forge_observation_hold_for_source_repair, forge_observation_hold_message,
    source_repair_forge_observation_hold_message,
};
pub(crate) use delivery::{
    check_named_base_ci_tests, record_implementer_unmet_criteria, record_met_by_pipeline,
    record_unmet_criteria_hold, unmet_criteria_settlement,
};
pub(super) use delivery::{
    git_merge, pr_checks_watch, pr_complete, pr_failure_handoff, pr_open, pr_promote,
    ship_done_attribution,
};
pub use delivery::{handoff_land, landing_merged_past_head, landing_wait_gate_cleared};
pub use git::fetch_remote_base;
pub(crate) use git::orbit_committer_identity;
pub use operations::is_base_modified_refusal as is_base_modified_merge_refusal;
pub use operations::process::{
    bind_completion_core_hold, completion_core_capacity_restored, shared_github_quota_reset,
};
pub use operations::{HostWriter, PR_MERGE_ATTRIBUTION_FIELD, publish_with};
pub(crate) use owed_criteria::accept_implementer_owed_criteria;
pub use pr::{
    CheckState, PullRequestStatus, ReviewedMergeOutcome, ReviewedMergeRefusal,
    classify_owed_rollup_context, classify_rollup_context,
};
pub use review_skip::review_skip_decision;
pub use validation::{BaselineHoldStatus, baseline_hold_status, recorded_baseline_hold_status};
pub use validation::{
    ClaimedKnownRed, KnownRedUnconfirmed, verify_claimed_known_red, verify_claimed_known_red_base,
};
pub use worktree::{
    WORKTREE_IDENTITY_INPUT_KEYS, WorktreeGcOptions, WorktreeGcResult, prune_worktrees,
    run_worktree_paths,
};

#[cfg(feature = "test-support")]
pub use crate::context::retry_wait::with_vcs_retry_wait;
#[cfg(feature = "test-support")]
pub use candidate::push_batch_changes;
#[cfg(feature = "test-support")]
pub use git::remote_probe::with_remote_probe_backoff;
#[cfg(feature = "test-support")]
pub use git::with_worktree_setup_fetch_limits;
#[cfg(feature = "test-support")]
pub use operations::completion_deadline::with_prerequisite_clock;
#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-support"
))]
pub use worktree::with_host_target_removal_hook;
#[cfg(all(unix, feature = "test-support"))]
pub use worktree::{StateReadBoundary, with_state_read_hook};

/// [ORB-26389] The engine-private operation that merges a pull request. A
/// host answering [`crate::HostEnvironment::run_private_vcs_operation`] audits
/// every request of it, so no Orbit-initiated merge leaves the trail.
pub const PRIVATE_VCS_PR_MERGE: &str = operations::PR_MERGE;

/// Run one engine-private VCS/PR operation against the real `git` and `gh`,
/// outside the public tool registry. A host answers
/// [`crate::HostEnvironment::run_private_vcs_operation`] with it.
pub fn run_private_operation(
    process_env: &dyn crate::VcsEnvironment,
    operation: &str,
    input: &serde_json::Value,
) -> Result<serde_json::Value, orbit_common::OrbitError> {
    operations::run(process_env, operation, input)
}

/// Whether `operation` mutates a remote Git branch/ref, pull request, or
/// hosted CI workflow rather than performing a read-only observation.
pub fn is_mutating_private_vcs_operation(operation: &str) -> bool {
    operations::is_mutating_operation(operation)
}

#[cfg(test)]
mod tests;
