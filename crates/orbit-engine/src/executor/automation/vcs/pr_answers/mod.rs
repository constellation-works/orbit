//! Provider pull-request answers, parsed once, plus the merge-state classifier,
//! delivery pin, bounded diagnostics and the source-repair identity comparison
//! those answers feed.
//!
//! Private operations below this module produce the JSON. This module is the
//! one reader of that JSON, so it names no PR, check, landing, base, push or
//! claim module above it, and it performs no Git or freshness I/O. Callers
//! import these names from here; `pr` re-exports none of them. Candidate
//! resume reads the identity predicate from here and does not name `pr`. The
//! order is `pr_answers < candidate_resume < pr`.

pub(in crate::executor::automation::vcs) mod answers;
pub(in crate::executor::automation::vcs) mod check_run;
pub(in crate::executor::automation::vcs) mod current_gate;
pub(in crate::executor::automation::vcs) mod diagnostics;
pub(in crate::executor::automation::vcs) mod identity;
pub(in crate::executor::automation::vcs) mod merge_state;
mod pin;

pub use answers::{
    CheckState, PullRequestStatus, classify_owed_rollup_context, classify_rollup_context,
};
pub(in crate::executor::automation::vcs) use answers::{
    RequiredChecks, ReviewDecision, read_pr_status, read_pr_status_before,
    read_required_checks_observed,
};
pub(in crate::executor::automation::vcs) use check_run::{
    PendingCheckTarget, PendingChecksVerdict, read_commit_check_runs,
};
pub(in crate::executor::automation::vcs) use merge_state::{PrMergeState, classify_pr_state};
pub(in crate::executor::automation::vcs) use pin::{DeliveryEvidence, DeliveryPin};
