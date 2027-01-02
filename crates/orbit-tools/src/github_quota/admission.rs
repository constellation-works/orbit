#[cfg(any(test, feature = "test-support"))]
mod observed_timeout {
    use std::cell::RefCell;

    thread_local! {
        static RECORDED: RefCell<Option<Vec<Option<u64>>>> = const { RefCell::new(None) };
    }

    pub(super) fn record(timeout_ms: Option<u64>) {
        RECORDED.with(|slot| {
            if let Some(recorded) = slot.borrow_mut().as_mut() {
                recorded.push(timeout_ms);
            }
        });
    }

    pub(super) fn with<T>(body: impl FnOnce() -> T) -> (T, Vec<Option<u64>>) {
        struct Reset(Option<Vec<Option<u64>>>);
        impl Drop for Reset {
            fn drop(&mut self) {
                RECORDED.with(|slot| {
                    *slot.borrow_mut() = self.0.take();
                });
            }
        }
        let previous = RECORDED.with(|slot| slot.borrow_mut().replace(Vec::new()));
        let reset = Reset(previous);
        let value = body();
        let recorded = RECORDED
            .with(|slot| slot.borrow_mut().take())
            .unwrap_or_default();
        drop(reset);
        (value, recorded)
    }
}

use orbit_common::{
    GithubCoreQuotaHold, OrbitError, PrivateVcsFailure, PrivateVcsFailureClass,
    ProviderReadThrottle,
};
use orbit_exec::{ExecRequest, NoSandbox, run_process};
use orbit_types::tool::ExecutionResult;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::api_call::parse_gh_api_args;
use super::guard::active_guard;
use super::store::{
    GithubCaller, GithubQuotaStore, QuotaRefusal, QuotaRefusalReason, RESOURCE_CORE,
    RESOURCE_GRAPHQL, rfc3339,
};
use super::{consumer, request};
use crate::gh_budget::{budget_spent, gh_request_deadline, monotonic_now};

/// The stderr of a request whose budget ran out before its child could start.
const TIMED_OUT_BEFORE_START: &str = "process timed out before starting";

/// A local refusal decided under the record lock and not yet counted: counting
/// waits until the caller knows its budget survived to deliver the typed
/// throttle, so a refusal that becomes a timeout leaves the count unchanged.
struct DecidedRefusal {
    refusal: QuotaRefusal,
    store: GithubQuotaStore,
    account: String,
    now: u64,
}

impl DecidedRefusal {
    /// The typed throttle for `request`, counting the refusal first when
    /// `counted`.
    fn deliver(self, request: &ExecRequest) -> OrbitError {
        let delivery_exhausted = self.refusal.caller.is_delivery()
            && self.refusal.reason == QuotaRefusalReason::Exhausted;
        let merge_unsent = delivery_exhausted && is_merge_request(request);
        let local_core_hold = (delivery_exhausted
            && self.refusal.resource == RESOURCE_CORE
            && (is_core_read(request) || merge_unsent))
            .then(|| GithubCoreQuotaHold {
                account: self.account.clone(),
                reset_epoch_seconds: self.refusal.resume_epoch_seconds,
                fallback: None,
            });
        self.store.record_refusal(
            &self.account,
            self.refusal.caller,
            &self.refusal.resource,
            self.now,
        );
        refusal_error(&self.refusal, request, local_core_hold, merge_unsent)
    }
}

pub(super) fn now_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// [`gh_request_deadline`] anchored on the guard's monotonic clock right now.
pub fn gh_request_deadline_now(request: &ExecRequest) -> Option<Instant> {
    gh_request_deadline(request, monotonic_now())
}

/// Shorten `deadline` to at most `remaining_ms` from now, keeping the earlier
/// instant when `deadline` is already tighter.
pub(super) fn tighten_deadline(deadline: Option<Instant>, remaining_ms: u64) -> Option<Instant> {
    let clamped = monotonic_now().checked_add(Duration::from_millis(remaining_ms));
    match (deadline, clamped) {
        (Some(existing), Some(clamped)) => Some(existing.min(clamped)),
        (existing, clamped) => existing.or(clamped),
    }
}

