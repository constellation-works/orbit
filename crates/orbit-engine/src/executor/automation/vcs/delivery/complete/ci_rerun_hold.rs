//! [ORB-20771] Bounds and records the shared CI rerun planner's holds in an
//! owner-run completion.
//!
//! A planner hold spends no repair attempt, so without a deadline a red pull
//! request could poll silently until the completion budget ran out. Each hold
//! is recorded on the owning tasks once per head and reason. Past
//! [`CI_RERUN_HOLD_SECONDS`] on one head, or on the completion's last poll,
//! the hold expires: the failed checks go to the ordinary repair path, whose
//! own base and evidence gates admit a repair or stop with a reason.
//!
//! [`CiRerunHold::recover`] drives one poll's planner run, or the no-edit
//! rerun's failure and its one base-inherited refresh [ORB-26860], into a
//! hold transition.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::json;
use std::ops::ControlFlow;

use super::poll::context::PollContext;
use super::poll::state::RefreshState;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::delivery::auto_fix::{
    AutoFix, CiRerunRecovery, InheritedRefresh, hold_auto_fix_stop, record_base_path,
    recover_ci_rerun, refresh_inherited_failure, stopped,
};
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;

/// How long one head may hold on the CI rerun planner before its failed
/// checks go to the repair path.
pub(super) const CI_RERUN_HOLD_SECONDS: u64 = 15 * 60;

/// Task event recording a planner hold and its reason.
pub(super) const CI_RERUN_HOLD_EVENT: &str = "pr_auto_fix_ci_rerun_hold";

/// Task event recording that a planner hold expired into the repair path.
pub(super) const CI_RERUN_HOLD_EXPIRED_EVENT: &str = "pr_auto_fix_ci_rerun_hold_expired";

/// The head the planner holds on, the waited second the hold began, and
/// whether its expiry was recorded.
#[derive(Default)]
pub(super) struct CiRerunHold {
    current: Option<(String, u64, bool)>,
}

impl CiRerunHold {
    /// Forget the hold: the planner acted or did not hold on this poll.
    pub(super) fn clear(&mut self) {
        self.current = None;
    }

    /// The single hold transition point, keyed by planner and read outcome:
    /// clear on a defined set of outcomes, keep across deferred reads.
    pub(super) fn apply_recovery<H: RunLifecycle + ?Sized>(
        &mut self,
        host: &H,
        auto_fix: &AutoFix,
        head: Option<&str>,
        outcome: CiRerunRecoveryOutcome<'_>,
        waited_seconds: u64,
        last_poll: bool,
    ) -> Result<CiRerunHoldStep, OrbitError> {
        Ok(match outcome {
            CiRerunRecoveryOutcome::BackingOff(reason) => {
                self.clear();
                tracing::debug!(reason, "waiting for infrastructure CI backoff");
                CiRerunHoldStep::Hold(true)
            }
            CiRerunRecoveryOutcome::Waiting(reason) => CiRerunHoldStep::Hold(self.still_holds(
                host,
                auto_fix,
                head,
                reason,
                waited_seconds,
                last_poll,
            )?),
            CiRerunRecoveryOutcome::Retried => {
                self.clear();
                CiRerunHoldStep::Hold(true)
            }
            CiRerunRecoveryOutcome::NotEligible | CiRerunRecoveryOutcome::ReadFailed => {
                self.clear();
                CiRerunHoldStep::Hold(false)
            }
            CiRerunRecoveryOutcome::Stopped(reason) => {
                self.clear();
                CiRerunHoldStep::Stop(reason.to_owned())
            }
            CiRerunRecoveryOutcome::Held { refusal, reason } => {
                self.clear();
                CiRerunHoldStep::HoldRefused {
                    refusal,
                    reason: reason.to_owned(),
                }
            }
            CiRerunRecoveryOutcome::ThrottledReadDeferred => CiRerunHoldStep::PreserveHold,
        })
    }

