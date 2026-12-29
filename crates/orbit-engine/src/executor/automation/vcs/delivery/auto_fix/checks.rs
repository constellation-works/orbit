use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::{
    DeliveryRefusal, PrAutoFixBaseRed, PrAutoFixBlocker, PrAutoFixHeadFailure,
    pr_auto_fix_no_edit_reruns,
};
use serde_json::Value;
use std::path::Path;

use super::{admission, ledger, verdict};
use crate::context::RuntimeHostRunSettings;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::{PrBase, PrBaseError, resolve_pr_base};
use crate::executor::automation::vcs::checks;
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::checks::{
    BaseComparison, BaseTipOutcome, BaseTipQuery, CheckReadGap, CiRerunPlanInputs, CiRerunStep,
    DeferredLogRead, HeadCheckEvidence, HeadCheckRead, RerunLanding, UnmovedRedBase,
    dependency_base, head_check_evidence, request_no_edit_repair_rerun, unmoved_red_base,
};
use crate::executor::automation::vcs::operations::process::carry_read_hold;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, read_required_checks,
};

/// The pinned pull request an `--auto-fix` watcher reads: its admission,
/// step input, checkout, number and observed status.
#[derive(Clone, Copy)]
pub(in crate::executor::automation::vcs::delivery) struct AutoFixPull<'a> {
    pub(in crate::executor::automation::vcs::delivery) auto_fix: &'a admission::AutoFix,
    pub(in crate::executor::automation::vcs::delivery) input: &'a Value,
    pub(in crate::executor::automation::vcs::delivery) workspace_path: &'a str,
    pub(in crate::executor::automation::vcs::delivery) pr_number: &'a str,
    pub(in crate::executor::automation::vcs::delivery) status: &'a PullRequestStatus,
}

/// What the shared CI retry decided for this poll.
pub(in crate::executor::automation::vcs::delivery) enum CiRerunRecovery {
    /// Infrastructure pacing holds independently of the planner evidence deadline.
    BackingOff(String),
    /// The planner holds for the named reason. The caller bounds the hold:
    /// past its deadline the failure goes to the repair path.
    Waiting(String),
    ReservedWaiting(String),
    /// A rerun was reserved and sent on this poll. Do not admit a repair.
    Retried,
    /// The failure is not a CI retry. The caller may repair it.
    NotEligible,
    /// Required-check policy could not authorize recovery.
    RequiredStop(OrbitError),
    /// The retry budget is spent on stopped jobs or logged infrastructure
    /// failures. The reason names the hold. Do not admit a repair.
    Stopped(String),
    /// The no-edit repair's rerun failed again, or its one rerun budget is
    /// already spent; hold with the named typed delivery refusal instead of
    /// failing.
    Held {
        refusal: DeliveryRefusal,
        reason: String,
    },
    /// [ORB-26860] The no-edit repair's one rerun on the unchanged head
    /// failed again, for the named reason. The caller holds as
    /// `RepairDispatched` unless the failure is base-inherited and the head's
    /// one base refresh runs.
    NoEditRerunFailed(String),
}

/// What reading the failed checks on the pinned head decided.
pub(in crate::executor::automation::vcs::delivery) enum CheckRepair {
    /// The hand-off failure once admitted, or the stop.
    Ended(OrbitError),
    /// The provider throttled a failed job's log read. Nothing was admitted
    /// and no budget was spent.
    ReadDeferred(DeferredLogRead),
}

/// The required failures on a head, with the head-bound read naming them.
type RequiredFailures = (Vec<(Option<String>, String)>, RequiredChecks);

/// A refusal of [`required_failures`], with the hold it deserves when the
/// evidence is inconclusive rather than a verdict on the pull request.
pub(super) struct RequiredFailuresStop {
    pub(super) reason: String,
    hold: Option<DeliveryRefusal>,
    cause: Option<Box<OrbitError>>,
}

