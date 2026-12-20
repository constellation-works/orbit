//! Stable labels for private shipment operations and their remote effects.
//! The quota class of a provider request is a separate decision.

pub(crate) const PUSH: &str = "push";

/// [ORB-14338] Push one commit to a run-owned `refs/orbit/candidates/` ref.
pub(crate) const CANDIDATE_REF_PUSH: &str = "push.candidate_ref";

/// Publish a task's screenshot tree to its permanent `refs/orbit/evidence/` ref.
pub(crate) const EVIDENCE_REF_PUSH: &str = "push.evidence_ref";

pub(crate) const PR_LIST: &str = "pr.list";

/// Up to [`super::PR_LIST_OPEN_LIMIT`] (500) open pull requests, for
/// best-effort closure of a task's earlier delivery PRs. Reports
/// `limit_reached` when the provider cap is hit, because additional open PRs
/// may be omitted.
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

pub(crate) const CI_PREREQUISITE_EVIDENCE: &str = "ci.prerequisite_evidence";

pub(crate) const CI_PREREQUISITE_OBSERVE: &str = "ci.prerequisite_observe";

/// Trusted old-head/current-base workflow emission proof and observation.
pub(crate) const CI_EMISSION_EVIDENCE: &str = "ci.emission_evidence";

pub(crate) const CI_EMISSION_OBSERVE: &str = "ci.emission_observe";

/// Current exact policy gates on an adopted provider head.
pub(crate) const CI_CURRENT_GATES: &str = "ci.current_gates";

pub(crate) const CI_RERUN_PLAN: &str = "ci.rerun_plan";

/// A recognized operation on the private VCS transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Identifier {
    Push,
    CandidateRefPush,
    EvidenceRefPush,
    PrList,
    PrListOpen,
    PrAddLabels,
    PrCreate,
    PrEditBody,
    PrReady,
    PrView,
    PrMerge,
    PrMergeCapabilities,
    PrStatus,
    PrClose,
    PrRequiredChecks,
    PrUpdateBranch,
    PrRetriggerChecks,
    CiCommitJobs,
    CiCommitCheckRuns,
    CiJobLog,
    CiRerunFailed,
    CiCheckAnnotations,
    CiPrerequisiteEvidence,
    CiPrerequisiteObserve,
    CiEmissionEvidence,
    CiEmissionObserve,
    CiCurrentGates,
    CiRerunPlan,
}

impl Identifier {
    pub(super) fn parse(operation: &str) -> Option<Self> {
        Some(match operation {
            PUSH => Self::Push,
            CANDIDATE_REF_PUSH => Self::CandidateRefPush,
            EVIDENCE_REF_PUSH => Self::EvidenceRefPush,
            PR_LIST => Self::PrList,
            PR_LIST_OPEN => Self::PrListOpen,
            PR_ADD_LABELS => Self::PrAddLabels,
            PR_CREATE => Self::PrCreate,
            PR_EDIT_BODY => Self::PrEditBody,
            PR_READY => Self::PrReady,
            PR_VIEW => Self::PrView,
            PR_MERGE => Self::PrMerge,
            PR_MERGE_CAPABILITIES => Self::PrMergeCapabilities,
            PR_STATUS => Self::PrStatus,
            PR_CLOSE => Self::PrClose,
            PR_REQUIRED_CHECKS => Self::PrRequiredChecks,
            PR_UPDATE_BRANCH => Self::PrUpdateBranch,
            PR_RETRIGGER_CHECKS => Self::PrRetriggerChecks,
            CI_COMMIT_JOBS => Self::CiCommitJobs,
            CI_COMMIT_CHECK_RUNS => Self::CiCommitCheckRuns,
            CI_JOB_LOG => Self::CiJobLog,
            CI_RERUN_FAILED => Self::CiRerunFailed,
            CI_CHECK_ANNOTATIONS => Self::CiCheckAnnotations,
            CI_PREREQUISITE_EVIDENCE => Self::CiPrerequisiteEvidence,
            CI_PREREQUISITE_OBSERVE => Self::CiPrerequisiteObserve,
            CI_EMISSION_EVIDENCE => Self::CiEmissionEvidence,
            CI_EMISSION_OBSERVE => Self::CiEmissionObserve,
            CI_CURRENT_GATES => Self::CiCurrentGates,
            CI_RERUN_PLAN => Self::CiRerunPlan,
            _ => return None,
        })
    }

    pub(super) fn is_mutating(self) -> bool {
        match self {
            Self::Push
            | Self::CandidateRefPush
            | Self::EvidenceRefPush
            | Self::PrAddLabels
            | Self::PrCreate
            | Self::PrEditBody
            | Self::PrReady
            | Self::PrMerge
            | Self::PrClose
            | Self::PrUpdateBranch
            | Self::PrRetriggerChecks
            | Self::CiRerunFailed => true,
            Self::PrList
            | Self::PrListOpen
            | Self::PrView
            | Self::PrMergeCapabilities
            | Self::PrStatus
            | Self::PrRequiredChecks
            | Self::CiCommitJobs
            | Self::CiCommitCheckRuns
            | Self::CiJobLog
            | Self::CiCheckAnnotations
            | Self::CiPrerequisiteEvidence
            | Self::CiPrerequisiteObserve
            | Self::CiEmissionEvidence
            | Self::CiEmissionObserve
            | Self::CiCurrentGates
            | Self::CiRerunPlan => false,
        }
    }
}

/// Whether `operation` mutates a remote Git branch/ref, pull request, or
/// hosted CI workflow rather than performing a read-only observation.
pub(crate) fn is_mutating_operation(operation: &str) -> bool {
    Identifier::parse(operation).is_some_and(Identifier::is_mutating)
}
