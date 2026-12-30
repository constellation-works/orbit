//! Failed-check state retained across polls of one landing attempt.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::executor::automation::vcs::checks::failure_ledger::FailureLedger;
use crate::executor::automation::vcs::checks::read_wait::ThrottledRead;
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::pr::{CheckState, PullRequestStatus};

/// What this landing attempt has already done about failed checks.
#[derive(Default)]
pub(in crate::executor::automation::vcs) struct CheckRecovery {
    pub(super) rerun: bool,
    pub(in crate::executor::automation::vcs) rerun_diagnostic: Option<CiRerunDiagnostic>,
    /// Untouched failures whose same-check base pass authorized a rerun.
    /// The rerun's later completion must not demand yet another base pass.
    /// Repeated base-evidence observations keyed by unchanged head, check and signature.
    pub(super) base_suspect_cycles: BTreeMap<(String, String, String), u64>,
    /// [ORB-21586] Consecutive polls on one head whose CI retry evidence
    /// could not be read or authenticated. Bounded by `max_base_ci_cycles`,
    /// so an unreadable retry escalates within minutes, not at the deadline.
    pub(super) unreadable_rerun_cycles: BTreeMap<String, u64>,
    pub(super) updated: bool,
    pub(in crate::executor::automation::vcs) max_base_ci_cycles: u64,
    pub(in crate::executor::automation::vcs) waiting_for_base: Option<String>,
    pub(super) deadline_ms: u64,
    /// Failed jobs already acted on, so a rollup that still shows them
    /// before the provider registers the rerun or update waits instead.
    pub(super) handled: BTreeSet<u64>,
    /// Rollup entries those jobs answered, retained while replacement jobs
    /// have not registered yet. Separately failed checks still need evidence.
    pub(super) handled_checks: BTreeSet<(Option<String>, String)>,
    /// Waits this attempt took for rate-limited check reads.
    pub(in crate::executor::automation::vcs) throttled_read_waits: u64,
    /// Backoffs this attempt took when no failed-job log could be read.
    pub(in crate::executor::automation::vcs) unavailable_log_waits: u64,
    /// The classification each action was taken on, for the evidence.
    pub(super) actions: Vec<String>,
    /// Dependency ids authenticated for a waiter job in this attempt, or
    /// `None` when its record did not authenticate: one adapter read per
    /// waiter, however often the attempt polls.
    pub(super) dependency_auth: BTreeMap<(u64, u64), Option<Vec<u64>>>,
    /// Latest required-check read during failure classification; diagnostics only.
    pub(in crate::executor::automation::vcs) required_observation: Option<Value>,
    /// [model ranking §5.1] The task's recorded failures by cause.
    pub(in crate::executor::automation::vcs) failures: FailureLedger,
}

impl CheckRecovery {
    pub(in crate::executor::automation::vcs) fn before(
        deadline_ms: u64,
        max_base_ci_cycles: u64,
    ) -> Self {
        Self {
            max_base_ci_cycles,
            deadline_ms,
            ..Default::default()
        }
    }

    /// The actions this attempt took, for the landing's completion evidence.
    pub(in crate::executor::automation::vcs) fn evidence(&self) -> Option<Value> {
        (!self.actions.is_empty()).then(|| json!(self.actions))
    }
}

/// What the landing does next about its failed checks.
pub(in crate::executor::automation::vcs) enum CheckRecoveryStep {
    /// The failed jobs were rerun or the branch updated; read the pull
    /// request again. `answered` is `true` when the provider answered the
    /// write request and `false` when the request failed with an unknown
    /// outcome.
    Acted { answered: bool },
    /// Every failed job was already acted on; keep waiting.
    Wait,
    /// A base-suspect failure waits without authorizing candidate recovery.
    WaitForBase(String),
    /// A reserved rerun is still being observed on the candidate.
    WaitForCandidateRerun(String),
    /// A base-suspect failure spent its observation budget with the base's
    /// own result still missing: hold in review for that result, with this
    /// evidence. Nothing is repaired or rerun, so it is a designed wait, not a
    /// failure.
    HoldForBase(String),
    /// Stop for the one automatic repair, with this evidence.
    Repair(String),
    /// [ORB-16890] Stop so the owner returns the task to the backlog for its
    /// next run to repair the candidate, with this evidence. The landing run
    /// is held, not failed.
    Requeue(String),
    /// Stop in review and fail the run, with this evidence. A status that
    /// reports no head or number has no jobs to read, so it fails here too. A
    /// designed stay on a readable head — unclassified, inconclusive, or a
    /// transient failure the rerun planner will not run again — is
    /// [`Self::HoldInReview`].
    Stop(String),
    /// The candidate stays in review and the run is held, not failed.
    /// Unclassified evidence, inconclusive evidence, and a transient failure
    /// that already used its one rerun are designed stays: nothing is
    /// repaired, rerun, or updated.
    HoldInReview(String),
    /// The provider rate-limited a job or log read: wait for its reset and
    /// read again, without classifying around the missing evidence.
    ReadDeferred(ThrottledRead),
    /// No readable failed-job log decided the failure: back off and read again,
    /// then retain a waiting gate if the bounded reads still fail.
    LogsUnavailable(String),
}

/// The names of the checks the rollup reports failed, with their workflow.
pub(in crate::executor::automation::vcs) fn failed_checks(
    status: &PullRequestStatus,
) -> Vec<(Option<String>, String)> {
    status
        .status_checks
        .iter()
        .flatten()
        .filter(|check| {
            check.state == Some(CheckState::Failed) || check.owed_state == Some(CheckState::Failed)
        })
        .filter_map(|check| Some((check.workflow_name.clone(), check.name.clone()?)))
        .collect()
}
