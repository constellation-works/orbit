//! Failure markers and claim failure classification.

use serde::{Deserialize, Serialize};

use crate::workflow::run::MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE;
use crate::workflow::run::failure_classification_text;
use crate::workflow::run::{ANTIGRAVITY_MODEL_ACCESS_REFUSED_ERROR_CODE, BaselineRedHold};
use crate::workflow::{DeliveryRefusal, IMAGE_NOT_SEEN_ERROR_CODE, run};

/// Token a provider failure diagnostic carries when the provider itself could
/// not be used on this host — its CLI refused authentication, say — as
/// opposed to the agent failing the work [ORB-13941].
///
/// The CLI runner stamps it, bracketed, into the step's failure message; a
/// pull drain reads it back off the terminal leaf to release the claim and
/// exclude the crew for its window instead of failing the owner's task.
pub const PROVIDER_UNAVAILABLE_ERROR_CODE: &str = "provider_unavailable";

/// The bracketed marker form of [`PROVIDER_UNAVAILABLE_ERROR_CODE`].
pub const PROVIDER_UNAVAILABLE_MARKER: &str = "[provider_unavailable]";

/// Token a provider failure diagnostic carries when the provider itself said
/// the account hit a usage limit — a session, weekly, spend or credit cap —
/// as opposed to the agent failing the work [ORB-14695].
///
/// It is a kind of [`PROVIDER_UNAVAILABLE_ERROR_CODE`]: step and final
/// recovery skip it, and a pull drain releases the claim without counting
/// the release against the task's release budget. The limit belongs to the
/// provider account, so a hold excludes every crew of that provider until the
/// reset the provider reported.
pub const PROVIDER_LIMIT_ERROR_CODE: &str = "provider_limit";

/// The bracketed marker form of [`PROVIDER_LIMIT_ERROR_CODE`].
pub const PROVIDER_LIMIT_MARKER: &str = "[provider_limit]";

/// Token a provider failure diagnostic carries when the provider itself said
/// the selected model has no capacity — Codex's `Selected model is at
/// capacity` — as opposed to the agent failing the work [ORB-14149].
///
/// It is a kind of [`PROVIDER_UNAVAILABLE_ERROR_CODE`]: step recovery skips it
/// and a pull drain releases the claim and excludes the crew for its window.
/// Final recovery skips it as well, since no decision about the task changes
/// provider capacity, so the failure handoff keeps the candidate for a resume.
pub const PROVIDER_CAPACITY_ERROR_CODE: &str = "provider_capacity";

/// The bracketed marker form of [`PROVIDER_CAPACITY_ERROR_CODE`].
pub const PROVIDER_CAPACITY_MARKER: &str = "[provider_capacity]";

/// Token a provider failure diagnostic carries when the provider's own
/// content policy refused the turn — Codex's cybersecurity content filter, a
/// Claude refusal — as opposed to the agent failing the work [ORB-14266].
///
/// It is not an unavailability: the provider works, it declined this task's
/// content, so a pull drain does not exclude the crew for its window. Step
/// and final recovery skip it (a repair agent on the same provider is refused
/// the same way), and the task goes back to the backlog with every crew of
/// that provider withheld for a while: a local run's finalization holds it,
/// and a claimed leaf releases its claim as a `provider` failure that the
/// owner holds the same way [ORB-15573].
pub const PROVIDER_REFUSAL_ERROR_CODE: &str = "provider_refusal";

/// The bracketed marker form of [`PROVIDER_REFUSAL_ERROR_CODE`].
pub const PROVIDER_REFUSAL_MARKER: &str = "[provider_refusal]";

/// Token a required-validation failure carries when a command could not find
/// a tool in the validation environment — exit 127, `command not found`, or a
/// guardrail's "is required" — as opposed to the candidate failing its checks
/// [ORB-13987].
///
/// No repair of the candidate can install a tool, so step and final recovery
/// skip it, the failure handoff keeps the candidate for `orbit job resume`
/// without opening a `[BLOCKED]` PR. A pull drain retains release evidence
/// while its owner holds the task for an operator decision.
pub const VALIDATION_ENVIRONMENT_ERROR_CODE: &str = "validation_environment";

