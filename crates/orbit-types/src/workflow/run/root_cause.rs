//! What a run's unsuccessful outcome actually was [ORB-15202].
//!
//! A gate or auto parent fails in `pipeline_success_guard` whenever a child
//! does, so one leaf failure used to read as three failed runs, each nesting
//! the text of the one below. A cascaded parent failure records the leaf it
//! echoes as a typed [`RunRootCause`] instead, so a reader can fold it into
//! one incident.
//!
//! Some unsuccessful leaves are not failures at all: a required check red on
//! the base kept the candidate, and a before-landing review refusal left the
//! pull request open for a recorded decision. Typed completion and landing
//! refusals also deliberately park delivery. [`HeldFailure`] names those, so
//! the run ends `held` rather than `failed`.
//!
//! [ORB-15517] Nor is a claimed leaf its provider's usage limit stopped: the
//! claim goes back to its owner, and the leaf holds on the provider and the
//! reset it reported ([`HeldFailure::of_claimed_leaf`]).
//! Owner-local runs also hold on capacity, usage limits, an unusable
//! provider (an expired login, say), provider refusals, and Orbit upgrade
//! refusals (`upgrade_pending`): admission can choose another crew or wait
//! for the upgrade while the task keeps its hold, so the held attempt is
//! not counted as a failed run.

use serde::{Deserialize, Serialize};

use super::DeliveryRefusal;
use super::agent_blocker::{
    TASK_BLOCKED_BY_AGENT_ERROR_CODE, UPGRADE_PENDING_ERROR_CODE, is_task_blocked_by_agent,
    is_upgrade_pending,
};
use super::baseline::{BASELINE_RED_ERROR_CODE, is_baseline_red_failure};
use super::failure_classification_text;
use super::provider_hold::{ProviderFailureClass, ProviderLimitFailure, failed_provider};
use super::state::{
    CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE, FOOTPRINT_UNAVAILABLE_ERROR_CODE,
    OWNER_SIGNOFF_REQUIRED_ERROR_CODE, PROVIDER_CAPACITY_ERROR_CODE, PROVIDER_LIMIT_ERROR_CODE,
    PROVIDER_REFUSAL_ERROR_CODE, PROVIDER_UNAVAILABLE_ERROR_CODE,
    SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE, is_footprint_unavailable,
    is_owner_signoff_required, is_provider_limit,
};
use crate::workflow::review::REVIEW_LANDING_DECISION_PENDING;
use crate::workflow::{JobRun, JobRunState};

/// Error code a held run's diagnostic step records when a before-landing
/// review refusal left its pull request open for a recorded decision.
pub const REVIEW_DECISION_PENDING_ERROR_CODE: &str = "review_decision_pending";

/// An agent held before provider launch because Git object links escape the store.
pub const GIT_OBJECT_LINK_ESCAPE_ERROR_CODE: &str = "git_object_link_escape";

/// Error code of a blocking child its parent cancelled because the parent's
/// wait on it expired. The child's failure handoff keeps its candidate under
/// this code, and the parent's wait result leads its error with it.
pub const CHILD_TIMEOUT_ERROR_CODE: &str = "child_timeout";

/// Error code of a run the host manager stopped. With recorded sender
/// evidence, the run is `held`, not `interrupted`, and failure queries do not
/// count it. A supervisor-observed non-signal crash of a running worker is
/// `failed` without `worker_terminated`; a pending worker exit is interrupted
/// startup. Stale-owner reconciliation can instead record a dead worker as
/// `interrupted` with that code. If reconciliation finalizes before
/// the sender evidence is recorded, later evidence does not rewrite the state.
pub const OPERATOR_STOPPED_ERROR_CODE: &str = "operator_stopped";

/// The leaf failure a cascaded parent failure echoes.
///
/// Every field is always serialized, null when unknown, so readers can rely
/// on the shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRootCause {
    /// The run that failed on its own, not because a child did.
    pub leaf_run_id: String,
    /// The task that run delivered, when its input names one.
    #[serde(default)]
    pub task_id: Option<String>,
    /// The leaf step that failed, when it is known.
    #[serde(default)]
    pub step: Option<String>,
    /// The typed failure code, when the leaf recorded one.
    #[serde(default)]
    pub code: Option<String>,
}

