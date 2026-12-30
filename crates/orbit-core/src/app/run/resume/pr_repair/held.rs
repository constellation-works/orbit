//! Held delivery leaves an out-of-run pass hands back [ORB-23809].
//!
//! A delivery leaf that ends `held` with a typed delivery refusal leaves its
//! task in `review` and its pull request open. For the refusals a fresh forge
//! read can clear ([`handed_back_hold`]), an `--auto-fix` drain pass (or the
//! dashboard's Fix PR) hands the task back to the leaf's completion step, the
//! same resume a failed, timed-out or interrupted leaf gets. Every other hold
//! keeps its own documented next step, except an auto-fix stop whose
//! published head subsequently reports green required checks, and an admitted
//! check repair whose `step_failure_recovery` failed without publishing
//! ([`unrepaired_check_repair`]), which leaves the pull request's unspent
//! auto-fix budget usable on a later attempt.
//!
//! The hand-backs of one held lineage are bounded without the pull request's
//! repair ledger, which they never spend:
//!
//! - **backoff**: a drain pass hands a held leaf back only
//!   [`held_backoff`] after the leaf ended: [`HELD_BACKOFF_BASE`], doubled for
//!   each earlier hand-back of the same pull request for the same hold code;
//! - **ceiling**: at most [`HELD_HANDBACK_CEILING`] hand-backs per pull
//!   request, head and hold code. A lineage that keeps holding for the same
//!   reason on the same head is then left to an operator, and the pass
//!   reports it under the hold code.

use chrono::{DateTime, Utc};
use orbit_common::process::exponential_backoff_duration;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    DeliveryRefusal, HeldStepCause, JobRun, JobRunState, PrLedgerError,
    pr_auto_fix_out_of_run_starts,
};
use std::time::Duration;

/// Hand-backs of one pull request, head and hold code before the pass leaves
/// the held lineage to an operator.
pub(super) const HELD_HANDBACK_CEILING: usize = 3;

/// The wait after a held leaf ended before its first hand-back; each earlier
/// hand-back of the same pull request for the same hold code doubles it.
pub(super) const HELD_BACKOFF_BASE: Duration = Duration::from_secs(300);

/// The delivery refusals a fresh forge read can clear, so completion is
/// handed the pull request again. Each other refusal names its own next step
/// (an operator decision, a new head or a new delivery attempt), the clock or
/// orphan adoption resumes it, or it carries no pull request; the decision
/// per code is recorded in the out-of-run auto-fix design's decisions.
///
/// [`DeliveryRefusal::CheckRunsAbsent`] is in this set [ORB-24457]. The
/// auto-fix pass still withholds the hand-back, without spending the
/// ceiling, while the published head, or a head produced by an Orbit-audited
/// clean base refresh of it, reports no pending or passed required check and
/// the forge has not positively confirmed that no checks are required. A
/// blocker is handled through the repair ledger instead.
pub(crate) fn handed_back_hold(refusal: DeliveryRefusal) -> bool {
    match refusal {
        DeliveryRefusal::CheckEvidenceInconclusive
        | DeliveryRefusal::RunnerOrNetwork
        | DeliveryRefusal::CompletionBudgetExpired
        | DeliveryRefusal::EvidenceStale
        | DeliveryRefusal::RequirementsUnsatisfied
        | DeliveryRefusal::BaseChecksPending
        | DeliveryRefusal::ForgeObservationUnavailable
        | DeliveryRefusal::CheckRunsAbsent => true,
        DeliveryRefusal::HeadChanged
        | DeliveryRefusal::RepairDispatched
        | DeliveryRefusal::PullRequestDraft
        | DeliveryRefusal::PullRequestClosed
        | DeliveryRefusal::TaskNotPromotable
        | DeliveryRefusal::LandingConflict
        | DeliveryRefusal::CompletionConflict
        // A completion.hold rule keeps the task in review for a person to approve.
        | DeliveryRefusal::CompletionHeld
        // The owner landing carries these on after the waiting gate clears.
        | DeliveryRefusal::TaskHeld
        | DeliveryRefusal::CandidateRerunPending
        // The forge already has a merge in flight. Handing this back to
        // completion would not be the owner landing, and the next step is to
        // read the pull request, not to send another merge.
        | DeliveryRefusal::MergeInProgress
        // Quota recovery has its own owner-drain admission after the reset.
        | DeliveryRefusal::MergeQuotaUnsent
        | DeliveryRefusal::BaseChaseExhausted
        | DeliveryRefusal::OriginUnavailable
        | DeliveryRefusal::DependencyNotDelivered
        | DeliveryRefusal::CheckRepairActivityAbsent
        | DeliveryRefusal::ReviewBudgetExhausted
        | DeliveryRefusal::VisualNotEstablished
        | DeliveryRefusal::VisualReviewUnresolved
        // The claim already ended. Resuming this hold would land a revoked handoff.
        | DeliveryRefusal::LandingRepairRequeue
        // The operator inspects explicit source repair or discards the candidate.
        | DeliveryRefusal::SourceRepairDecision
        // The operator inspects the retained branch or worktree before retrying setup.
        | DeliveryRefusal::StaleBranch
        | DeliveryRefusal::NoDiffExpectedChanged => false,
    }
}