/// The bracketed marker form of [`VALIDATION_ENVIRONMENT_ERROR_CODE`].
pub const VALIDATION_ENVIRONMENT_MARKER: &str = "[validation_environment]";

/// Token a step failure carries when a required check cannot run in the
/// lane that tried it and was not handed to the route that can run it: an
/// `orbit plugin test` inside a macOS worker, whose Seatbelt profile refuses
/// the plugin backend's own, run without a validation summary to defer
/// through [ORB-19224]. `orbit plugin test` prints the bracketed marker in
/// that refusal, and an agent that declares this code gets it stamped.
///
/// It is a kind of [`VALIDATION_ENVIRONMENT_ERROR_CODE`]: no repair of the
/// candidate changes the lane's sandbox, so step and final recovery skip it,
/// the failure handoff keeps the candidate, and a pull drain releases the
/// claim as an `environment` failure, which the owner holds for an operator.
pub const VALIDATION_ROUTE_UNAVAILABLE_ERROR_CODE: &str = "validation_route_unavailable";

/// The bracketed marker form of [`VALIDATION_ROUTE_UNAVAILABLE_ERROR_CODE`].
pub const VALIDATION_ROUTE_UNAVAILABLE_MARKER: &str = "[validation_route_unavailable]";

/// Token a step failure carries when a claimed leaf could not reach its
/// task's owner from where the step ran — the worker's owner route is masked
/// or the owner is unreachable — as opposed to the candidate failing
/// [ORB-14257]. The worker's owner route stamps it on a transport failure.
///
/// Inside the agent sandbox, which masks the SSH credentials, the nested
/// `orbit` raises it when its run's coordinator — the step runner's broker —
/// was not passed to it or had stopped [ORB-14260]. No repair agent can open
/// that route from the same sandbox, so step and final recovery skip it.
pub const OWNER_ROUTE_UNAVAILABLE_ERROR_CODE: &str = "owner_route_unavailable";

/// The bracketed marker form of [`OWNER_ROUTE_UNAVAILABLE_ERROR_CODE`].
///
/// Legacy only: records written before the typed step-failure code existed
/// carry this marker in their message text and no code field. No producer
/// stamps it into new messages; [`is_owner_route_unavailable`] is its single
/// remaining classification reader, for those old records.
pub const OWNER_ROUTE_UNAVAILABLE_MARKER: &str = "[owner_route_unavailable]";

/// Token a step failure carries when the implementer stopped because
/// recorded owner approval is still missing. The run holds for the
/// operator; another agent cannot record that approval. [ORB-23956]
pub const OWNER_SIGNOFF_REQUIRED_ERROR_CODE: &str = "owner_signoff_required";

/// Failure code a job loop declared `fail_when_exhausted` carries when it ran
/// out of iterations while its `break_when` never held.
pub const LOOP_EXHAUSTED_ERROR_CODE: &str = "loop_exhausted";

/// `error.code=` fragment the step diagnostic writes for
/// [`OWNER_SIGNOFF_REQUIRED_ERROR_CODE`], including the semicolon that
/// closes the code. A handoff that sees only the step message matches this.
pub(in crate::workflow::run) const OWNER_SIGNOFF_REQUIRED_DIAGNOSTIC_TOKEN: &str =
    "error.code=owner_signoff_required;";

/// Token a step failure carries when a resumed published delivery's deferred
/// footprint was still held by another task when its wait expired. The
/// editor never started and the published candidate was not judged, so the
/// run holds and the task returns to admission instead of failing.
///
/// Keyed on the typed code alone: the run-stopped refusal from the same wait
/// shares the `footprint_unavailable:` message prefix but carries no code,
/// and cancellation is never a hold.
pub const FOOTPRINT_UNAVAILABLE_ERROR_CODE: &str = "footprint_unavailable";