impl RequiredFailuresStop {
    fn held(refusal: DeliveryRefusal, reason: String) -> Self {
        Self {
            reason,
            hold: Some(refusal),
            cause: None,
        }
    }

    /// Whether the required-check policy itself went unread. No other
    /// recovery path can answer that, so it ends a completion poll, held
    /// unless the provider refused the caller's permission or credential. A
    /// verdict on a policy that was read leaves the caller's own recovery to
    /// run.
    pub(super) fn is_unread_policy(&self) -> bool {
        self.cause.is_some()
    }

    /// The stop for `pr_number`: a typed hold when the evidence is
    /// inconclusive, an ordinary stop otherwise.
    pub(super) fn into_error(self, pr_number: &str) -> OrbitError {
        let error = verdict::stopped(pr_number, &self.reason);
        match self.hold {
            Some(refusal) if self.cause.is_some() => {
                let throttle = self
                    .cause
                    .as_deref()
                    .and_then(OrbitError::private_vcs_failure)
                    .and_then(|failure| failure.read_throttle.as_ref());
                if throttle
                    .and_then(|throttle| throttle.local_core_hold.as_ref())
                    .is_some()
                {
                    carry_read_hold(throttle, error, refusal)
                } else {
                    verdict::hold_auto_fix_stop(error, refusal)
                }
            }
            Some(refusal) => verdict::hold_auto_fix_stop(error, refusal),
            None => error,
        }
    }

    /// The stop as base evidence: an unread policy ends the poll, anything
    /// else is evidence this comparison could not gather.
    fn into_gap(self, pr_number: &str) -> RequiredCheckGap {
        if self.is_unread_policy() {
            RequiredCheckGap::Stop(self.into_error(pr_number))
        } else {
            RequiredCheckGap::Read(CheckReadGap::Unavailable(self.reason))
        }
    }
}

/// Why the red-base wait gave no answer on this poll.
pub(in crate::executor::automation::vcs::delivery) enum RedBaseWaitError {
    Stop(OrbitError),
    Deferred(Box<DeferredLogRead>),
}

/// A policy stop or a gap in the later base evidence.
pub(in crate::executor::automation::vcs::delivery) enum RequiredCheckGap {
    Stop(OrbitError),
    Read(CheckReadGap),
}

impl From<String> for RequiredCheckGap {
    fn from(reason: String) -> Self {
        Self::Read(CheckReadGap::Unavailable(reason))
    }
}

