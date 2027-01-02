//! Delivery coordinates PR preparation, publication, completion polling,
//! repair and settlement. The PR model makes identity and merge decisions.
//! Only the workflow knows about Git, worktrees and task updates.

mod attribution;
mod auto_fix;
mod base;
mod body;
mod complete;
mod completion_hold;
pub(in crate::executor::automation::vcs) mod draft_recovery;
mod failure;
mod gate;
mod head_lag;
mod infrastructure;
pub(in crate::executor::automation::vcs) mod interrupted_review;
mod labels;
mod landing;
mod local;
mod merge;
mod open;
mod pending_check_poll;
mod poll_budget;
mod poll_cadence;
mod promote;
mod recovery;
mod review_retry;
mod screenshots;
mod unmet_criteria;
mod workflow_failure;

pub(in crate::executor::automation) use attribution::ship_done_attribution;
pub(crate) use auto_fix::{
    AUTHENTICATED_PUBLISHED_HEAD_SHA, admitted_conflict_repair, apply_authenticated_published_head,
    provider_authenticated_published_head, recovery_published_head,
};
pub(in crate::executor::automation) use complete::pr_complete;
pub(crate) use complete::{
    adapt_forge_observation_hold_for_source_repair, forge_observation_hold_message,
    source_repair_forge_observation_hold_message,
};
pub(crate) use completion_hold::{
    ChangedPaths, evaluate_completion_hold, reassess_landing_push_completion_hold,
    record_completion_hold,
};
pub use completion_hold::{
    MergedPullDiff, approved_candidate_hold, candidate_commit_completion_hold,
    candidate_completion_hold, fetch_merged_pull_for_completion_hold, merged_pull_completion_hold,
    merged_pull_completion_hold_local, prepare_landing_push_completion_hold_for_head,
};
pub use failure::paths_have_unresolved_adoption_conflicts;
pub(in crate::executor::automation) use failure::pr_failure_handoff;
pub(in crate::executor::automation::vcs) use gate::{
    BlockedCheckWait, FinalOwedCheckRefusal, LostBaseRead, MergeBaseRefusal, UnreportedChecks,
    checked_pr_state, confirm_merge_base, verify_final_owed_checks,
};
pub(in crate::executor::automation) use landing::pr_checks_watch;
pub use landing::{handoff_land, landing_merged_past_head, landing_wait_gate_cleared};
pub(in crate::executor::automation) use merge::git_merge;
pub(in crate::executor::automation::vcs) use merge::resolve_permitted_merge;
pub(in crate::executor::automation) use open::pr_open;
pub(in crate::executor::automation::vcs) use open::{
    UncheckedPrOutcome, UncheckedPrRequest, close_earlier_task_pull_requests,
    open_or_reuse_unchecked, section_gaps,
};
pub(in crate::executor::automation) use promote::pr_promote;
pub(crate) use recovery::{CompletionRecoveryChecks, completion_recovery_checks};
pub(in crate::executor::automation::vcs) use review_retry::{ReviewCiRetryStep, recover_review_ci};
pub(crate) use unmet_criteria::{
    check_named_base_ci_tests, record_implementer_unmet_criteria, record_met_by_pipeline,
    record_unmet_criteria_hold, unmet_criteria_settlement,
};