/// Token a step failure carries when an activity that inspects pinned source
/// natively (the task pilot) found no crew it may draw that can inspect:
/// no inspection-capable member in its pool or a higher tier, and a
/// `workflow.default_crew` that cannot inspect either [ORB-15792]. The
/// failure is configuration's, never the task's, so a pilot that ends on it
/// leaves its tasks unheld.
pub const INSPECTION_CREW_UNAVAILABLE_ERROR_CODE: &str = "inspection_crew_unavailable";

/// The generic code a failed step carries when no typed code names its
/// failure. Legacy inspection-crew failures were recorded with it (or with
/// no code at all), so [`is_inspection_crew_unavailable`] reads their
/// message text.
const PIPELINE_STEP_FAILED_ERROR_CODE: &str = "pipeline_step_failed";

/// The claimed leaf held after a disjoint primary checkout move.
pub const CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE: &str = "claimed_primary_checkout_moved";

/// Leads the failure Orbit raises when it refuses an implementer's handoff
/// before delivery: a malformed `unfiled_findings`, or a
/// `deferred_sandbox_validation` the delivery contract does not sanction
/// (a command outside the owner's gate list, say). The candidate never
/// reached delivery, so the task is blocked for an operator to requeue, but
/// the refusal says nothing about the executing host: a pull drain's failure
/// breaker does not count it [ORB-15639].
pub const CONTRACT_REFUSAL_MARKER: &str = "implementer output rejected before delivery";

/// Token a step failure carries when its outcome was inconclusive for a
/// reason that may not recur [ORB-14257]: claimed required validation stamps
/// it on a command that still could not reach the network after its reruns.
pub const TRANSIENT_FAILURE_ERROR_CODE: &str = "transient_failure";

/// The bracketed marker form of [`TRANSIENT_FAILURE_ERROR_CODE`].
pub const TRANSIENT_FAILURE_MARKER: &str = "[transient_failure]";

/// Token a step failure carries when the provider process produced no output
/// and used no CPU for its configured stall window. The outcome is transient:
/// the usual retry and recovery path still runs.
pub const STALLED_ERROR_CODE: &str = "stalled";

/// The bracketed marker form of [`STALLED_ERROR_CODE`].
pub const STALLED_MARKER: &str = "[stalled]";

/// Marker an owner call carries when the owner was reached but could not
/// serve it only because its own task store or database stayed locked past
/// its deadline (`lock_busy`), including an owner whose `orbit` exited at
/// startup reporting a locked store before it answered. The owner decided
/// nothing, and neither the executing host nor its crew is at fault, so a
/// claimed leaf it ends releases its claim as `transient` with
/// `owner_busy` set: its pull drain backs its claims off for a bounded time
/// instead of excluding the crew or suppressing the host for its window.
pub const OWNER_BUSY_MARKER: &str = "[owner_busy]";

/// Token a step failure carries when `SourceInspection`'s bounded full-ancestry
/// fetch timed out before the provider started. Only the host's typed
/// classification raises this hold.
pub const SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE: &str = "source_inspection_fetch_timeout";

/// Token a step failure carries when `worktree_setup` refused its own input
/// before it admitted any task: a task record or dependency bundle that cannot
/// be read, or an input value no retry makes valid. The task keeps its backlog
/// status, so a drain holds it until that input changes.
///
/// The host assigns it where the failure is raised. A fetch, lock, origin or
/// checkout-state failure never carries it: the same input may pass later.
pub const PRE_ADMISSION_SETUP_FAILED_ERROR_CODE: &str = "pre_admission_setup_failed";

