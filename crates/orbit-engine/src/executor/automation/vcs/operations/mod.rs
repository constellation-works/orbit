mod attribution;
mod check_annotations;
mod ci;
mod ci_rerun;
pub(super) mod completion_deadline;
mod dependency_record;
mod dispatch;
mod emission;
mod evidence;
mod failed_workflow;
mod identifier;
mod input;
mod pr;
mod prerequisite;
pub(super) mod process;
mod publish;
mod push_retry;
pub(super) mod quota_scope;
mod read_cache;
mod read_reset;
mod recovery_log;
mod workflow_api;
mod workflow_dependency;
mod workflow_read;
mod workflow_snapshot;

use ci::log_answer as ci_log_answer;
use push_retry::publish_branch_with;

pub(crate) use crate::context::git::CANDIDATE_REF_PREFIX;
pub use attribution::PR_MERGE_ATTRIBUTION_FIELD;
pub(super) use attribution::pr_merge_attribution;
pub(super) use check_annotations::{
    CiAnnotationLevel, CiCheckAnnotationsAnswer, CiCheckConclusion,
};
pub(super) use ci::{
    CiCommitJobEvidence, CiCommitJobIdentity, CiCommitJobsAnswer, CiJobConclusion, CiJobEvent,
    CiJobObservation, CiJobStatus,
};
pub(super) use ci::{CiJobLogAnswer, CiLogReadThrottle};
pub(super) use dispatch::run;
pub(crate) use identifier::{
    CANDIDATE_REF_PUSH, CI_CHECK_ANNOTATIONS, CI_COMMIT_CHECK_RUNS, CI_COMMIT_JOBS,
    CI_CURRENT_GATES, CI_EMISSION_EVIDENCE, CI_EMISSION_OBSERVE, CI_JOB_LOG,
    CI_PREREQUISITE_EVIDENCE, CI_PREREQUISITE_OBSERVE, CI_RERUN_FAILED, CI_RERUN_PLAN,
    EVIDENCE_REF_PUSH, PR_ADD_LABELS, PR_CLOSE, PR_CREATE, PR_EDIT_BODY, PR_LIST, PR_LIST_OPEN,
    PR_MERGE, PR_MERGE_CAPABILITIES, PR_READY, PR_REQUIRED_CHECKS, PR_RETRIGGER_CHECKS, PR_STATUS,
    PR_UPDATE_BRANCH, PR_VIEW, PUSH, is_mutating_operation,
};
pub(super) use pr::PR_LIST_OPEN_LIMIT;
pub use pr::{ReviewedMergeOutcome, ReviewedMergeRefusal, is_base_modified_refusal};
pub(super) use process::{
    GITHUB_TRANSIENT_ATTEMPTS, GITHUB_TRANSIENT_RETRY_DELAY, carry_class, is_transient,
};
pub use publish::{HostWriter, publish_with};
pub(crate) use push_retry::valid_candidate_ref;
pub(super) use quota_scope::delivery_caller;
pub use quota_scope::is_delivery_mutation as spends_delivery_reserve;

pub(super) const DEFAULT_TIMEOUT_MS: u64 = 15_000;

const SLOW_TIMEOUT_MS: u64 = 30_000;

const LONG_TIMEOUT_MS: u64 = 60_000;

/// Maximum authenticated GitHub Actions workflow source read for PR proofs.
pub(super) const MAX_WORKFLOW_SOURCE_BYTES: usize = 256 * 1024;

/// Synchronous merge requests a completion or a landing makes against a base
/// that keeps moving, before it stops for the owner.
pub(crate) const BASE_MODIFIED_MERGE_ATTEMPTS: u32 = 3;

/// Pre-merge base-tip confirmation attempts a completion poll allows against
/// a base that keeps advancing (with the same branch name and required-check
/// policy) before holding as stale evidence.
pub(crate) const BASE_TIP_ADVANCE_REREAD_ATTEMPTS: u32 = 3;

/// Marks a `pr.status`, `pr.view` or `pr.required_checks` read as part of
/// completion's final pass and assigns its Core requests to the delivery
/// mutation caller class. GraphQL queries have no Core delivery reserve, but
/// these operations can also make Core REST calls, such as branch-rule reads
/// for `pr.required_checks` and REST rollup fallbacks for `pr.status`. When
/// marked as a final pass, those requests may spend the Core delivery reserve.
pub(crate) const FINAL_PASS_FIELD: &str = "final_pass";

#[cfg(test)]
mod tests;
