//! Pull-request identity, check evidence, publication and merge decisions.
//! The only sibling dependency is operations. Delivery owns polling and repair.

pub(in crate::executor::automation::vcs) mod answer;
pub(in crate::executor::automation::vcs) mod check_run;
pub(in crate::executor::automation::vcs) mod current_gate;
pub(in crate::executor::automation::vcs) mod diagnostics;
pub(in crate::executor::automation::vcs) mod identity;
pub(in crate::executor::automation::vcs) mod lookup;
pub(in crate::executor::automation::vcs) mod merge;
pub(in crate::executor::automation::vcs) mod merge_state;
mod mutation;
mod pin;
mod status;

pub use super::operations::spends_delivery_reserve;
pub use crate::context::pr_observation::{
    Binding, Budget, MergeRequest, Merger, Publication, Publisher, Query, Reader, StatusAnswer,
    StatusQuery, Transport,
};
pub use answer::{
    CheckState, PullRequestStatus, ReviewedMergeOutcome, ReviewedMergeRefusal,
    classify_owed_rollup_context, classify_rollup_context,
};
pub(in crate::executor::automation::vcs) use answer::{
    RequiredChecks, ReviewDecision, read_pr_status, read_pr_status_before,
    read_required_checks_observed,
};
pub(in crate::executor::automation::vcs) use check_run::{
    CommitCheckRun, PendingCheckTarget, PendingChecksVerdict, read_commit_check_runs,
    read_named_commit_check_runs,
};
pub(in crate::executor::automation::vcs) use merge_state::{PrMergeState, classify_pr_state};
pub(in crate::executor::automation::vcs) use mutation::{merger, prepare_publication, publish};
pub(in crate::executor::automation::vcs) use pin::{DeliveryEvidence, DeliveryPin};
pub(in crate::executor::automation::vcs) use status::{HoldStatus, read_view};
pub use status::{HostReader, ReadView};