/// The typed code a step failure carries beside its message.
///
/// Assigned at the step boundary from a provider outcome, declared
/// envelope or `OrbitError`. The step record retains it for recovery and
/// classification. Serializes as its plain code
/// string, so persisted and wire shapes keep the code's existing form.
/// New named codes join this enum as their markers are converted; an
/// arbitrary agent-declared code is preserved verbatim by
/// [`Self::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StepFailureCode {
    /// A claimed leaf could not reach its task's owner
    /// ([`OWNER_ROUTE_UNAVAILABLE_ERROR_CODE`]).
    OwnerRouteUnavailable,
    /// Native linked-worktree metadata is unwritable on the delivery host.
    WorktreeMetadataUnavailable,
    /// Recorded owner approval is still missing
    /// ([`OWNER_SIGNOFF_REQUIRED_ERROR_CODE`]). The run holds.
    OwnerSignoffRequired,
    /// A resumed published delivery's deferred footprint stayed held past
    /// its wait ([`FOOTPRINT_UNAVAILABLE_ERROR_CODE`]). The run holds.
    FootprintUnavailable,
    /// A confined claimed leaf observed disjoint primary checkout movement.
    ClaimedPrimaryCheckoutMoved,
    /// Muse's failed terminal refused access to the invoked model.
    MuseModelAccessRefused,
    /// Antigravity's failed terminal refused to select the invoked model.
    AntigravityModelAccessRefused,
    /// No crew an inspection-requiring activity may draw can inspect
    /// ([`INSPECTION_CREW_UNAVAILABLE_ERROR_CODE`]).
    InspectionCrewUnavailable,
    /// `SourceInspection`'s bounded full-ancestry fetch timed out before the
    /// provider started ([`SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE`]).
    SourceInspectionFetchTimeout,
    /// The host verified that a finished image-input turn did not return
    /// its canary code ([`IMAGE_NOT_SEEN_ERROR_CODE`]). Only the runner's
    /// canary check assigns it; a child's declaration of the same code is
    /// not evidence and is dropped where the declared code is ingested.
    ImageNotSeen,
    /// `worktree_setup` refused its own input before admitting a task
    /// ([`PRE_ADMISSION_SETUP_FAILED_ERROR_CODE`]).
    PreAdmissionSetupFailed,
    /// Any other agent- or host-declared code, preserved as declared.
    Other(String),
}

impl StepFailureCode {
    /// Parse a declared code string into its typed form, once, at the
    /// boundary where a step failure is ingested.
    #[must_use]
    pub fn parse(code: &str) -> Self {
        match code {
            OWNER_ROUTE_UNAVAILABLE_ERROR_CODE => Self::OwnerRouteUnavailable,
            "worktree_metadata_unavailable" => Self::WorktreeMetadataUnavailable,
            OWNER_SIGNOFF_REQUIRED_ERROR_CODE => Self::OwnerSignoffRequired,
            FOOTPRINT_UNAVAILABLE_ERROR_CODE => Self::FootprintUnavailable,
            CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE => Self::ClaimedPrimaryCheckoutMoved,
            MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE => Self::MuseModelAccessRefused,
            ANTIGRAVITY_MODEL_ACCESS_REFUSED_ERROR_CODE => Self::AntigravityModelAccessRefused,
            IMAGE_NOT_SEEN_ERROR_CODE => Self::ImageNotSeen,
            INSPECTION_CREW_UNAVAILABLE_ERROR_CODE => Self::InspectionCrewUnavailable,
            SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE => Self::SourceInspectionFetchTimeout,
            PRE_ADMISSION_SETUP_FAILED_ERROR_CODE => Self::PreAdmissionSetupFailed,
            other => Self::Other(other.to_string()),
        }
    }