/// Whole milliseconds left before `deadline`; 0 once it has passed.
pub(crate) fn remaining_deadline_ms(deadline: Instant) -> u64 {
    u64::try_from(
        deadline
            .saturating_duration_since(monotonic_now())
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub(super) fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(
        monotonic_now()
            .saturating_duration_since(started)
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn budget_exhausted_error(request: &ExecRequest) -> OrbitError {
    OrbitError::ProcessTimeout {
        timeout_ms: request.timeout_ms.unwrap_or_default(),
        detail: "the request's timeout budget ran out before the process could start".to_string(),
    }
}

/// Bind `request` to the `gh` environment and admit it for `caller` under one
/// monotonic deadline taken from `request.timeout_ms`, returning the bound
/// request and that deadline so the caller can bound post-child accounting and
/// any 401 refresh to the exact same instant.
pub(super) fn admit_gh_request_for_deadline(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
) -> Result<(ExecRequest, Option<Instant>), OrbitError> {
    if request.timeout_ms == Some(0) {
        return Err(budget_exhausted_error(request));
    }
    let deadline = gh_request_deadline_now(request);
    let bound = crate::github_auth::bind_gh_environment_by_deadline(env, request, deadline)?;
    admit_gh_request_by_deadline(env, caller, &bound, deadline)?;
    Ok((bound, deadline))
}

/// Admit an already-bound `request` for `caller`, or refuse it locally with a
/// typed throttle. A request that spends no API quota, and every request while
/// the guard is off, is admitted. Waits for the shared record no longer than
/// `deadline`. A request admitted once that deadline has passed is not charged:
/// the caller returns its typed budget error without spawning `gh`.
///
/// The outcome agrees with the host record: a refusal decided with budget left
/// is counted and returned as the typed throttle, and a caller returns it as
/// is, whatever its own clock reads afterwards. A refusal decided once the
/// budget is spent is not counted and comes back as the typed
/// [`OrbitError::ProcessTimeout`], the same budget error a caller returns for
/// a request admitted too late; a caller maps it to its own timeout outcome.
pub fn admit_gh_request_by_deadline(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Result<(), OrbitError> {
    if deadline.is_some_and(budget_spent) {
        return Err(budget_exhausted_error(request));
    }
    admit_by_deadline(env, caller, request, deadline).map_err(|decided| {
        if deadline.is_some_and(budget_spent) {
            return budget_exhausted_error(request);
        }
        decided.deliver(request)
    })
}

/// [`admit_gh_request_by_deadline`] for a caller that spawns the child itself:
/// returns `request`, bound to the `gh` environment, with only the timeout
/// budget left after admission (lock waits and the rate-limit probe included),
/// so the child cannot outlive the original budget. A finite budget exhausted before
/// the child could start is the typed [`OrbitError::ProcessTimeout`], and the
/// caller must not spawn. A request without a finite budget keeps its timeout.
pub fn admit_gh_request_within_budget(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
) -> Result<ExecRequest, OrbitError> {
    let exhausted = || budget_exhausted_error(request);
    if request.timeout_ms == Some(0) {
        return Err(exhausted());
    }
    let deadline = gh_request_deadline_now(request);
    let bound = crate::github_auth::bind_gh_environment_by_deadline(env, request, deadline)?;
    admit_bounded(env, caller, &bound, deadline)?.ok_or_else(exhausted)
}

/// Admit the already-bound `request` and return it with only the budget left
/// before `deadline`, or `None` when that budget is spent: the child must not
/// start.
fn admit_bounded(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Result<Option<ExecRequest>, OrbitError> {
    if deadline.is_some_and(budget_spent) {
        return Ok(None);
    }
    let admitted = admit_by_deadline(env, caller, request, deadline);
    // The budget is checked before a refusal propagates: a refusal decided
    // once the budget is spent is the timeout, not a throttle to wait out, and
    // only a refusal that survives this check is counted.
    let Some(bounded) = remaining_request_budget(request, deadline) else {
        return Ok(None);
    };
    admitted.map_err(|decided| decided.deliver(request))?;
    Ok(Some(bounded))
}

/// Admit `request` against `deadline`. A read admitted once the deadline has
/// passed is not charged: every caller checks its own budget after admission
/// and returns instead of spawning `gh`, so no protected call follows it. A
/// refusal comes back uncounted for the caller to [`DecidedRefusal::deliver`].
fn admit_by_deadline(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Result<(), Box<DecidedRefusal>> {
    let Some((store, policy)) = active_guard() else {
        return Ok(());
    };
    let Some(resource) = request::request_resource(request) else {
        return Ok(());
    };
    let account = request::request_account(env, request);
    let store = store
        .bounded_by(deadline)
        .for_consumer(consumer::request_consumer(caller, request));
    let probe = || request::read_rate_limit(env, request, deadline);
    let now = now_epoch_seconds();
    store
        .admit(&policy, &account, caller, resource, now, &probe)
        .map_err(|refusal| {
            Box::new(DecidedRefusal {
                refusal,
                store,
                account,
                now,
            })
        })
}

/// Record what `result` of an admitted `request` says about the quota: an
/// authenticated primary rate-limit answer holds every read of its resource
/// on the host until the reset. Waits for the shared record no longer than
/// `deadline` (from [`gh_request_deadline`]), so post-child accounting stays
/// inside the caller's remaining budget. `None` leaves each record-lock wait
/// at the shared file-lock default of 30 seconds.
pub fn observe_gh_result_by_deadline(
    env: &orbit_common::Env,
    request: &ExecRequest,
    result: &ExecutionResult,
    deadline: Option<Instant>,
) {
    if !result.success {
        observe_gh_failure_by_deadline(env, request, &result.stderr, deadline);
    }
}

/// [`observe_gh_result_by_deadline`] for a failed `request` whose diagnostic is
/// `stderr`.
pub fn observe_gh_failure_by_deadline(
    env: &orbit_common::Env,
    request: &ExecRequest,
    stderr: &str,
    deadline: Option<Instant>,
) {
    let Some((store, policy)) = active_guard() else {
        return;
    };
    let Some(resource) = request::request_resource(request) else {
        return;
    };
    let Some(throttle) = crate::gh_request::read_throttle(stderr) else {
        return;
    };
    // A secondary limit names no account; it throttles one request pattern,
    // not the host's bucket.
    if throttle.principal.is_none() {
        return;
    }
    let resource = throttle
        .resource
        .as_deref()
        .filter(|named| *named == RESOURCE_CORE || *named == RESOURCE_GRAPHQL)
        .unwrap_or(resource);
    store.bounded_by(deadline).record_throttle(
        &policy,
        &request::request_account(env, request),
        resource,
        &throttle,
        now_epoch_seconds(),
    );
}

/// `request` with the budget left before `deadline`, or `None` when its finite
/// budget is exhausted.
fn remaining_request_budget(
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Option<ExecRequest> {
    let Some(deadline) = deadline else {
        return Some(request.clone());
    };
    let remaining_ms = remaining_deadline_ms(deadline);
    if remaining_ms == 0 {
        return None;
    }
    let mut bounded = request.clone();
    bounded.timeout_ms = Some(remaining_ms);
    Some(bounded)
}

/// The result of a request whose budget, counted from `started`, ran out with
/// no child running; `diagnostic` is its stderr.
fn timed_out_without_child(started: Instant, diagnostic: &str) -> ExecutionResult {
    ExecutionResult {
        success: false,
        timed_out: true,
        stdout: String::new(),
        stderr: diagnostic.to_string(),
        exit_code: None,
        duration_ms: elapsed_millis(started),
        output: None,
    }
}

/// Admit `request`, run it without a sandbox with the remaining timeout budget,
/// then [`observe_gh_failure_by_deadline`]. One deadline, taken when this
/// starts, bounds GitHub App token acquisition, the admission's lock waits and
/// probe, the child, any 401 refresh and retry, and the post-call accounting.
pub fn run_gh_request(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
) -> Result<ExecutionResult, OrbitError> {
    let started = monotonic_now();
    if request.timeout_ms == Some(0) {
        return Ok(timed_out_without_child(started, TIMED_OUT_BEFORE_START));
    }
    let deadline = gh_request_deadline(request, started);
    let bound = match crate::github_auth::bind_gh_environment_by_deadline(env, request, deadline) {
        Ok(bound) => bound,
        Err(OrbitError::ProcessTimeout { .. }) => {
            return Ok(timed_out_without_child(started, TIMED_OUT_BEFORE_START));
        }
        Err(error) => return Err(error),
    };
    match admit_bounded(env, caller, &bound, deadline)? {
        Some(admitted) => run_admitted(
            env,
            caller,
            &admitted,
            started,
            deadline,
            TIMED_OUT_BEFORE_START,
        ),
        None => Ok(timed_out_without_child(started, TIMED_OUT_BEFORE_START)),
    }
}

/// Run the admitted and bound `request`. After a confirmed HTTP 401, run one
/// replacement with a refreshed credential under a fresh admission, inside the
/// same `deadline`. `refresh_diagnostic` is the stderr of the timeout returned
/// when the credential refresh spends that deadline; `started` is when the
/// caller's budget began, for the timeout's duration.
pub(super) fn run_admitted(
    env: &orbit_common::Env,
    caller: GithubCaller,
    request: &ExecRequest,
    started: Instant,
    deadline: Option<Instant>,
    refresh_diagnostic: &str,
) -> Result<ExecutionResult, OrbitError> {
    let result = run_and_observe(env, request, deadline)?;
    let retry =
        match crate::github_auth::retry_rejected_by_deadline(env, request, &result, deadline) {
            Ok(Some(retry)) => retry,
            Ok(None) => return Ok(result),
            Err(OrbitError::ProcessTimeout { .. }) => {
                return Ok(timed_out_without_child(started, refresh_diagnostic));
            }
            Err(error) => return Err(error),
        };
    if deadline.is_some_and(budget_spent) {
        return Ok(timed_out_without_child(started, refresh_diagnostic));
    }
    let Some(retry) = admit_bounded(env, caller, &retry, deadline)? else {
        return Ok(timed_out_without_child(started, TIMED_OUT_BEFORE_START));
    };
    let result = run_and_observe(env, &retry, deadline)?;
    crate::github_auth::invalidate_rejected_by_deadline(env, &retry, &result, deadline)?;
    Ok(result)
}

/// Run `request`'s child and record what its result says about the quota.
fn run_and_observe(
    env: &orbit_common::Env,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Result<ExecutionResult, OrbitError> {
    let result = run_bound_process(env, request)?;
    observe_gh_result_by_deadline(env, request, &result, deadline);
    Ok(result)
}

/// Record the `timeout_ms` passed to each `run_process` call made by
/// `run_bound_process` on this thread during `body`, in call order. Test fixtures only.
///
/// Scopes do not aggregate: a nested scope replaces the active recording,
/// so a call made while an inner scope is active is recorded only by
/// that inner scope. The outer scope resumes with the calls it recorded
/// before the inner scope began, and calls it makes after the inner
/// scope returns record in the outer scope again.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn with_observed_process_timeouts<T>(body: impl FnOnce() -> T) -> (T, Vec<Option<u64>>) {
    observed_timeout::with(body)
}

fn run_bound_process(
    env: &orbit_common::Env,
    request: &ExecRequest,
) -> Result<ExecutionResult, OrbitError> {
    #[cfg(any(test, feature = "test-support"))]
    observed_timeout::record(request.timeout_ms);
    run_process(env, request, &NoSandbox)
}

/// Only a GET can yield completion read-recovery evidence.
fn is_core_read(request: &ExecRequest) -> bool {
    parse_gh_api_args(&request.args).is_some_and(|call| call.method == "GET")
}

/// The two mutation commands the delivery adapter uses to request a merge.
fn is_merge_request(request: &ExecRequest) -> bool {
    if let Some(call) = parse_gh_api_args(&request.args) {
        return call.method == "PUT"
            && call.endpoint.is_some_and(|endpoint| {
                endpoint.starts_with("repos/{owner}/{repo}/pulls/") && endpoint.ends_with("/merge")
            });
    }
    matches!(request.args.as_slice(), [command, action, ..] if command == "pr" && action == "merge")
}

/// The typed throttle a local refusal carries: the shape of GitHub's own
/// answer, so a caller that waits for a reset keeps working.
fn refusal_error(
    refusal: &QuotaRefusal,
    request: &ExecRequest,
    local_core_hold: Option<GithubCoreQuotaHold>,
    merge_unsent: bool,
) -> OrbitError {
    let resume = rfc3339(refusal.resume_epoch_seconds)
        .unwrap_or_else(|| refusal.resume_epoch_seconds.to_string());
    let why = match refusal.reason {
        QuotaRefusalReason::Exhausted => format!(
            "GitHub's `{}` API quota for this host's account is exhausted",
            refusal.resource
        ),
        QuotaRefusalReason::Reserve => format!(
            "GitHub's `{}` API quota for this host's account is down to {} of {} calls, \
             within the {} reserve of {} calls kept for {}",
            refusal.resource,
            refusal.remaining.unwrap_or_default(),
            refusal.limit.unwrap_or_default(),
            refusal.caller.as_str(),
            refusal.reserve,
            if refusal.caller.is_delivery() {
                "delivery merges"
            } else {
                "delivery"
            }
        ),
    };
    let operation = request
        .args
        .iter()
        .take(2)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let operation = format!("gh {operation}");
    OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
        message: format!(
            "{operation} refused locally without calling GitHub: {why}. Reads of `{}` may \
             resume at {resume}; do not retry before then.",
            refusal.resource
        ),
        operation,
        class: if merge_unsent {
            PrivateVcsFailureClass::LocalMergeQuotaRefused
        } else if refusal.caller.is_delivery()
            && refusal.reason == QuotaRefusalReason::Exhausted
            && refusal.resource == RESOURCE_GRAPHQL
            && request.args.first().is_some_and(|arg| arg == "pr")
        {
            match request.args.get(1).map(String::as_str) {
                Some("list") => PrivateVcsFailureClass::LocalGraphqlPrListQuotaRefused,
                Some("view") => PrivateVcsFailureClass::LocalGraphqlPrViewQuotaRefused,
                _ => PrivateVcsFailureClass::Other,
            }
        } else {
            PrivateVcsFailureClass::Other
        },
        read_throttle: Some(ProviderReadThrottle {
            // The local guard knows the exact reset instant; deriving a relative
            // `Retry-After` from truncated seconds drifts forward whenever a
            // caller evaluates `now_ms + retry_after_seconds * 1000` later.
            retry_after_seconds: None,
            reset_epoch_seconds: Some(refusal.resume_epoch_seconds),
            local_cooldown: refusal.local_cooldown,
            resource: Some(refusal.resource.clone()),
            principal: None,
            request_id: None,
            local_core_hold,
        }),
    }))
}
