//! The provider's pull-request answers, parsed once where each private PR
//! operation's response is read.
//!
//! `operations/pr/` produces these responses from `gh` and the private
//! transport carries them as JSON. This module is the one reader of that
//! JSON: every decision takes the typed value, so the provider's field names
//! appear here and in the producer only. Unknown fields are ignored.

mod model;
mod read;

pub(in crate::executor::automation::vcs::pr_answers) use model::classify_check_fields;
pub use model::{
    CheckState, PullRequestStatus, classify_owed_rollup_context, classify_rollup_context,
};
pub(in crate::executor::automation::vcs) use model::{
    MergeCapabilities, PullRequestSummary, RequiredChecks, RequiredChecksQuota,
    ReviewedMergeOutcome,
};
pub(crate) use model::{ReviewDecision, StatusCheck};
pub(in crate::executor::automation::vcs::pr_answers) use read::poll_token;
pub(in crate::executor::automation::vcs) use read::{
    read_pr_status, read_pr_status_before, read_pr_status_final, read_pr_status_final_before,
    read_pr_status_response, read_pr_wait_identity, read_required_checks,
    read_required_checks_observed, read_required_checks_with_base,
    read_required_checks_with_policy,
};