/// A required failure the base's own job already fails the same way, while
/// the base branch has not moved past that commit, or has moved to a commit
/// that cannot prove yet whether the base fixed it: its same job has not
/// concluded, did not run to a result, or cannot be read. A running job on the
/// tip does not hold once an older commit proves the repair (see
/// [`checks::base_tip_check_evidence`]).
///
/// `Some` names the reason and the record of the hold. It waits for the base
/// and spends no repair attempt; the next poll evaluates it again. `None`
/// keeps the ordinary repair path, including a candidate-caused failure and a
/// moved tip whose same jobs ran to success or failure. Only required failures
/// take part in the hold.
///
/// Git state or evidence this classification could not read (a base that
/// cannot be resolved, a head object that is not local, an unreadable job or
/// log) is not itself a red base. It holds only when an earlier poll already
/// recorded this head's failure as inherited (`pr_auto_fix_base_red`): a
/// read gap must not turn that recorded inheritance into a repair.
pub(in crate::executor::automation::vcs::delivery) fn red_base_wait<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    pull: AutoFixPull<'_>,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<(String, PrAutoFixBaseRed)>, RedBaseWaitError> {
    let AutoFixPull {
        auto_fix,
        input,
        workspace_path,
        pr_number,
        status,
    } = pull;
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(None);
    };
    // Check the current base before consulting fork-point evidence. A red
    // tip with the same signature remains a hold even after the base moved;
    // a recorded hold ends when that tip proves the failed checks green.
    match base_tip_checks(host, pull, failed, deadline_ms) {
        Ok(Some(evidence)) => {
            if let Some(record) = evidence.red_record() {
                return Ok(Some((evidence.base_red_reason(), record)));
            }
            if recorded_base_red(host, auto_fix, head) {
                return Ok(None);
            }
        }
        Err(RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
            return Err(RedBaseWaitError::Deferred(deferred));
        }
        Err(RequiredCheckGap::Stop(error)) => return Err(RedBaseWaitError::Stop(error)),
        _ => {}
    }
    let held = |reason: String, red_base: Option<String>| {
        let mut record = PrAutoFixBaseRed::for_failed_head(head.to_string(), reason.clone());
        record.red_base = red_base;
        (reason, record)
    };
    match evaluate_red_base(
        host,
        input,
        workspace_path,
        pr_number,
        head,
        failed,
        deadline_ms,
    ) {
        Ok(hold) => Ok(hold.map(|UnmovedRedBase { reason, red_base }| held(reason, red_base))),
        Err(RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
            Err(RedBaseWaitError::Deferred(deferred))
        }
        Err(RequiredCheckGap::Stop(error)) => Err(RedBaseWaitError::Stop(error)),
        Err(RequiredCheckGap::Read(CheckReadGap::Unavailable(gap))) => Ok(recorded_base_red(
            host, auto_fix, head,
        )
        .then(|| {
            tracing::warn!(pr_number, head, %gap, "auto-fix kept the recorded base_red hold");
            held(
                format!(
                    "base_red: head {head} was recorded failing as its base does, and this poll \
                 could not read the base evidence again, so no repair agent runs on this poll"
                ),
                recorded_red_commits(host, auto_fix, head).and_then(|mut red| red.pop()),
            )
        })),
    }
}

/// [`red_base_wait`]'s reading: `Ok(Some)` holds, `Ok(None)` does not, and
/// `Err` names what could not be read.
// Same immutable observation context as red_base_wait; no new budget is inferred.
fn evaluate_red_base<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &str,
    pr_number: &str,
    head: &str,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<UnmovedRedBase>, RequiredCheckGap> {
    // [ORB-16416] An optional failure that no job answers would otherwise
    // switch the hold off for a required inherited failure beside it.
    let (failed, _) = required_failures(host, workspace_path, pr_number, head, failed)
        .map_err(|stop| stop.into_gap(pr_number))?;
    let base_name =
        input_string_field(input, "base").ok_or_else(|| "the input names no base".to_string())?;
    let workspace = Path::new(workspace_path);
    let PrBase {
        fork_point: base,
        branch,
        tip,
    } = resolve_base(host, workspace, input, &base_name, Some(head))
        .map_err(|error| error.to_string())?;
    let base = base.as_deref().unwrap_or_default();
    unmoved_red_base(
        BaseComparison {
            host,
            workspace,
            head,
            base,
            base_branch: &branch,
            moved_tip: (tip != base).then_some(tip.as_str()),
            deadline_ms,
            base_jobs: None,
            tip_jobs: None,
        },
        &failed,
    )
    .map_err(RequiredCheckGap::Read)
}