    /// Record the planner's hold and say whether it still holds this poll.
    /// `false` means it expired and the failed checks go to the repair path.
    /// A hold is recorded when it begins on a head and when it expires, so a
    /// reason that changes between polls cannot flood task history.
    pub(super) fn still_holds<H: RunLifecycle + ?Sized>(
        &mut self,
        host: &H,
        auto_fix: &AutoFix,
        head: Option<&str>,
        reason: &str,
        waited_seconds: u64,
        last_poll: bool,
    ) -> Result<bool, OrbitError> {
        let head = head.unwrap_or_default();
        let note = json!({
            "head": head,
            "reason": reason,
            "limit_seconds": CI_RERUN_HOLD_SECONDS,
        });
        let (since, expired) = match &mut self.current {
            Some((held, since, expired)) if held == head => (*since, expired),
            current => {
                record_base_path(host, auto_fix, CI_RERUN_HOLD_EVENT, &note)?;
                let (_, since, expired) = current.insert((head.to_owned(), waited_seconds, false));
                (*since, expired)
            }
        };
        if waited_seconds.saturating_sub(since) < CI_RERUN_HOLD_SECONDS && !last_poll {
            return Ok(true);
        }
        if !*expired {
            record_base_path(host, auto_fix, CI_RERUN_HOLD_EXPIRED_EVENT, &note)?;
            *expired = true;
        }
        Ok(false)
    }

    /// Run the CI rerun planner, or take the no-edit rerun's failure, and
    /// advance the hold. `Break` repolls; `Continue` carries whether the
    /// hold waits.
    pub(super) fn recover<H>(
        &mut self,
        context: &PollContext<'_, '_, H>,
        diagnostic: &mut Option<CiRerunDiagnostic>,
        refresh: &mut RefreshState,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        conflict_rerun_failure: Option<String>,
    ) -> Result<ControlFlow<(), bool>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
    {
        let (scope, budget) = (context.scope, context.budget);
        let retry = match conflict_rerun_failure {
            Some(reason) => Ok(CiRerunRecovery::NoEditRerunFailed(reason)),
            None => recover_ci_rerun(
                scope.host,
                scope.pull(auto_fix, status),
                budget.deadline_ms,
                true,
                diagnostic,
            ),
        };
        let retry = match retry {
            Ok(CiRerunRecovery::RequiredStop(error)) => return Err(error),
            other => other,
        };
        let waited_seconds = budget.waited_seconds;
        let last_poll = budget.last_poll();
        let held_reason: String;
        let outcome = match &retry {
            Ok(CiRerunRecovery::BackingOff(reason)) => {
                CiRerunRecoveryOutcome::BackingOff(reason.as_str())
            }
            Ok(CiRerunRecovery::Waiting(reason) | CiRerunRecovery::ReservedWaiting(reason)) => {
                CiRerunRecoveryOutcome::Waiting(reason.as_str())
            }
            Ok(CiRerunRecovery::Retried) => CiRerunRecoveryOutcome::Retried,
            Ok(CiRerunRecovery::NotEligible) => CiRerunRecoveryOutcome::NotEligible,
            Ok(CiRerunRecovery::RequiredStop(_)) => unreachable!("required stop returned above"),
            Ok(CiRerunRecovery::Stopped(reason)) => {
                CiRerunRecoveryOutcome::Stopped(reason.as_str())
            }
            Ok(CiRerunRecovery::Held { refusal, reason }) => CiRerunRecoveryOutcome::Held {
                refusal: *refusal,
                reason: reason.as_str(),
            },
            // [ORB-26860] The no-edit rerun failed again: refresh a
            // base-inherited failure's head once, or hold.
            Ok(CiRerunRecovery::NoEditRerunFailed(reason)) => {
                match self.refresh_after_failed_rerun(context, refresh, auto_fix, status, reason)? {
                    ControlFlow::Break(()) => return Ok(ControlFlow::Break(())),
                    ControlFlow::Continue(reason) => {
                        held_reason = reason;
                        CiRerunRecoveryOutcome::Held {
                            refusal: DeliveryRefusal::RepairDispatched,
                            reason: held_reason.as_str(),
                        }
                    }
                }
            }
            Err(error) => match diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.throttled_log_read(error))
            {
                Some(deferred) => {
                    let _ = self.apply_recovery(
                        scope.host,
                        auto_fix,
                        status.head_sha.as_deref(),
                        CiRerunRecoveryOutcome::ThrottledReadDeferred,
                        waited_seconds,
                        last_poll,
                    )?;
                    context.repoll_after_throttled_read(auto_fix, &deferred)?;
                    return Ok(ControlFlow::Break(()));
                }
                None => {
                    // The existing evidence/hold route retains its typed
                    // refusal and any recorded base inheritance. A failed
                    // planner read grants no CI mutation permission.
                    tracing::debug!(
                        %error,
                        "CI retry read deferred to existing check evidence gates"
                    );
                    CiRerunRecoveryOutcome::ReadFailed
                }
            },
        };
        let pr_number = scope.pr_number;
        match self.apply_recovery(
            scope.host,
            auto_fix,
            status.head_sha.as_deref(),
            outcome,
            waited_seconds,
            last_poll,
        )? {
            CiRerunHoldStep::Hold(holds) => Ok(ControlFlow::Continue(holds)),
            CiRerunHoldStep::Stop(reason) => Err(stopped(pr_number, &reason)),
            CiRerunHoldStep::HoldRefused { refusal, reason } => {
                Err(hold_auto_fix_stop(stopped(pr_number, &reason), refusal))
            }
            CiRerunHoldStep::PreserveHold => Ok(ControlFlow::Continue(false)),
        }
    }

    /// [ORB-26860] Refresh the head once when the failure `rerun_failure`
    /// names is base-inherited. `Continue` holds as `RepairDispatched` with
    /// the reason why not.
    fn refresh_after_failed_rerun<H>(
        &mut self,
        context: &PollContext<'_, '_, H>,
        refresh: &mut RefreshState,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        rerun_failure: &str,
    ) -> Result<ControlFlow<(), String>, OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
    {
        let scope = context.scope;
        match refresh_inherited_failure(
            scope.host,
            scope.pull(auto_fix, status),
            rerun_failure,
            context.budget.deadline_ms,
        )? {
            InheritedRefresh::Refreshed { from, to } => {
                tracing::info!(
                    pr_number = scope.pr_number,
                    from = %from,
                    to = %to,
                    "pr_complete: refreshed a base-inherited failure's head to its base tip"
                );
                refresh.inherited_attempted = true;
                self.clear();
                Ok(ControlFlow::Break(()))
            }
            InheritedRefresh::Deferred(deferred) => {
                context.repoll_after_throttled_read(auto_fix, &deferred)?;
                Ok(ControlFlow::Break(()))
            }
            InheritedRefresh::Hold(reason) => Ok(ControlFlow::Continue(reason)),
        }
    }
}

