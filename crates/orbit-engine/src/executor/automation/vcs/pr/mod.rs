//! PR automation split across focused seams for maintainability. `attribution`
//! owns Review/Done actor labels, `body` owns PR rendering, `open` owns
//! create-or-reuse, `promote` owns the explicit Review handoff, `merge` owns
//! approved-PR merge, remote cleanup, and Done reconciliation, and `delivery`
//! owns the candidate identity and merge evidence completion runs behind.
//! The provider's PR answers, merge-state classifier, diagnostics and the
//! delivery pin are owned by `vcs::pr_answers`. `screenshots` publishes a
//! task's screenshots to its evidence ref and renders the body's table of them.

mod attribution;
mod auto_fix;
mod body;
mod complete;
mod delivery;
pub(in crate::executor::automation::vcs) mod draft_recovery;
mod head_lag;
mod infrastructure;
mod labels;
mod merge;
mod open;
mod promote;
mod recovery;
mod review_retry;
mod screenshots;
pub(in crate::executor::automation::vcs) mod source_identity;
mod status;
mod workflow_failure;

pub use crate::context::pr_observation::{Reader, StatusAnswer, StatusQuery};
pub(in crate::executor::automation) use attribution::ship_done_attribution;
pub(crate) use auto_fix::{
    AUTHENTICATED_PUBLISHED_HEAD_SHA, admitted_conflict_repair, apply_authenticated_published_head,
    provider_authenticated_published_head, recovery_published_head,
};
pub(crate) use complete::forge_observation_hold_message;
pub(in crate::executor::automation) use complete::pr_complete;
pub(in crate::executor::automation::vcs) use delivery::{
    BlockedCheckWait, OwedHostedChecks, UnreportedChecks, checked_pr_state, confirm_merge_base,
    owed_hosted_checks,
};
pub(in crate::executor::automation) use merge::git_merge;
pub(in crate::executor::automation::vcs) use merge::resolve_permitted_merge;
pub(in crate::executor::automation::vcs) use merge::tagged_candidate_requires_pr_review;
pub(in crate::executor::automation) use open::pr_open;
pub(in crate::executor::automation::vcs) use open::{
    UncheckedPrOutcome, UncheckedPrRequest, close_earlier_task_pull_requests,
    open_or_reuse_unchecked, section_gaps,
};
pub(in crate::executor::automation) use promote::pr_promote;
pub(crate) use recovery::{CompletionRecoveryChecks, completion_recovery_checks};
pub(in crate::executor::automation::vcs) use review_retry::{ReviewCiRetryStep, recover_review_ci};
pub use status::{HostReader, ReadView};