    /// The code's string form, as the broker wire and agent envelope carry it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::OwnerRouteUnavailable => OWNER_ROUTE_UNAVAILABLE_ERROR_CODE,
            Self::WorktreeMetadataUnavailable => "worktree_metadata_unavailable",
            Self::OwnerSignoffRequired => OWNER_SIGNOFF_REQUIRED_ERROR_CODE,
            Self::FootprintUnavailable => FOOTPRINT_UNAVAILABLE_ERROR_CODE,
            Self::ClaimedPrimaryCheckoutMoved => CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE,
            Self::MuseModelAccessRefused => MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE,
            Self::AntigravityModelAccessRefused => ANTIGRAVITY_MODEL_ACCESS_REFUSED_ERROR_CODE,
            Self::ImageNotSeen => IMAGE_NOT_SEEN_ERROR_CODE,
            Self::InspectionCrewUnavailable => INSPECTION_CREW_UNAVAILABLE_ERROR_CODE,
            Self::SourceInspectionFetchTimeout => SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE,
            Self::PreAdmissionSetupFailed => PRE_ADMISSION_SETUP_FAILED_ERROR_CODE,
            Self::Other(code) => code,
        }
    }

    /// Whether this code says a claimed worker could not reach its owner.
    #[must_use]
    pub const fn is_owner_route_unavailable(&self) -> bool {
        matches!(self, Self::OwnerRouteUnavailable)
    }

    /// Whether this code says the provider refused the invoked model.
    #[must_use]
    pub const fn is_model_access_refused(&self) -> bool {
        matches!(
            self,
            Self::MuseModelAccessRefused | Self::AntigravityModelAccessRefused
        )
    }
}

impl std::fmt::Display for StepFailureCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl From<&str> for StepFailureCode {
    fn from(code: &str) -> Self {
        Self::parse(code)
    }
}

impl From<String> for StepFailureCode {
    fn from(code: String) -> Self {
        match code.as_str() {
            OWNER_ROUTE_UNAVAILABLE_ERROR_CODE => Self::OwnerRouteUnavailable,
            "worktree_metadata_unavailable" => Self::WorktreeMetadataUnavailable,
            OWNER_SIGNOFF_REQUIRED_ERROR_CODE => Self::OwnerSignoffRequired,
            FOOTPRINT_UNAVAILABLE_ERROR_CODE => Self::FootprintUnavailable,
            CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE => Self::ClaimedPrimaryCheckoutMoved,
            MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE => Self::MuseModelAccessRefused,
            ANTIGRAVITY_MODEL_ACCESS_REFUSED_ERROR_CODE => Self::AntigravityModelAccessRefused,
            IMAGE_NOT_SEEN_ERROR_CODE => Self::ImageNotSeen,
            INSPECTION_CREW_UNAVAILABLE_ERROR_CODE => Self::InspectionCrewUnavailable,
            SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE => Self::SourceInspectionFetchTimeout,
            PRE_ADMISSION_SETUP_FAILED_ERROR_CODE => Self::PreAdmissionSetupFailed,
            _ => Self::Other(code),
        }
    }
}

impl From<StepFailureCode> for String {
    fn from(code: StepFailureCode) -> Self {
        code.as_str().to_string()
    }
}

impl Serialize for StepFailureCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StepFailureCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

/// Why a claimed leaf ended without its typed handoff, as its settlement
/// carries it to the owner [ORB-14257].
///
/// Candidate and task-input failures fail the claim. External prerequisites
/// ([`Self::requires_operator_decision`]) retain release evidence for host
/// suppression but also block the task immediately. Other classes release to
/// backlog within a per-task budget.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ClaimFailureClass {
    /// The candidate failed: its implementation, checks or review.
    Candidate,
    /// The task should not be done as written, or is obsolete.
    TaskInput,
    /// The executing host lacked something the work needs (a validation
    /// tool, a nested sandbox).
    Environment,
    /// Required validation fails on the base as well as on the candidate.
    BaselineRed,
    /// An inconclusive outcome that may not recur, a leaf whose worker died,
    /// a push the forge kept refusing ([`super::super::ForgeUnavailableHold`]),
    /// or an agent an Orbit upgrade refused mid-step
    /// ([`super::super::UPGRADE_PENDING_MARKER`]).
    Transient,
    /// An operator cancelled the launched leaf.
    OperatorCancel,
    /// The leaf could not reach the task's owner from where it ran.
    OwnerRoute,
    /// The crew's provider could not be used on the executing host, or its
    /// content policy refused the task (`ClaimFailure::provider_refusal`).
    Provider,
    /// The leaf's committed candidate could not be synchronized onto a base
    /// that moved under it, and conflict recovery did not resolve it. The
    /// candidate is kept for the next claim to carry onto the new base.
    BaseConflict,
}

