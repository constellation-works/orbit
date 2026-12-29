//! Running one handoff landing: bounded transport passes and failure settlement.

use orbit_common::{OrbitError, PrivateVcsFailureClass, ProviderReadThrottle};
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::HandoffDelivery;
use serde_json::{Value, json};
use std::cell::Cell;
use std::ops::Deref;
use std::time::Duration;

use super::intent::{LandingView, reconcile_intent};
use super::local::{land_already_landed, land_local_candidate, land_no_diff};
use super::pull_request::land_pull_request;
use super::record::{hold_pr, record_stop, stop};
use crate::context::retry_wait::fixed_wait as sleep;
use crate::context::{HandoffLandingContext, HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::ci::bounded_u64;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::operations::pr_merge_attribution;

/// Budget for waiting out required checks on a pull request before the attempt
/// stops. The same shape `pr_complete` uses, so operators tune one thing.
const DEFAULT_MAX_WAIT_SECONDS: u64 = 3600;

const DEFAULT_MAX_BASE_CI_CYCLES: u64 = 3;

const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 30;

const MAX_WAIT_SECONDS: u64 = 6 * 60 * 60;

const MAX_BASE_CI_CYCLES: u64 = 100;

const MIN_POLL_INTERVAL_SECONDS: u64 = 5;

const MAX_POLL_INTERVAL_SECONDS: u64 = 10 * 60;

/// Landing passes one run makes when a provider transport failure interrupts
/// a pass before any external write, including the first. Each later pass
/// waits out the matching backoff first.
const TRANSPORT_PASSES: u32 = 3;

const TRANSPORT_BACKOFF: [Duration; 2] = [Duration::from_secs(20), Duration::from_secs(60)];

/// How a held run resumes when its stop could not be recorded. No stopped
/// attempt or waiting gate exists, so the sweep has nothing to re-observe: the
/// owner's landing outbox reopens the handoff once this job is terminal, with
/// no waiting-gate probe or retry backoff, and an operator can retry it at once.
const UNRECORDED_STOP_RECOVERY: &str = "no stop or waiting gate was recorded, so the owner \
     waiting-gate sweep will not re-observe the forge; the owner's landing outbox reopens the \
     handoff as soon as this job ends, without the waiting-gate probe or retry backoff, or you \
     can use Try landing again or `orbit task retry-handoff`";

/// The check-wait budget of one landing run, shared by every pass it makes.
pub(super) struct LandingBudget {
    pub(super) max_wait_seconds: u64,
    pub(super) max_base_ci_cycles: u64,
    pub(super) poll_interval_seconds: u64,
    pub(super) started_ms: u64,
    pub(super) deadline_ms: u64,
}

impl LandingBudget {
    fn from_input(input: &Value) -> Result<Self, OrbitError> {
        let max_wait_seconds = bounded_u64(
            input,
            "max_wait_seconds",
            DEFAULT_MAX_WAIT_SECONDS,
            MAX_WAIT_SECONDS,
        )?;
        let max_base_ci_cycles = bounded_u64(
            input,
            "max_base_ci_cycles",
            DEFAULT_MAX_BASE_CI_CYCLES,
            MAX_BASE_CI_CYCLES,
        )?
        .max(1);
        let poll_interval_seconds = bounded_u64(
            input,
            "poll_interval_seconds",
            DEFAULT_POLL_INTERVAL_SECONDS,
            MAX_POLL_INTERVAL_SECONDS,
        )?
        .max(MIN_POLL_INTERVAL_SECONDS);
        let started_ms = now_ms()?;
        let deadline_ms = started_ms.saturating_add(if max_wait_seconds == 0 {
            // Zero disables poll waits; synchronous provider operations still
            // receive a finite recovery deadline.
            60_000
        } else {
            max_wait_seconds.saturating_mul(1000)
        });
        Ok(Self {
            max_wait_seconds,
            max_base_ci_cycles,
            poll_interval_seconds,
            started_ms,
            deadline_ms,
        })
    }

    /// Whether a retry that first waits `backoff` still starts within budget.
    fn allows(&self, backoff: Duration) -> Result<bool, OrbitError> {
        let backoff_ms = u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX);
        Ok(now_ms()?.saturating_add(backoff_ms) < self.deadline_ms)
    }
}

