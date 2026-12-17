mod check_annotations;
mod ci;
mod dependency_record;
mod dispatch;
mod emission;
mod evidence;
mod failed_workflow;
mod input;
mod pr;
mod prerequisite;
pub(super) mod process;
mod push_retry;
pub(super) mod quota_scope;
mod read_cache;
mod read_reset;
mod recovery_log;
mod workflow_dependency;
mod workflow_read;

use ci::log_answer as ci_log_answer;
use ci::rerun as ci_rerun;

pub(super) use check_annotations::{
    CiAnnotationLevel, CiCheckAnnotationsAnswer, CiCheckConclusion,
};
pub(super) use ci::{
    CiCommitJobEvidence, CiCommitJobIdentity, CiCommitJobsAnswer, CiJobConclusion, CiJobEvent,
    CiJobObservation, CiJobStatus,
};
pub(super) use ci::{CiJobLogAnswer, CiLogReadThrottle};
pub(crate) use dispatch::run;
pub(super) use process::{
    GITHUB_TRANSIENT_ATTEMPTS, GITHUB_TRANSIENT_RETRY_DELAY, carry_class, is_transient,
};
pub(crate) use push_retry::valid_candidate_ref;
pub(super) use quota_scope::delivery_caller;

pub(crate) const PUSH: &str = "push";

/// [ORB-14338] Push one commit to a run-owned `refs/orbit/candidates/` ref.
pub(crate) const CANDIDATE_REF_PUSH: &str = "push.candidate_ref";

/// Publish a task's screenshot tree to its permanent `refs/orbit/evidence/` ref.
pub(crate) const EVIDENCE_REF_PUSH: &str = "push.evidence_ref";

/// The namespace a carried candidate ref lives under on `origin`.
pub(crate) const CANDIDATE_REF_PREFIX: &str = "refs/orbit/candidates/";

pub(crate) const PR_LIST: &str = "pr.list";

/// Every open pull request, for closing a task's earlier delivery PRs.
pub(crate) const PR_LIST_OPEN: &str = "pr.list_open";

pub(crate) const PR_ADD_LABELS: &str = "pr.add_labels";

pub(crate) const PR_CREATE: &str = "pr.create";

pub(crate) const PR_EDIT_BODY: &str = "pr.edit_body";

pub(crate) const PR_READY: &str = "pr.ready";

pub(crate) const PR_VIEW: &str = "pr.view";

pub(crate) const PR_MERGE: &str = "pr.merge";

pub(crate) const PR_MERGE_CAPABILITIES: &str = "pr.merge_capabilities";

pub(crate) const PR_STATUS: &str = "pr.status";

/// [ORB-15308] Close a pull request a superseding run replaced.
pub(crate) const PR_CLOSE: &str = "pr.close";

/// Which of a pull request's head checks branch protection requires.
pub(crate) const PR_REQUIRED_CHECKS: &str = "pr.required_checks";

/// [ORB-15956] Merge the base's current tip into a pull request's branch.
pub(crate) const PR_UPDATE_BRANCH: &str = "pr.update_branch";

/// [ORB-23812] Re-request hosted checks on a pull request head the forge
/// started no workflow run for, without changing the head.
pub(crate) const PR_RETRIGGER_CHECKS: &str = "pr.retrigger_checks";

/// [ORB-15956] The hosted CI jobs that ran on one commit.
pub(crate) const CI_COMMIT_JOBS: &str = "ci.commit_jobs";

/// Latest check runs on one commit, for cheap pending-check polling.
pub(crate) const CI_COMMIT_CHECK_RUNS: &str = "ci.commit_check_runs";

/// [ORB-15956] One failed job's bounded failed-step log.
pub(crate) const CI_JOB_LOG: &str = "ci.job_log";

/// [ORB-15956] Rerun one workflow run's failed jobs.
pub(crate) const CI_RERUN_FAILED: &str = "ci.rerun_failed";

/// [ORB-16185] One required non-workflow check run's failure annotations.
pub(crate) const CI_CHECK_ANNOTATIONS: &str = "ci.check_annotations";

pub(super) const DEFAULT_TIMEOUT_MS: u64 = 15_000;

const SLOW_TIMEOUT_MS: u64 = 30_000;

const LONG_TIMEOUT_MS: u64 = 60_000;

/// Maximum authenticated GitHub Actions workflow source read for PR proofs.
pub(super) const MAX_WORKFLOW_SOURCE_BYTES: usize = 256 * 1024;

/// The `refusal` a reviewed merge reports, instead of failing, when its
/// caller opts in with `report_base_modified`.
pub(crate) const BASE_MODIFIED_REFUSAL: &str = "base_modified";

/// A reviewed merge is already in flight; callers may read but never resend.
pub(crate) const MERGE_IN_PROGRESS_REFUSAL: &str = "merge_in_progress";

/// The provider refused this merge because the repository is throttled.
pub(crate) const MERGE_THROTTLED_REFUSAL: &str = "merge_throttled";

/// [F2026-11-440] The SHA-conditioned head no longer merges cleanly into the
/// base. Reported only to a caller that opts in with `report_conflict`; it
/// permits one status read, never a second mutation.
pub(crate) const MERGE_CONFLICT_REFUSAL: &str = "merge_conflict";

/// Synchronous merge requests a completion or a landing makes against a base
/// that keeps moving, before it stops for the owner.
pub(crate) const BASE_MODIFIED_MERGE_ATTEMPTS: u32 = 3;

pub(crate) const CI_PREREQUISITE_EVIDENCE: &str = "ci.prerequisite_evidence";

pub(crate) const CI_PREREQUISITE_OBSERVE: &str = "ci.prerequisite_observe";

/// Trusted old-head/current-base workflow emission proof and observation.
pub(crate) const CI_EMISSION_EVIDENCE: &str = "ci.emission_evidence";

pub(crate) const CI_EMISSION_OBSERVE: &str = "ci.emission_observe";

/// Current exact policy gates on an adopted provider head.
pub(crate) const CI_CURRENT_GATES: &str = "ci.current_gates";

pub(crate) const CI_RERUN_PLAN: &str = "ci.rerun_plan";

/// Marks a `pr.status`, `pr.view` or `pr.required_checks` read as part of
/// completion's final pass and assigns its Core requests to the delivery
/// mutation caller class. GraphQL queries have no Core delivery reserve, but
/// these operations can also make Core REST calls, such as branch-rule reads
/// for `pr.required_checks` and REST rollup fallbacks for `pr.status`. When
/// marked as a final pass, those requests may spend the Core delivery reserve.
pub(crate) const FINAL_PASS_FIELD: &str = "final_pass";

/// Whether `operation` mutates a remote Git branch/ref, pull request, or
/// hosted CI workflow rather than performing a read-only observation.
pub(crate) fn is_mutating_operation(operation: &str) -> bool {
    matches!(
        operation,
        PUSH | CANDIDATE_REF_PUSH
            | EVIDENCE_REF_PUSH
            | PR_CREATE
            | PR_ADD_LABELS
            | PR_EDIT_BODY
            | PR_READY
            | PR_MERGE
            | PR_CLOSE
            | PR_UPDATE_BRANCH
            | PR_RETRIGGER_CHECKS
            | CI_RERUN_FAILED
    )
}

#[cfg(test)]
mod tests;