impl ClaimFailureClass {
    /// The class a typed step failure names, or `None` for an untyped one.
    /// A provider's refusal is a `provider` failure, as its unavailability
    /// is. A red base counts only when the failure carries its
    /// [hold](super::super::BaselineRedHold), which the owner needs to lift it.
    #[must_use]
    pub fn of_step_failure(error_code: Option<&str>, message: Option<&str>) -> Option<Self> {
        // Parse the string code once at this boundary; typed callers use
        // [`Self::of_step_failure_code`] directly.
        Self::of_step_failure_code(error_code.map(StepFailureCode::parse).as_ref(), message)
    }

    /// [`Self::of_step_failure`] for a failure that already carries its
    /// typed [`StepFailureCode`]. The owner-route branch matches on the
    /// typed code; the sibling codes not yet converted keep their
    /// string/marker classification.
    #[must_use]
    pub fn of_step_failure_code(
        failure_code: Option<&StepFailureCode>,
        message: Option<&str>,
    ) -> Option<Self> {
        let error_code = failure_code.map(StepFailureCode::as_str);
        let typed = |code: &str, marker: &str| {
            error_code == Some(code)
                || message
                    .is_some_and(|message| failure_classification_text(message).contains(marker))
        };
        if matches!(
            failure_code,
            Some(StepFailureCode::WorktreeMetadataUnavailable)
        ) {
            Some(Self::Environment)
        } else if error_code
            .and_then(DeliveryRefusal::from_error_code)
            .is_some_and(DeliveryRefusal::is_claimed_candidate_hold)
        {
            // A retained stale-branch setup refusal protects unexplained history
            // and requires operator inspection before another attempt.
            Some(Self::Environment)
        } else if is_provider_failure(error_code, message) {
            Some(Self::Provider)
        } else if is_validation_environment_failure(error_code, message) {
            Some(Self::Environment)
        } else if is_owner_route_unavailable(failure_code, message) {
            Some(Self::OwnerRoute)
        } else if run::is_baseline_red_failure(error_code, message)
            && message.and_then(BaselineRedHold::from_text).is_some()
        {
            Some(Self::BaselineRed)
        } else if is_footprint_unavailable(error_code, message)
            || error_code == Some(CLAIMED_PRIMARY_CHECKOUT_MOVED_ERROR_CODE)
            || typed(STALLED_ERROR_CODE, STALLED_MARKER)
            || typed(TRANSIENT_FAILURE_ERROR_CODE, TRANSIENT_FAILURE_MARKER)
            || run::is_forge_unavailable(error_code, message)
            || error_code.and_then(DeliveryRefusal::from_error_code)
                == Some(DeliveryRefusal::ForgeObservationUnavailable)
            || run::is_upgrade_pending(error_code, message)
        {
            Some(Self::Transient)
        } else {
            None
        }
    }