/// External write state of one landing pass.
///
/// The fence protects against repeating a write whose outcome is unknown:
/// - `None`: no external write has run in this pass, so a transport failure
///   may retry further passes before holding behind the waiting gate.
/// - `Answered`: a check rerun or branch update was answered by the provider,
///   and no merge intent was published; a subsequent lost verdict read holds
///   behind the waiting gate at once without retrying another pass.
/// - `Unknown`: a check rerun or branch update failed with an unknown outcome,
///   or a merge intent was published; keeps the existing stop and intent
///   reconciliation behavior.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PassWrite {
    #[default]
    None,
    Answered,
    Unknown,
}

/// One pass over the owner's current landing state, and what it recorded.
///
/// Every durable landing step goes through [`record`](super::record::record),
/// which keeps these facts, so a failed run knows whether it still owes its
/// attempt a stop.
pub(super) struct LandingPass {
    context: HandoffLandingContext,
    /// A stop or completion is recorded: the attempt is settled.
    pub(super) settled: Cell<bool>,
    /// A retryable hold whose stop could not be recorded due to a store lock.
    pub(super) hold_without_stop: Cell<bool>,
    /// External write state for this pass: once any write runs, the pass is
    /// not retried; only an answered recovery write may still hold behind the
    /// waiting gate on a later lost verdict read.
    write: Cell<PassWrite>,
    /// A merge intent stands unresolved.
    pub(super) intent_open: Cell<bool>,
    /// The landing run and step its merge request names [ORB-26389].
    pub(super) merge_attribution: Value,
}

impl LandingPass {
    pub(super) fn new(context: HandoffLandingContext, merge_attribution: Value) -> Self {
        let intent_open = context.unresolved_merge_intent.is_some();
        Self {
            context,
            settled: Cell::new(false),
            hold_without_stop: Cell::new(false),
            write: Cell::new(PassWrite::None),
            intent_open: Cell::new(intent_open),
            merge_attribution,
        }
    }

    pub(super) fn wrote(&self) -> bool {
        self.write.get() != PassWrite::None
    }

    pub(super) fn record_answered_write(&self) {
        if self.write.get() == PassWrite::None {
            self.write.set(PassWrite::Answered);
        }
    }

    pub(super) fn record_unknown_write(&self) {
        self.write.set(PassWrite::Unknown);
    }

    pub(super) fn write_outcome_unknown(&self) -> bool {
        self.write.get() == PassWrite::Unknown
    }
}

impl Deref for LandingPass {
    type Target = HandoffLandingContext;

    fn deref(&self) -> &HandoffLandingContext {
        &self.context
    }
}

/// Land a published handoff within its configured polling and retry budget.
pub fn handoff_land<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let handoff_id = input_string_field(input, "handoff_id").ok_or_else(|| {
        OrbitError::InvalidInput("handoff_land: handoff_id is required".to_string())
    })?;
    // One budget for the whole run: a retried pass does not restart the wait.
    let budget = LandingBudget::from_input(input)?;
    let mut passes = 1;
    loop {
        let context = match host.handoff_landing_context(&handoff_id) {
            Ok(context) => context,
            Err(error) => return Err(hold_unloaded_context(&handoff_id, passes, error)),
        };
        let pass = LandingPass::new(context, pr_merge_attribution(input));
        let error = match land(host, &pass, input, &budget) {
            Ok(landed) => return Ok(landed),
            Err(error) => error,
        };
        if pass.settled.get() || pass.hold_without_stop.get() {
            return Err(error);
        }
        if passes < TRANSPORT_PASSES
            && !pass.wrote()
            && transport_failure(&error)
            && let Some(backoff) = TRANSPORT_BACKOFF.get((passes - 1) as usize).copied()
            && budget.allows(backoff)?
        {
            tracing::warn!(
                %error,
                handoff_id,
                pass = passes,
                "handoff_land: provider transport failure before any external write; retrying \
                 the same handoff"
            );
            sleep(backoff);
            passes += 1;
            continue;
        }
        return Err(settle_failure(host, &pass, passes, error));
    }
}