/// A run outcome that stopped delivery without a failure: the run ends
/// `held` and its parents' success guards pass it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldFailure {
    /// A required check fails on the base exactly as on the candidate; the
    /// candidate is kept and its task held until the base passes.
    BaselineRed,
    /// A before-landing review did not approve; the pull request stays open
    /// and unmerged until a recorded decision lands it.
    DecisionPending,
    /// The provider account hit its usage limit; the task waits for another
    /// crew or the reset. A claimed leaf releases its claim to the owner.
    ProviderLimit,
    /// An owner-local run's selected model had no capacity; the task waits
    /// for another crew or the capacity backoff to end.
    ProviderCapacity,
    /// An owner-local run's provider was unusable on this host, such as an
    /// expired login; the task waits for another crew or for the login to be
    /// renewed, and no step is counted as a work failure.
    ProviderUnavailable,
    /// An owner-local provider refused the request; the task waits for another provider.
    ProviderRefusal,
    /// An owner-local run's agent step was refused by Orbit's upgrade
    /// admission (`upgrade_pending`). The candidate is kept and the task
    /// returns to the backlog (or blocks on the episode's third refusal)
    /// without counting the run as a failure.
    UpgradePending,
    /// An implementer declared a blocker; the task awaits an operator.
    AgentBlocker,
    /// Recorded owner approval is still missing
    /// ([`OWNER_SIGNOFF_REQUIRED_ERROR_CODE`]). The task waits for the
    /// operator and the run does not fail. The declared message stays the
    /// reason.
    OwnerSignoffRequired,
    /// A typed fail-closed delivery decision left its candidate parked.
    DeliveryRefused(DeliveryRefusal),
    /// A resumed published delivery's deferred footprint was still held by
    /// another task when its wait expired. No editor started and the
    /// published candidate was not judged; the task returns to admission
    /// and a later run retries once the locks clear.
    FootprintUnavailable,
    /// An agent's sandbox refused a verified Git object link outside the store.
    /// Only the host's typed refusal sets this hold.
    GitObjectLinkEscape,
    /// `SourceInspection`'s bounded full-ancestry fetch timed out before the
    /// provider started. Only the host's typed timeout sets this hold.
    SourceInspectionFetchTimeout,
    /// A confined claimed leaf observed a primary commit move disjoint from
    /// its unchanged assigned checkout. The owner can admit another attempt.
    ClaimedPrimaryCheckoutMoved,
}

impl HeldFailure {
    /// The hold an unsuccessful run's diagnostic names, if it is one.
    #[must_use]
    pub fn of(error_code: Option<&str>, message: Option<&str>) -> Option<Self> {
        if is_task_blocked_by_agent(error_code, message) {
            return Some(Self::AgentBlocker);
        }
        if let Some(refusal) = error_code.and_then(DeliveryRefusal::from_error_code) {
            return Some(Self::DeliveryRefused(refusal));
        }
        if is_baseline_red_failure(error_code, message) {
            return Some(Self::BaselineRed);
        }
        let pending = error_code == Some(REVIEW_DECISION_PENDING_ERROR_CODE)
            || message.is_some_and(|message| {
                failure_classification_text(message).contains(REVIEW_LANDING_DECISION_PENDING)
            });
        if pending {
            return Some(Self::DecisionPending);
        }
        // [ORB-23956] Recorded owner approval is still missing. The run holds
        // and the declared message stays the reason.
        if is_owner_signoff_required(error_code, message) {
            return Some(Self::OwnerSignoffRequired);
        }
        // Keyed on the typed code alone: the run-stopped refusal from the
        // same footprint wait shares its message prefix and is not a hold.
        is_footprint_unavailable(error_code, message).then_some(Self::FootprintUnavailable)
    }

    /// [`Self::of`] for an owner-local run, where upgrade refusals, capacity,
    /// usage limits and an unusable provider or refusal return the task to
    /// admission under its hold.
    #[must_use]
    pub fn of_local(error_code: Option<&str>, message: Option<&str>) -> Option<Self> {
        Self::of(error_code, message)
            .or_else(|| is_upgrade_pending(error_code, message).then_some(Self::UpgradePending))
            .or_else(|| match ProviderFailureClass::of(error_code, message) {
                Some(ProviderFailureClass::Capacity) => Some(Self::ProviderCapacity),
                Some(ProviderFailureClass::Limit) => Some(Self::ProviderLimit),
                Some(ProviderFailureClass::Unavailable) => Some(Self::ProviderUnavailable),
                Some(ProviderFailureClass::Refusal) => Some(Self::ProviderRefusal),
                _ => None,
            })
    }