/// Recover CI through the same durable retry planner as claimed landing.
pub(in crate::executor::automation::vcs::delivery) fn recover_ci_rerun<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    pull: AutoFixPull<'_>,
    deadline_ms: u64,
    allow_unreadable_log_rerun: bool,
    observation: &mut Option<CiRerunDiagnostic>,
) -> Result<CiRerunRecovery, OrbitError> {
    let AutoFixPull {
        auto_fix,
        input,
        workspace_path,
        pr_number,
        status,
    } = pull;
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(CiRerunRecovery::NotEligible);
    };
    // Missing source bindings leave prerequisite recovery's existing read
    // order and typed deadline holds intact; they cannot authorize this plan.
    let Some(base_name) = input_string_field(input, "base") else {
        return Ok(CiRerunRecovery::NotEligible);
    };
    if status.head_branch.is_none() {
        return Ok(CiRerunRecovery::NotEligible);
    }
    let failed = checks::failed_checks(status);
    if failed.is_empty() {
        return Ok(CiRerunRecovery::NotEligible);
    }
    let (failed, _) = match required_failures(host, workspace_path, pr_number, head, &failed) {
        Ok(value) => value,
        Err(stop) if stop.is_unread_policy() => {
            return Ok(CiRerunRecovery::RequiredStop(stop.into_error(pr_number)));
        }
        Err(_) => return Ok(CiRerunRecovery::NotEligible),
    };
    let workspace = Path::new(workspace_path);
    let PrBase {
        fork_point: base,
        branch,
        tip,
    } = resolve_base(host, workspace, input, &base_name, Some(head))
        .map_err(|error| OrbitError::Execution(error.to_string()))?;
    // A repair that made no edit already spent its auto-fix attempt for this
    // head. Rerun its failed checks once on the unchanged head instead of
    // admitting another repair. A recorded rerun send is not itself a rerun
    // result: the planner below keeps observing the original attempt (and an
    // ambiguous send reply) and stops only on a later authenticated failed
    // attempt.
    let no_edit_repair = match no_edit_repair_recorded(host, auto_fix, pr_number, head) {
        Ok(recorded) => recorded,
        // The caller takes a planner error as missing check evidence and goes
        // on to admit a repair, so an unreadable ledger stops here instead.
        Err(error) => return Ok(CiRerunRecovery::Stopped(error.to_string())),
    };
    if no_edit_repair {
        match checks::request_no_edit_repair_rerun(
            host,
            RerunLanding {
                workspace,
                tasks: &auto_fix.task_ids,
                status,
                base: base.as_deref().unwrap_or_default(),
                base_branch: &branch,
                deadline_ms,
            },
            &failed,
            false,
        )? {
            CiRerunStep::Backoff(reason) => {
                return Ok(CiRerunRecovery::BackingOff(reason));
            }
            CiRerunStep::ReservedWait(reason) => {
                return Ok(CiRerunRecovery::ReservedWaiting(reason));
            }
            CiRerunStep::Wait(reason) | CiRerunStep::Unreadable(reason) => {
                return Ok(CiRerunRecovery::Waiting(reason));
            }
            CiRerunStep::Acted { .. } => {
                return Ok(CiRerunRecovery::Retried);
            }
            // The repair was already admitted and its one rerun is already
            // spent (legacy CI history or an exhausted classification). That
            // proves no rerun result, so it is a typed hold, not a failed
            // retry and not a generic stop that finalizes the run as failed.
            CiRerunStep::BudgetSpent(reason) => {
                return Ok(CiRerunRecovery::Held {
                    refusal: DeliveryRefusal::RepairDispatched,
                    reason,
                });
            }
            CiRerunStep::SendFailed(reason) => {
                return Ok(CiRerunRecovery::Stopped(reason));
            }
            // [ORB-26860] The completion decides whether this failure is
            // base-inherited and refreshes the head once, or holds.
            CiRerunStep::NoEditRerunFailed(reason) => {
                return Ok(CiRerunRecovery::NoEditRerunFailed(reason));
            }
            CiRerunStep::NotEligible => {}
        }
    }
    match checks::plan_ci_rerun(
        host,
        CiRerunPlanInputs {
            workspace,
            tasks: &auto_fix.task_ids,
            handoff: None,
            status,
            failed: &failed,
            base: base.as_deref().unwrap_or_default(),
            tip: &tip,
            base_branch: &branch,
            deadline_ms,
            classified: None,
            allow_unreadable_log_rerun,
        },
        &auto_fix.run_id,
        observation,
    )? {
        CiRerunStep::Backoff(reason) => Ok(CiRerunRecovery::BackingOff(reason)),
        CiRerunStep::NotEligible => Ok(CiRerunRecovery::NotEligible),
        CiRerunStep::ReservedWait(reason) => Ok(CiRerunRecovery::ReservedWaiting(reason)),
        CiRerunStep::Wait(reason) | CiRerunStep::Unreadable(reason) => {
            // The shared bounded journal retains this observation; the caller
            // records the hold on the task and bounds it.
            Ok(CiRerunRecovery::Waiting(reason))
        }
        CiRerunStep::Acted { .. } => Ok(CiRerunRecovery::Retried),
        CiRerunStep::BudgetSpent(reason) | CiRerunStep::SendFailed(reason) => {
            Ok(CiRerunRecovery::Stopped(reason))
        }
        CiRerunStep::NoEditRerunFailed(reason) => Ok(CiRerunRecovery::Held {
            refusal: DeliveryRefusal::RepairDispatched,
            reason,
        }),
    }
}