/// The typed delivery refusal `run` ended `held` with, read from its last
/// step's diagnostic code; `None` for a run that is not held or whose hold
/// is not a delivery refusal. `run` must carry its steps.
pub(crate) fn held_refusal(run: &JobRun) -> Option<DeliveryRefusal> {
    if run.state != JobRunState::Held {
        return None;
    }
    run.steps
        .last()
        .and_then(|step| step.error_code.as_deref())
        .and_then(DeliveryRefusal::from_error_code)
}

/// How long after a held leaf ended the next hand-back for `code` waits,
/// given the pull request's history. An unreadable hand-back record is an
/// error, never one fewer hand-back.
pub(super) fn held_backoff(
    history: &[TaskHistoryEntry],
    pr_number: &str,
    code: &str,
) -> Result<Duration, PrLedgerError> {
    let earlier = pr_auto_fix_out_of_run_starts(history, pr_number)?
        .iter()
        .filter(|start| start.hold_code.as_deref() == Some(code))
        .count()
        .min(HELD_HANDBACK_CEILING);
    Ok(exponential_backoff_duration(
        HELD_BACKOFF_BASE,
        earlier as u32,
        Duration::MAX,
    ))
}

/// When a held leaf that ended at `finished_at` may next be handed back, or
/// `None` when it may be now.
pub(super) fn held_backoff_until(
    finished_at: Option<DateTime<Utc>>,
    backoff: Duration,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let until = finished_at? + chrono::Duration::from_std(backoff).ok()?;
    (until > now).then_some(until)
}

/// How many times the pull request was handed back on `head_sha` for `code`.
/// An unreadable hand-back record is an error, never one fewer hand-back.
pub(super) fn held_handbacks(
    history: &[TaskHistoryEntry],
    pr_number: &str,
    head_sha: &str,
    code: &str,
) -> Result<usize, PrLedgerError> {
    Ok(pr_auto_fix_out_of_run_starts(history, pr_number)?
        .iter()
        .filter(|start| start.head_sha == head_sha && start.hold_code.as_deref() == Some(code))
        .count())
}

/// Prefer the producer's decision even if the diagnostic mentions another hold.
fn held_cause(run: &JobRun) -> Option<HeldStepCause> {
    let step = run.steps.last()?;
    step.held_cause
        .clone()
        .or_else(|| legacy_held_cause(step.error_message.as_deref()?))
}

/// Older steps only recorded the handoff in their diagnostic. A marker in
/// the original error appended after recovery belongs to the earlier attempt.
// compat-until: 2027-01-16 (2a22a2c41d, ORB-37307)
fn legacy_held_cause(message: &str) -> Option<HeldStepCause> {
    const AUTO_FIX_STOP_DIAGNOSTIC: &str = "auto_fix_stopped:";
    if message.contains(AUTO_FIX_STOP_DIAGNOSTIC) {
        return Some(HeldStepCause::AutoFixStopped);
    }
    (orbit_types::workflow::is_pr_auto_fix_check_repair(message)
        && message
            .split_once(orbit_types::workflow::PR_AUTO_FIX_CHECK_REPAIR_MARKER)
            .is_some_and(|(prefix, _)| !prefix.contains("; original error before recovery:")))
    .then_some(HeldStepCause::UnrepairedCheckRepair)
}

/// Reconsider a stopped auto-fix once checks turn green. Base chase and
/// hand-back holds have their own recovery paths.
pub(crate) fn auto_fix_stopped(run: &JobRun) -> bool {
    let Some(refusal) = held_refusal(run) else {
        return false;
    };
    refusal != DeliveryRefusal::BaseChaseExhausted
        && !handed_back_hold(refusal)
        && held_cause(run) == Some(HeldStepCause::AutoFixStopped)
}

/// A stale required-checks answer stopped auto-fix on a published head.
pub(crate) fn stale_check_answer_hold(run: &JobRun) -> bool {
    held_refusal(run) == Some(DeliveryRefusal::CheckEvidenceInconclusive)
        && held_cause(run) == Some(HeldStepCause::AutoFixStopped)
}

/// Recovery ran without repairing the head. Unspent auto-fix budget
/// remains available on a later run.
pub(crate) fn unrepaired_check_repair(run: &JobRun) -> bool {
    held_refusal(run) == Some(DeliveryRefusal::RepairDispatched)
        && held_cause(run) == Some(HeldStepCause::UnrepairedCheckRepair)
}