/// Planner and read outcome driving one hold transition. The throttled-read
/// outcome is kept distinct so it never clears the hold clock [ORB-20781].
pub(super) enum CiRerunRecoveryOutcome<'a> {
    /// Infrastructure backoff is paced by its durable reservation.
    BackingOff(&'a str),
    /// The planner asked to wait; the hold may still hold or expire.
    Waiting(&'a str),
    /// The planner retried CI.
    Retried,
    /// The planner did not hold on this poll.
    NotEligible,
    /// The planner stopped completion with this reason.
    Stopped(&'a str),
    /// The no-edit repair's rerun failed again; hold with a typed refusal.
    Held {
        refusal: orbit_types::workflow::DeliveryRefusal,
        reason: &'a str,
    },
    /// A throttled log read deferred this poll; preserve the hold clock.
    ThrottledReadDeferred,
    /// A non-throttled planner read failed; clear and use evidence gates.
    ReadFailed,
}

/// What one hold transition tells the poll loop to do next.
pub(super) enum CiRerunHoldStep {
    /// Continue with this infrastructure-wait value.
    Hold(bool),
    /// Stop completion with this reason.
    Stop(String),
    /// Hold completion with this typed delivery refusal and reason.
    HoldRefused {
        refusal: orbit_types::workflow::DeliveryRefusal,
        reason: String,
    },
    /// Preserve the hold; the caller defers the throttled read and repolls.
    PreserveHold,
}
