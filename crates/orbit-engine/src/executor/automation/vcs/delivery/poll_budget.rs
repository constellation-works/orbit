//! The wait budget completion, landing and the review-left check watch poll
//! within: one set of bounds, one way to count waited time, and the predicate
//! for a read the budget cut short.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::Value;

use crate::executor::automation::ci::bounded_u64;

/// Default budget for waiting out required checks before giving up.
const DEFAULT_MAX_WAIT_SECONDS: u64 = 3600;

const MAX_WAIT_SECONDS: u64 = 6 * 60 * 60;

const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 30;

const MIN_POLL_INTERVAL_SECONDS: u64 = 5;

pub(super) const MAX_POLL_INTERVAL_SECONDS: u64 = 10 * 60;

/// How long a poll loop may wait and how often it looks, as the step input
/// configures them. Each loop derives its own deadline from this.
#[derive(Clone, Copy, Debug)]
pub(super) struct PollBudget {
    /// Zero disables poll waits.
    pub(super) max_wait_seconds: u64,
    pub(super) poll_interval_seconds: u64,
}

impl PollBudget {
    pub(super) fn from_input(input: &Value) -> Result<Self, OrbitError> {
        Ok(Self {
            max_wait_seconds: bounded_u64(
                input,
                "max_wait_seconds",
                DEFAULT_MAX_WAIT_SECONDS,
                MAX_WAIT_SECONDS,
            )?,
            poll_interval_seconds: bounded_u64(
                input,
                "poll_interval_seconds",
                DEFAULT_POLL_INTERVAL_SECONDS,
                MAX_POLL_INTERVAL_SECONDS,
            )?
            .max(MIN_POLL_INTERVAL_SECONDS),
        })
    }
}

/// The seconds `millis` of waiting charge to a budget. Only whole seconds
/// count, for sleeps and elapsed time alike; the next elapsed read picks up
/// a partial second once it completes.
pub(super) fn charged_seconds(millis: u64) -> u64 {
    millis / 1000
}

/// Whether the completion budget expired before `error`'s read was answered.
pub(super) fn completion_budget_expired(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::CompletionBudgetExpired,
            ..
        }
    )
}