/// The owner's task store stayed locked past its deadline while the landing
/// context was read, so no pass exists and no stop can be recorded against
/// one. Nothing was decided and nothing external was written: hold the run
/// with the same retryable outcome a locked stop gets. Any other error keeps
/// failing the run.
fn hold_unloaded_context(handoff_id: &str, passes: u32, error: OrbitError) -> OrbitError {
    if !error.is_lock_busy() {
        return error;
    }
    let tries = if passes > 1 {
        format!(" after {passes} tries")
    } else {
        String::new()
    };
    let detail = error.to_string();
    let detail = detail.strip_prefix("handoff_land: ").unwrap_or(&detail);
    tracing::warn!(
        %error,
        handoff_id,
        "handoff_land: the owner's task store stayed locked while loading the landing context; \
         holding the run"
    );
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::ForgeObservationUnavailable,
        message: format!(
            "handoff_land: handoff {handoff_id} could not be landed{tries}: {detail}; the \
             owner's task store stayed locked before any merge or other external write was \
             sent, so the candidate stays in review; {UNRECORDED_STOP_RECOVERY}"
        ),
    }
}

/// A provider failure the provider boundary classified as a transport
/// failure: no credential, permission, rate-limit or permanent-HTTP signal.
pub(super) fn transport_failure(error: &OrbitError) -> bool {
    error
        .private_vcs_failure()
        .is_some_and(|failure| failure.class == PrivateVcsFailureClass::TransientObservation)
}

/// A GitHub quota failure: the host's quota guard refused the request before
/// it ran, or GitHub answered a read with its authenticated rate limit. Both
/// carry the typed throttle; no other failure does.
pub(super) fn quota_failure(error: &OrbitError) -> Option<&ProviderReadThrottle> {
    error.private_vcs_failure()?.read_throttle.as_ref()
}

/// A deadline-bounded prerequisite read whose completion budget expired.
pub(super) fn completion_budget_expired(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::CompletionBudgetExpired,
            ..
        }
    )
}