/// [ORB-27076] The failure of the no-edit repair's one rerun, read back for a
/// pull request the forge reports `DIRTY`. It sends and reserves nothing: a
/// head whose no-edit repair is not recorded, whose rerun was never reserved
/// or has not yet produced a later authenticated failed attempt, or whose
/// check evidence cannot be read, is `None` and keeps the ordinary conflict
/// route. An unreadable repair ledger is an error.
pub(in crate::executor::automation::vcs::delivery) fn failed_no_edit_rerun<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    auto_fix: &admission::AutoFix,
    input: &Value,
    workspace_path: &str,
    pr_number: &str,
    status: &PullRequestStatus,
    deadline_ms: u64,
) -> Result<Option<String>, OrbitError> {
    let (Some(head), Some(_), Some(base_name)) = (
        status.head_sha.as_deref(),
        status.head_branch.as_ref(),
        input_string_field(input, "base"),
    ) else {
        return Ok(None);
    };
    let recorded = no_edit_repair_recorded(host, auto_fix, pr_number, head)
        .map_err(|error| verdict::stopped(pr_number, &error.to_string()))?;
    if !recorded {
        return Ok(None);
    }
    let failed = checks::failed_checks(status);
    if failed.is_empty() {
        return Ok(None);
    }
    let (failed, _) = match required_failures(host, workspace_path, pr_number, head, &failed) {
        Ok(found) => found,
        Err(stop) if stop.is_unread_policy() => return Err(stop.into_error(pr_number)),
        Err(_) => return Ok(None),
    };
    let workspace = Path::new(workspace_path);
    let Ok(PrBase {
        fork_point: base,
        branch,
        ..
    }) = resolve_base(host, workspace, input, &base_name, Some(head))
    else {
        return Ok(None);
    };
    Ok(
        match request_no_edit_repair_rerun(
            host,
            RerunLanding {
                workspace,
                tasks: &auto_fix.task_ids,
                status,
                base: base.as_deref().unwrap_or_default(),
                base_branch: &branch,
                deadline_ms,
            },
            &failed,
            true,
        ) {
            Ok(CiRerunStep::NoEditRerunFailed(reason)) => Some(reason),
            Ok(_) => None,
            Err(error) => {
                tracing::debug!(
                    %error,
                    "no-edit rerun readback deferred to ordinary conflict handling"
                );
                None
            }
        },
    )
}

