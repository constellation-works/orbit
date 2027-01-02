//! Event names, writer labels and time limits of decision requests.

#[cfg(doc)]
use super::{DecisionApplied, DecisionRequest, ModelAnswerConfirmation};
#[cfg(doc)]
use crate::task::decision::request::DecisionGate;

/// History event that raises a [`DecisionRequest`].
pub const DECISION_REQUESTED_EVENT: &str = "decision_requested";

/// History event with the id of a plugin request the raiser withdrew.
pub const DECISION_WITHDRAWN_EVENT: &str = "decision_withdrawn";

/// History event retiring a request, with its id in the note.
pub const DECISION_SUPERSEDED_EVENT: &str = "decision_superseded";

/// Optional reason written alongside a supersession, linked by the request id.
pub(in crate::task::decision::request) const DECISION_SUPERSESSION_REASON_EVENT: &str =
    "decision_supersession_reason";

/// History event that records an applied answer to a [`DecisionRequest`].
pub const DECISION_ANSWERED_EVENT: &str = "decision_answered";

/// History event that records what a plugin request's apply tool did once
/// its answer was recorded. The note is a [`DecisionApplied`] record.
pub const DECISION_APPLIED_EVENT: &str = "decision_applied";

/// Grace past the apply tool's timeout before a still-pending apply reads
/// `unknown`, in seconds.
pub const DECISION_APPLY_UNKNOWN_GRACE_SECS: i64 = 60;

/// History event that re-opens a precedent answer. A later human answer
/// clears it. Restoring status without this event does not reopen a request.
pub const DECISION_REOPENED_EVENT: &str = "decision_reopened";

/// Writer label of an answer applied from an operator-approved corpus rule.
/// It is not a human answer and the human apply path refuses it.
pub const PRECEDENT_ACTOR: &str = "precedent";

/// Writer label of an answer the decision model applied. It is an automation
/// actor ([`crate::identity::is_automation_actor`]), so no guard that needs a
/// human resolution accepts it, and the human apply path refuses it.
/// [ORB-22808] Decision assistance was removed: nothing writes model answers
/// any more, and the model-answer records stay so earlier history still reads.
pub const MODEL_ANSWER_ACTOR: &str = "model";

/// History event a human writes when confirming a model answer through its
/// [`DecisionGate::ModelAnswerReview`] request. The note is a
/// [`ModelAnswerConfirmation`]; only a confirmed model answer is precedent.
pub const DECISION_MODEL_CONFIRMED_EVENT: &str = "decision_model_confirmed";

/// Status-note marker on the bookkeeping status moves a precedent answer
/// and its reversal write. Those moves must not permanently supersede the
/// request: the reversal puts the task back and the request reads open again.
pub const PRECEDENT_BOOKKEEPING_NOTE: &str = "precedent-bookkeeping";

/// History event that records a decision token consumed by a refused
/// submission that had already authenticated (design
/// `docs/design/human-decision-channel/2_design.md` §2.3). The note names
/// the request and the token's SHA-256 fingerprint, never the token.
pub const DECISION_TOKEN_CONSUMED_EVENT: &str = "decision_token_consumed";

/// Default lifetime of a decision request, in hours.
pub const DEFAULT_DECISION_REQUEST_TTL_HOURS: i64 = 72;

/// How close to expiry an open request must be for the decision digest
/// to return it as nearing expiry, in hours.
pub const DECISION_DIGEST_EXPIRY_WINDOW_HOURS: i64 = 24;