/// Record the stop a failed run left unrecorded, and return the error the run
/// fails with. An intent this owner published and could not resolve is left
/// as it is: the store refuses a stop past it, and the next attempt
/// reconciles it against the provider before anything else.
pub(super) fn settle_failure<H: ReviewGate + ?Sized>(
    host: &H,
    pass: &LandingPass,
    passes: u32,
    error: OrbitError,
) -> OrbitError {
    if pass.intent_open.get() {
        return error;
    }
    let tries = if passes > 1 {
        format!(" after {passes} tries")
    } else {
        String::new()
    };
    let detail = error.to_string();
    let detail = detail.strip_prefix("handoff_land: ").unwrap_or(&detail);
    // Exhausted GitHub quota says nothing about the candidate, and no intent
    // stands open: a merge the guard refused was never dispatched and its
    // intent is already resolved as unmerged. Hold with the same waiting gate
    // as an unanswered forge, so the owner sweep wakes the next attempt only
    // once a read is admitted again. That attempt rechecks the pinned head
    // and every gate before it may merge.
    if let Some(throttle) = quota_failure(&error) {
        let quota = throttle
            .resource
            .as_deref()
            .map_or_else(|| "API".to_string(), |resource| format!("`{resource}` API"));
        let until = throttle
            .reset_epoch_seconds
            .and_then(|reset| i64::try_from(reset).ok())
            .and_then(|reset| chrono::DateTime::from_timestamp(reset, 0))
            .map(|reset| format!(" until {}", reset.to_rfc3339()))
            .unwrap_or_default();
        let target = held_target(pass);
        let reason = format!(
            "{target} could not be landed: the GitHub {quota} quota is exhausted{until} \
             ({detail}); no merge request reached GitHub, so the candidate stays in review"
        );
        let observation = json!({
            "quota_exhausted": {
                "resource": throttle.resource,
                "reset_epoch_seconds": throttle.reset_epoch_seconds,
            },
            "passes": passes,
        });
        return hold_forge_unavailable(host, pass, &observation, &reason, error);
    }
    // [ORB-29163] [ORB-29422] A transport failure when no write has an unknown
    // outcome and no merge intent is open is inconclusive evidence, not a
    // verdict on the candidate: the forge never answered, so hold the run
    // instead of failing it. For pull requests, `hold_pr` records
    // `LandingWaitGate::ForgeObservationUnavailable` so the owner waiting-gate
    // sweep re-observes the forge and opens the next attempt automatically
    // within its retry budget (or an operator retries the handoff). After an
    // answered check rerun or branch update, `handoff_land` skips further
    // in-run passes and lands here at once. A write whose own request failed
    // with an unknown outcome (or an open intent above) keeps the existing
    // failure and intent-reconciliation behavior, as does every non-transient
    // error. The last base read before a merge is the exception: it holds where
    // it is read.
    if !pass.write_outcome_unknown() && transport_failure(&error) {
        let target = held_target(pass);
        let no_write = if pass.wrote() {
            "no merge was sent"
        } else {
            "no merge or other external write was sent"
        };
        let reason = format!(
            "{target} could not be observed{tries}: {detail}; {no_write}, so the candidate \
             stays in review"
        );
        let observation = json!({
            "transport_retry_exhausted": true,
            "passes": passes,
        });
        return hold_forge_unavailable(host, pass, &observation, &reason, error);
    }
    // A lock that stayed held past its deadline decided nothing: with no
    // intent published and no check recovery requested, no external write was
    // sent, so the contention says nothing about the candidate. Hold the run;
    // the next attempt rechecks the pinned candidate before it may merge. A
    // write that may have happened is excluded above (`wrote`, open intent) and
    // keeps the failure path, whose next attempt reconciles the intent first.
    if !pass.wrote() && error.is_lock_busy() {
        let target = held_target(pass);
        let reason = format!(
            "{target} could not be landed{tries}: {detail}; the owner's task store stayed \
             locked before any merge or other external write was sent, so the candidate stays \
             in review"
        );
        let observation = json!({
            "task_boundary_busy": true,
            "passes": passes,
        });
        return hold_forge_unavailable(host, pass, &observation, &reason, error);
    }
    // A completion deadline that escaped without an open merge intent or an
    // unknown external write decided nothing about the candidate: hold the run
    // behind the waiting gate instead of recording an unheld failure stop.
    if !pass.write_outcome_unknown() && completion_budget_expired(&error) {
        let target = held_target(pass);
        let no_write = if pass.wrote() {
            "no merge was sent"
        } else {
            "no merge or other external write was sent"
        };
        let reason = format!(
            "{target} could not be landed{tries}: {detail}; {no_write}, so the candidate stays \
             in review"
        );
        let observation = json!({
            "completion_budget_expired": true,
            "passes": passes,
        });
        return hold_forge_unavailable(host, pass, &observation, &reason, error);
    }
    let reason = format!("the landing run failed{tries}: {detail}; the candidate stays in review");
    match record_stop(host, pass, &reason, false) {
        Ok(stopped) => stopped,
        Err(refused) => {
            tracing::warn!(
                %refused,
                %error,
                handoff_id = %pass.handoff_id,
                "handoff_land: the failed run's stop could not be recorded"
            );
            error
        }
    }
}

/// What a held run names.
fn held_target(pass: &LandingPass) -> String {
    match &pass.candidate.delivery {
        HandoffDelivery::PullRequest { number } => format!("pull request #{number}"),
        HandoffDelivery::LocalCandidate => "the local candidate".to_string(),
        HandoffDelivery::NoDiff { .. } => "the no-diff candidate".to_string(),
        HandoffDelivery::AlreadyLanded { .. } => "the already-landed candidate".to_string(),
    }
}