/// Whether a repair of `head` on a task this run watches ended with no
/// edit and no scope record. An unreadable ledger is an error: a repair it
/// may record must not be admitted again.
fn no_edit_repair_recorded<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    head: &str,
) -> Result<bool, OrbitError> {
    for task in &auto_fix.task_ids {
        let recorded = pr_auto_fix_no_edit_reruns(&host.get_task_history(task)?, pr_number)?;
        if recorded.iter().any(|record| record.head_sha == head) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether an earlier poll recorded `head`'s failure as inherited from the
/// base on a task this run watches. An unreadable history is no record.
fn recorded_base_red<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> bool {
    auto_fix.task_ids.iter().any(|task| {
        host.get_task_history(task).is_ok_and(|history| {
            history
                .iter()
                .filter_map(PrAutoFixBaseRed::from_entry)
                .any(|record| record.failed_head == head)
        })
    })
}

/// The base commits earlier polls recorded red for `head` on the tasks this
/// run watches, in record order; `None` when a history cannot be read.
pub(super) fn recorded_red_commits<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> Option<Vec<String>> {
    let mut commits = Vec::new();
    for task in &auto_fix.task_ids {
        for record in host
            .get_task_history(task)
            .ok()?
            .iter()
            .filter_map(PrAutoFixBaseRed::from_entry)
            .filter(|record| record.failed_head == head)
        {
            commits.extend(record.red_commits().into_iter().map(str::to_string));
        }
    }
    Some(commits)
}

/// Read the failed checks on the pinned head and admit their repair.
/// `deadline_ms` bounds the log reads by the completion's absolute deadline.
pub(in crate::executor::automation::vcs::delivery) fn repair_failed_checks<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    auto_fix: &admission::AutoFix,
    workspace_path: &str,
    pr_number: &str,
    status: &PullRequestStatus,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> CheckRepair {
    let Some(head_sha) = status.head_sha.as_deref() else {
        return CheckRepair::Ended(verdict::stopped(
            pr_number,
            "the pull request reported no head commit",
        ));
    };
    let (failed, required) =
        match required_failures(host, workspace_path, pr_number, head_sha, failed) {
            Ok(found) => found,
            Err(stop) => return CheckRepair::Ended(stop.into_error(pr_number)),
        };
    let accepted_base = dependency_base(
        host,
        Path::new(workspace_path),
        head_sha,
        status.base_branch.as_deref(),
    );
    let dependency_context = status.head_branch.as_deref().zip(accepted_base.as_deref());
    let (evidence, annotations, failures) = match head_check_evidence(
        host,
        HeadCheckRead {
            workspace: Path::new(workspace_path),
            tasks: &auto_fix.task_ids,
            pr: pr_number,
            head: head_sha,
            base_branch: status.base_branch.as_deref(),
            failed: &failed,
            required: &required,
            allow_suspect_repair: true,
            deadline_ms,
            dependency_context,
        },
    ) {
        HeadCheckEvidence::Repair {
            evidence,
            annotations,
            failures,
        } => (evidence, annotations, failures),
        HeadCheckEvidence::Stop(reason) => {
            return CheckRepair::Ended(verdict::stopped(pr_number, &reason));
        }
        HeadCheckEvidence::Infrastructure(reason) => {
            return CheckRepair::Ended(verdict::hold_auto_fix_stop(
                verdict::stopped(pr_number, &reason),
                DeliveryRefusal::RunnerOrNetwork,
            ));
        }
        HeadCheckEvidence::Inconclusive(reason) => {
            return CheckRepair::Ended(verdict::hold_auto_fix_stop(
                verdict::stopped(pr_number, &reason),
                DeliveryRefusal::CheckEvidenceInconclusive,
            ));
        }
        HeadCheckEvidence::WaitForBase(reason) => {
            return CheckRepair::Ended(verdict::hold_auto_fix_stop(
                verdict::stopped(pr_number, &reason),
                DeliveryRefusal::BaseChecksPending,
            ));
        }
        HeadCheckEvidence::ReadDeferred(deferred) => return CheckRepair::ReadDeferred(deferred),
    };
    if !annotations.is_empty()
        && let Err(error) =
            ledger::record_check_annotations(host, auto_fix, pr_number, head_sha, annotations)
    {
        return CheckRepair::Ended(verdict::stopped(
            pr_number,
            &format!("the check annotations a repair would rely on were not retained: {error}"),
        ));
    }
    CheckRepair::Ended(
        match admission::admit(
            host,
            auto_fix,
            pr_number,
            head_sha,
            PrAutoFixBlocker::FailedChecks,
        ) {
            Ok(attempt) => {
                // [ORB-25510] Keep the failure this repair was handed on the
                // task: a repair that does not fix the head holds the run in
                // run state only, while the task keeps its locks in review.
                if !failures.is_empty() {
                    let record = PrAutoFixHeadFailure {
                        pr_number: pr_number.to_string(),
                        failed_head: head_sha.to_string(),
                        base_branch: status.base_branch.clone(),
                        run_id: auto_fix.run_id.clone(),
                        checks: failures,
                    };
                    if let Err(error) = ledger::record_head_failure(host, auto_fix, &record) {
                        tracing::warn!(
                            pr_number,
                            head_sha,
                            "auto_fix: the repaired head's failure was not recorded: {error}"
                        );
                    }
                }
                verdict::check_repair_handoff(pr_number, head_sha, &attempt, &evidence)
            }
            Err(stop) => stop,
        },
    )
}

/// Resolve the current base for a hold or base-check observation.
pub(in crate::executor::automation::vcs::delivery) fn resolve_base<
    H: RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    workspace: &Path,
    input: &Value,
    base: &str,
    head: Option<&str>,
) -> Result<PrBase, PrBaseError> {
    resolve_pr_base(
        &host.run_settings().execution.delivery,
        workspace,
        input,
        base,
        head,
    )
}

/// Compare required failures with the current base tip before repair admission.
pub(in crate::executor::automation::vcs::delivery) fn base_tip_checks<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    pull: AutoFixPull<'_>,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<BaseTipOutcome>, RequiredCheckGap> {
    let AutoFixPull {
        auto_fix,
        input,
        workspace_path,
        pr_number,
        status,
    } = pull;
    let workspace = Path::new(workspace_path);
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(None);
    };
    let (failed, _) = required_failures(host, workspace_path, pr_number, head, failed)
        .map_err(|stop| stop.into_gap(pr_number))?;
    let Some(base) = input_string_field(input, "base") else {
        return Ok(None);
    };
    let Ok(PrBase { branch, tip, .. }) = resolve_base(host, workspace, input, &base, None) else {
        return Ok(None);
    };
    checks::base_tip_check_evidence(
        host,
        BaseTipQuery {
            workspace,
            head,
            base_branch: &branch,
            tip: &tip,
            failed: &failed,
            recorded_red: recorded_red_commits(host, auto_fix, head).as_deref(),
            deadline_ms,
        },
    )
    .map_err(RequiredCheckGap::Read)
}