    /// The class's wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::TaskInput => "task_input",
            Self::Environment => "environment",
            Self::BaselineRed => "baseline_red",
            Self::Transient => "transient",
            Self::OperatorCancel => "operator_cancel",
            Self::OwnerRoute => "owner_route",
            Self::Provider => "provider",
            Self::BaseConflict => "base_conflict",
        }
    }

    /// Whether the leaf fails its claim instead of sending release evidence.
    #[must_use]
    pub const fn blocks(self) -> bool {
        matches!(self, Self::Candidate | Self::TaskInput)
    }

    /// Whether a prerequisite outside the worker's reach needs an operator
    /// before another attempt. Keep release evidence for these classes so
    /// the failed host remains suppressed even while the task is blocked.
    #[must_use]
    pub const fn requires_operator_decision(self) -> bool {
        matches!(self, Self::Environment | Self::OwnerRoute)
    }

    /// Whether a release of this class counts against the task's release
    /// budget. Releases that do not already require an operator count; the
    /// third blocks the task until a human decides what should change. A `provider`
    /// release for a usage limit is the exception the release itself carries,
    /// since a limit says nothing about the task [ORB-14695].
    #[must_use]
    pub const fn budgeted(self) -> bool {
        !self.blocks() && !self.requires_operator_decision()
    }

    /// Whether the owner withholds the released task from the same drain for
    /// the rest of its window. An operator cancel suppresses only that task;
    /// failures that exclude its crew also prevent an immediate repull when
    /// the release arrives after the drain built its next request. A release
    /// carrying a forge hold is an exception the release itself records.
    #[must_use]
    pub const fn suppresses_task_repull(self) -> bool {
        matches!(self, Self::OperatorCancel) || self.excludes_crew()
    }

    /// Whether the executing drain stops running the leaf's crew for the
    /// rest of its window. An operator cancel, a red base and a base conflict
    /// exclude neither the crew nor the host. Neither does a `transient`
    /// release that carries a forge hold [ORB-14634] or a
    /// `provider` release for a content refusal [ORB-15573].
    #[must_use]
    pub const fn excludes_crew(self) -> bool {
        matches!(
            self,
            Self::Environment | Self::Transient | Self::OwnerRoute | Self::Provider
        )
    }

    /// Whether the failure is the executing host's whatever crew runs there —
    /// a validation environment it lacks, an owner it cannot reach — so the
    /// drain stops claiming work on that host for the rest of its window,
    /// and the owner admits nothing more to that drain.
    #[must_use]
    pub const fn suppresses_host(self) -> bool {
        matches!(self, Self::Environment | Self::OwnerRoute)
    }
}

/// Whether a step failure says its provider could not be used on this host.
///
/// A [provider capacity](PROVIDER_CAPACITY_ERROR_CODE) failure and a
/// [usage limit](PROVIDER_LIMIT_ERROR_CODE) are kinds of unavailability, so
/// this is true for them too.
#[must_use]
pub fn is_provider_unavailable(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(PROVIDER_UNAVAILABLE_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(PROVIDER_UNAVAILABLE_MARKER)
        })
        || is_provider_capacity_exhausted(error_code, message)
        || is_provider_limit(error_code, message)
}

/// Whether a step failure says its provider's account hit a usage limit.
#[must_use]
pub fn is_provider_limit(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(PROVIDER_LIMIT_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(PROVIDER_LIMIT_MARKER)
        })
}

/// Whether a step failure says its provider's selected model was at capacity.
#[must_use]
pub fn is_provider_capacity_exhausted(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(PROVIDER_CAPACITY_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(PROVIDER_CAPACITY_MARKER)
        })
}

/// Whether a step failure says its provider's content policy refused the turn.
#[must_use]
pub fn is_provider_refusal(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(PROVIDER_REFUSAL_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(PROVIDER_REFUSAL_MARKER)
        })
}

/// Whether a step failure is the provider's rather than the work's: it was
/// [unavailable](is_provider_unavailable) (capacity and usage limits
/// included) or
/// [refused](is_provider_refusal) the turn.
#[must_use]
pub fn is_provider_failure(error_code: Option<&str>, message: Option<&str>) -> bool {
    is_provider_unavailable(error_code, message) || is_provider_refusal(error_code, message)
}