    /// [`Self::of`] for a claimed leaf, which can also hold on a disjoint
    /// primary checkout move or a provider usage limit.
    #[must_use]
    pub fn of_claimed_leaf(error_code: Option<&str>, message: Option<&str>) -> Option<Self> {
        Self::of(error_code, message)
            .or_else(|| {
                (error_code == Some(CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE))
                    .then_some(Self::ClaimedPrimaryCheckoutMoved)
            })
            .or_else(|| is_provider_limit(error_code, message).then_some(Self::ProviderLimit))
    }

    /// The error code the held run's diagnostic step records.
    #[must_use]
    pub fn error_code(self) -> &'static str {
        match self {
            Self::AgentBlocker => TASK_BLOCKED_BY_AGENT_ERROR_CODE,
            Self::OwnerSignoffRequired => OWNER_SIGNOFF_REQUIRED_ERROR_CODE,
            Self::BaselineRed => BASELINE_RED_ERROR_CODE,
            Self::DecisionPending => REVIEW_DECISION_PENDING_ERROR_CODE,
            Self::ProviderLimit => PROVIDER_LIMIT_ERROR_CODE,
            Self::ProviderCapacity => PROVIDER_CAPACITY_ERROR_CODE,
            Self::ProviderUnavailable => PROVIDER_UNAVAILABLE_ERROR_CODE,
            Self::ProviderRefusal => PROVIDER_REFUSAL_ERROR_CODE,
            Self::UpgradePending => UPGRADE_PENDING_ERROR_CODE,
            Self::DeliveryRefused(refusal) => refusal.error_code(),
            Self::FootprintUnavailable => FOOTPRINT_UNAVAILABLE_ERROR_CODE,
            Self::GitObjectLinkEscape => GIT_OBJECT_LINK_ESCAPE_ERROR_CODE,
            Self::SourceInspectionFetchTimeout => SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE,
            Self::ClaimedPrimaryCheckoutMoved => CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE,
        }
    }

    /// The held run's diagnostic text for `message`, the failure it held on.
    /// A usage limit leads with the provider and the reset it reported, and
    /// keeps the provider's own text after them. Every other hold, including
    /// a missing owner approval, keeps `message` unchanged.
    #[must_use]
    pub fn diagnostic(self, message: &str) -> String {
        if self != Self::ProviderLimit {
            return message.to_string();
        }
        let provider = failed_provider(message).map_or_else(
            || "an unnamed provider".to_string(),
            |name| format!("`{name}`"),
        );
        let reset = ProviderLimitFailure::from_text(message)
            .and_then(|limit| limit.resets_at)
            .map_or_else(
                || "the provider reported no reset time".to_string(),
                |at| {
                    format!(
                        "it resets at {}",
                        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    )
                },
            );
        format!(
            "held on a provider usage limit: {provider} reported its account's usage limit and \
             {reset}; the task waits for another admission and nothing failed. {}",
            message.trim()
        )
    }
}

/// Whether this run recorded the host's Git object link escape hold.
#[must_use]
pub fn is_git_object_link_escape_held(run: &JobRun) -> bool {
    run.state == JobRunState::Held
        && run.steps.iter().any(|step| {
            step.state == JobRunState::Held
                && step.error_code.as_deref() == Some(GIT_OBJECT_LINK_ESCAPE_ERROR_CODE)
        })
}

/// Whether this run recorded a bounded source-inspection fetch timeout hold.
#[must_use]
pub fn is_source_inspection_fetch_timeout_held(run: &JobRun) -> bool {
    run.state == JobRunState::Held
        && run.steps.iter().any(|step| {
            step.state == JobRunState::Held
                && step.error_code.as_deref() == Some(SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE)
        })
}

/// Whether `state` and `error_code` record a host-manager stop: `held` under
/// [`OPERATOR_STOPPED_ERROR_CODE`].
#[must_use]
pub fn is_operator_stopped(state: JobRunState, error_code: Option<&str>) -> bool {
    state == JobRunState::Held && error_code == Some(OPERATOR_STOPPED_ERROR_CODE)
}