/// The failed checks branch protection requires on `head_sha`. The rollup
/// does not say which checks are required, and a `BLOCKED` state can come
/// from a rule the rollup does not show, so an optional failure beside it
/// would otherwise read as the blocker. Nothing required failing, or an
/// answer that cannot show it, is a stop. The head-bound read is returned
/// with the failures, for the identities of the required checks.
pub(super) fn required_failures<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &str,
    pr_number: &str,
    head_sha: &str,
    failed: &[(Option<String>, String)],
) -> Result<RequiredFailures, RequiredFailuresStop> {
    let required =
        read_required_checks(host, Path::new(workspace_path), pr_number).map_err(|error| {
            let reason = format!("its required checks could not be read: {error}");
            let hold = match (&error, error.private_vcs_failure()) {
                (OrbitError::DeliveryRefused { refusal, .. }, _) => Some(*refusal),
                (_, Some(failure))
                    if failure.class == PrivateVcsFailureClass::TransientObservation
                        || failure.read_throttle.is_some() =>
                {
                    Some(DeliveryRefusal::ForgeObservationUnavailable)
                }
                // The provider refused the caller, which no later read changes.
                (_, Some(failure))
                    if matches!(
                        failure.class,
                        PrivateVcsFailureClass::Permission | PrivateVcsFailureClass::Credential
                    ) =>
                {
                    None
                }
                // An empty, truncated or unparsed answer says nothing about
                // the pull request [ORB-21412].
                _ => Some(DeliveryRefusal::CheckEvidenceInconclusive),
            };
            RequiredFailuresStop {
                reason,
                hold,
                cause: Some(Box::new(error)),
            }
        })?;
    if required.reported_head_sha.as_deref() == Some(head_sha) {
        // The forge still reports the pinned head, so there is no evidence of
        // a move. A rollup naming another commit is an inconsistent answer,
        // which a fresh read can clear.
        if required.head_sha != head_sha {
            return Err(RequiredFailuresStop::held(
                DeliveryRefusal::CheckEvidenceInconclusive,
                format!(
                    "its required checks were read on commit {} while the pull request still \
                     reports head {head_sha}; no repair is admitted",
                    required.head_sha
                ),
            ));
        }
    } else {
        return Err(RequiredFailuresStop::held(
            DeliveryRefusal::HeadChanged,
            format!(
                "its required checks were read on head {} rather than {head_sha}",
                required
                    .reported_head_sha
                    .as_deref()
                    .unwrap_or(&required.head_sha)
            ),
        ));
    }
    if required.checks.iter().any(|check| {
        check.state != Some(CheckState::Passed) && check.state != Some(CheckState::Failed)
    }) {
        return Err(RequiredFailuresStop::held(
            DeliveryRefusal::CheckEvidenceInconclusive,
            "its required checks have not all concluded; no repair is admitted".into(),
        ));
    }
    let optional_failed = failed
        .iter()
        .filter(|(workflow, name)| !required.requires(workflow.as_deref(), name))
        .map(
            |(workflow, name)| match workflow.as_deref().filter(|w| !w.is_empty()) {
                Some(workflow) => format!("{workflow} / {name}"),
                None => name.clone(),
            },
        )
        .collect::<Vec<_>>();
    let mut failed = failed
        .iter()
        .filter(|(workflow, name)| required.requires(workflow.as_deref(), name))
        .cloned()
        .collect::<Vec<_>>();
    // The policy read is newer than the status rollup. Include failures that
    // concluded between those reads, so a settled sibling cannot be omitted.
    for check in required
        .checks
        .iter()
        .filter(|check| check.state == Some(CheckState::Failed))
    {
        if let Some(name) = &check.name {
            let identity = (check.workflow_name.clone(), name.clone());
            if !failed.iter().any(|(workflow, failed_name)| {
                failed_name == name && (workflow.is_none() || workflow == &check.workflow_name)
            }) {
                failed.push(identity);
            }
        }
    }
    if failed.is_empty() {
        let unpassed_required = required
            .checks
            .iter()
            .filter(|check| {
                check.state == Some(CheckState::Passed)
                    && check.owed_state != Some(CheckState::Passed)
            })
            .map(|check| {
                let conclusion = check.unpassed_conclusion().unwrap_or("non-success");
                let proof = if required.never_failed(check) {
                    "accepted by branch protection with no prior failure on this head, no explicit passing run"
                } else {
                    "no passing run on this head; prior failure or incomplete check history"
                };
                format!("{} ({conclusion}: {proof})", check.display_name())
            })
            .collect::<Vec<_>>();
        let reason = if unpassed_required.is_empty() {
            "only optional checks failed; the merge is blocked by something else".into()
        } else {
            let skipped = unpassed_required.join(", ");
            if optional_failed.is_empty() {
                format!(
                    "no required check failed on the auto_fix check-repair route, but required \
                     check(s) completed without an explicit passing run: {skipped}"
                )
            } else {
                let optional = optional_failed.join(", ");
                format!(
                    "no required check failed on the auto_fix check-repair route, but required \
                     check(s) completed without an explicit passing run: {skipped}; \
                     optional check failure(s) ({optional}) did not cause this refusal"
                )
            }
        };
        return Err(RequiredFailuresStop {
            reason,
            hold: None,
            cause: None,
        });
    }
    Ok((failed, required))
}