/// How a held run resumes once its stop is recorded. Only a pull request's
/// stop carries the typed waiting gate the owner sweep reads; every other
/// delivery waits for an explicit retry. A pull request with no automatic
/// attempt left gets nothing here: recording its stop says so.
fn recorded_stop_recovery(pass: &LandingPass) -> Option<&'static str> {
    match &pass.candidate.delivery {
        HandoffDelivery::PullRequest { .. } => (!pass.automatic_retries_spent).then_some(
            "the owner waiting-gate sweep will re-observe the forge and retry the handoff \
             once it recovers, or you can use Try landing again or `orbit task retry-handoff`",
        ),
        _ => Some("retry the handoff with Try landing again or `orbit task retry-handoff`"),
    }
}

/// Hold the run for a forge or task-store condition that decided nothing about
/// the candidate. The recorded stop carries the typed waiting gate for a pull
/// request; when that stop cannot be recorded, the hold names the recovery that
/// actually exists instead.
pub(super) fn hold_forge_unavailable<H: ReviewGate + ?Sized>(
    host: &H,
    pass: &LandingPass,
    observation: &Value,
    held: &str,
    error: OrbitError,
) -> OrbitError {
    let reason = match recorded_stop_recovery(pass) {
        Some(recovery) => format!("{held}; {recovery}"),
        None => held.to_string(),
    };
    match hold_pr(
        host,
        pass,
        observation,
        false,
        DeliveryRefusal::ForgeObservationUnavailable,
        &reason,
    ) {
        Ok(held) => held,
        // The same lock that forced the hold also kept the stop from being
        // recorded. No intent stands open, so nothing external is owed
        // reconciliation: the hold is still the retryable outcome, and the
        // next attempt rechecks the pinned candidate before it may merge.
        Err(refused) if refused.is_lock_busy() && !pass.intent_open.get() => {
            pass.hold_without_stop.set(true);
            tracing::warn!(
                %refused,
                %error,
                handoff_id = %pass.handoff_id,
                "handoff_land: the held run's stop could not be recorded; holding without it"
            );
            OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message: format!(
                    "handoff_land: {held}; the owner's task store stayed locked while \
                     recording the stop ({refused}); {UNRECORDED_STOP_RECOVERY}"
                ),
            }
        }
        Err(refused) => {
            tracing::warn!(
                %refused,
                %error,
                handoff_id = %pass.handoff_id,
                "handoff_land: the held run's stop could not be recorded"
            );
            error
        }
    }
}

fn land<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    input: &Value,
    budget: &LandingBudget,
) -> Result<Value, OrbitError> {
    // Every containment judgement below reads the landing ref, so the owner's
    // view of it is refreshed once before any of them run.
    let view = LandingView::refresh(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &context.candidate.landing_branch,
        &context.candidate.delivery,
    );

    // An intent recorded but never resolved is this owner's own uncertainty
    // about an external write. Nothing else may happen until real state says
    // what became of it.
    if let Some(intent_id) = context.unresolved_merge_intent.clone()
        && let Some(landed) = reconcile_intent(host, context, &intent_id, &view, None)?
    {
        return Ok(landed);
    }

    // The run a completion hold is recorded against: the landing job's own
    // run, injected into every activity input, or the handoff itself when a
    // caller named none.
    let run_id = input_string_field(input, "run_id").unwrap_or_else(|| context.handoff_id.clone());
    match context.candidate.delivery.clone() {
        HandoffDelivery::PullRequest { number } => {
            land_pull_request(host, context, number, budget, &view, &run_id)
        }
        // [ORB-15677] Only a pull request's hosted CI runs the checks the
        // review owed it; a local candidate has none to wait for.
        HandoffDelivery::LocalCandidate if !context.owed_hosted_checks.is_empty() => Err(stop(
            host,
            context,
            &format!(
                "the review owed hosted checks ({}) to a pull request, but the candidate is \
                 delivered locally; the candidate stays in review",
                context.owed_hosted_checks.join(", ")
            ),
        )?),
        HandoffDelivery::LocalCandidate => {
            land_local_candidate(host, context, input, &view, &run_id)
        }
        HandoffDelivery::NoDiff { .. } => land_no_diff(host, context, &view, &run_id),
        HandoffDelivery::AlreadyLanded {
            covering_commit, ..
        } => land_already_landed(host, context, &covering_commit, &view, &run_id),
    }
}