/// Whether a step failure says required validation lacked a tool, or could
/// not run where the step ran ([`is_validation_route_unavailable`]).
#[must_use]
pub fn is_validation_environment_failure(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(VALIDATION_ENVIRONMENT_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(VALIDATION_ENVIRONMENT_MARKER)
        })
        || is_validation_route_unavailable(error_code, message)
}

/// Whether a step failure says a required check could not run in its lane.
#[must_use]
pub fn is_validation_route_unavailable(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(VALIDATION_ROUTE_UNAVAILABLE_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(VALIDATION_ROUTE_UNAVAILABLE_MARKER)
        })
}

/// Whether a step failure is the wait-expired deferred-footprint refusal.
/// Only the typed `error_code` decides; `message` is never read, so the
/// run-stopped refusal that shares its prefix stays a failure.
#[must_use]
pub fn is_footprint_unavailable(error_code: Option<&str>, _message: Option<&str>) -> bool {
    error_code == Some(FOOTPRINT_UNAVAILABLE_ERROR_CODE)
}

/// Whether a step failure says a claimed worker could not reach its owner.
///
/// A present typed code decides alone. The bracketed-marker check is the
/// documented legacy fallback for a record with no code field, written
/// before the typed code existed; it lives only here.
#[must_use]
pub fn is_owner_route_unavailable(
    error_code: Option<&StepFailureCode>,
    message: Option<&str>,
) -> bool {
    match error_code {
        Some(code) => code.is_owner_route_unavailable(),
        None => message.is_some_and(|message| {
            failure_classification_text(message).contains(OWNER_ROUTE_UNAVAILABLE_MARKER)
        }),
    }
}

/// Whether a step failure says no crew its inspection-requiring activity
/// may draw can inspect ([`INSPECTION_CREW_UNAVAILABLE_ERROR_CODE`]).
///
/// A typed code decides alone. The message-token check is the documented
/// legacy fallback for a record written before the typed code existed: it
/// applies only when the record carries no code or the generic
/// `pipeline_step_failed`, and it lives only here.
#[must_use]
// compat-until: 2027-01-09 (1d2fadbe81, ORB-35372)
pub fn is_inspection_crew_unavailable(
    error_code: Option<&str>,
    error_message: Option<&str>,
) -> bool {
    match error_code {
        Some(INSPECTION_CREW_UNAVAILABLE_ERROR_CODE) => true,
        None | Some(PIPELINE_STEP_FAILED_ERROR_CODE) => error_message
            .is_some_and(|message| message.contains(INSPECTION_CREW_UNAVAILABLE_ERROR_CODE)),
        Some(_) => false,
    }
}

/// Whether a step stopped because recorded owner approval is still missing.
///
/// An `error_code` equal to [`OWNER_SIGNOFF_REQUIRED_ERROR_CODE`] decides.
/// The diagnostic fragment is the fallback for a handoff that received only
/// the step message: that message writes `error.code=owner_signoff_required;`
/// and is not itself a typed code. This is not an owner-route failure.
#[must_use]
pub fn is_owner_signoff_required(error_code: Option<&str>, message: Option<&str>) -> bool {
    error_code == Some(OWNER_SIGNOFF_REQUIRED_ERROR_CODE)
        || message.is_some_and(|message| {
            failure_classification_text(message).contains(OWNER_SIGNOFF_REQUIRED_DIAGNOSTIC_TOKEN)
        })
}

/// Whether a failure is Orbit's refusal of an implementer's handoff
/// ([`CONTRACT_REFUSAL_MARKER`]).
#[must_use]
pub fn is_contract_refusal(message: &str) -> bool {
    failure_classification_text(message).contains(CONTRACT_REFUSAL_MARKER)
}

/// Whether a step failure says its owner call lost to the owner's own
/// lock-wait deadline ([`OWNER_BUSY_MARKER`]).
#[must_use]
pub fn is_owner_busy(message: Option<&str>) -> bool {
    message.is_some_and(|message| failure_classification_text(message).contains(OWNER_BUSY_MARKER))
}
