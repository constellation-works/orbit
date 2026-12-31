//! The host's GitHub quota guard [ORB-25868].
//!
//! Every place Orbit executes `gh` against the API asks this module first:
//! the `github.*` tools (agent reads), the engine's private VCS operations
//! and the task PR forge (delivery), and the engine sweeps and auto-task
//! sources (background). The guard keeps one host-shared record per GitHub
//! account and resource ([`GithubQuotaStore`]), refreshed from GitHub's free
//! rate-limit endpoint at most once per interval, and refuses a read locally
//! when:
//!
//! - an authenticated primary rate-limit answer (or an empty bucket) holds
//!   every read of that resource until its reset; or
//! - the remaining count is at or below the caller class's per-resource reserve
//!   (agent 20% and background 10% of the limit by default); or
//! - on `core` only, the remaining count is at or below the delivery reserve
//!   (2%, 100 of 5,000 calls). It applies to ordinary delivery polling and is
//!   a floor for agent and background reads with nonzero own reserves. GraphQL
//!   has no delivery reserve, so agent and background reads use their
//!   independent per-resource reserves. Delivery mutations may spend the Core
//!   reserve, but an exhaustion hold still blocks every class.
//!
//! A local refusal is the same typed [`orbit_common::ProviderReadThrottle`] GitHub's own
//! answer produces, naming the resource and the reset, so a caller that
//! already waits for a reset keeps working.
//!
//! The guard is off until the `orbit` binary enables it for the process
//! ([`enable_host_guard`]); library and test processes run `gh` unguarded.

mod account;
mod admission;
mod consumer;
mod deadline;
#[cfg(any(test, feature = "test-support"))]
mod fixture;
mod guard;
mod request;
pub(crate) mod store;

use admission::remaining_millis;

pub use account::{
    SharedReset, bind_core_hold_credential, core_capacity_restored, inherited_account_key,
    request_account_key, shared_exhausted_reset,
};
pub use admission::{
    admit_gh_request, admit_gh_request_by_deadline, admit_gh_request_for_deadline,
    admit_gh_request_within_budget, gh_request_deadline, gh_request_deadline_now,
    observe_gh_failure_by_deadline, observe_gh_result_by_deadline, remaining_deadline_ms,
    run_bound_retry, run_bound_retry_by_deadline, run_gh_request, tighten_deadline,
};
pub use deadline::run_gh_request_within;
#[cfg(any(test, feature = "test-support"))]
pub use fixture::FixtureGh;
#[cfg(any(test, feature = "test-support"))]
pub use guard::with_scoped_guard;
pub use guard::{
    configure_host_policy, enable_host_guard, host_quota_status, host_record_problem_notice,
};
#[cfg(any(test, feature = "test-support"))]
pub use request::with_simulated_clipped_probe;
pub use store::{
    CallCounts, ConsumerCalls, DEFAULT_AGENT_RESERVE_PERCENT, DEFAULT_BACKGROUND_RESERVE_PERCENT,
    DEFAULT_DELIVERY_RESERVE_PERCENT, DEFAULT_REFRESH_INTERVAL, GithubCaller, GithubQuotaPolicy,
    GithubQuotaStatus, GithubQuotaStore, GithubResourceStatus, GithubSpendWindow, ObservedQuota,
    QuotaRefusal, QuotaRefusalReason, RESOURCE_CORE, RESOURCE_GRAPHQL, RateLimitAnswer,
};
#[cfg(any(test, feature = "test-support"))]
pub use store::{
    advance_deadline_clock_after_next_refusal_decision, advance_deadline_clock_at_next_refusal,
    with_fixed_clock,
};

/// Record the `timeout_ms` passed to each `run_process` call made by
/// `run_bound` on this thread during `body`, in call order. Test fixtures only.
///
/// Scopes do not aggregate: a nested scope replaces the active recording,
/// so a call made while an inner scope is active is recorded only by
/// that inner scope. The outer scope resumes with the calls it recorded
/// before the inner scope began, and calls it makes after the inner
/// scope returns record in the outer scope again.
#[cfg(any(test, feature = "test-support"))]
pub fn with_observed_process_timeouts<T>(body: impl FnOnce() -> T) -> (T, Vec<Option<u64>>) {
    admission::with_observed_process_timeouts(body)
}
