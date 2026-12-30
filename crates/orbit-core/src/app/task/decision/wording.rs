//! The words an open request of final recovery is shown with.
//!
//! Final recovery writes the answers `done` and `dismiss` itself and stores
//! them in full. A person who decides reads one short sentence for each, chosen
//! here when the request is shown, so an entry opened earlier reads like a new
//! one. The stored text stays: decision rules match it. An answer is shown as it
//! is stored when its text is not one of final recovery's own, as an agent's
//! proposal never is.

use orbit_types::task::{DecisionAnswer, DecisionGate, DecisionRequest, DecisionRequestState};
use std::borrow::Cow;

use super::candidate_disposition::CANDIDATE_DISCARDED_PHRASE;

/// The answer that lets a new run take the task.
const TRY_AGAIN: &str = "Try again";

/// The answer that changes nothing.
const LEAVE_STOPPED: &str = "Leave it stopped";

/// The answer that sends a published pull request back for its next run, as
/// final recovery stores it.
pub(in crate::app::task) const RESUME_PR_LABEL: &str = "Requeue — resume the pull request";

/// Final recovery's own answers: the ID and label it stores, and the label and
/// consequence a reader sees. A condition on an answer stays in its sentence.
const SHORT_WORDS: [(&str, &str, &str, &str); 5] = [
    (
        "done",
        "Done — requeue",
        TRY_AGAIN,
        "Press this once it is done. A new run then works on the task.",
    ),
    (
        "done",
        "Requeue the task",
        TRY_AGAIN,
        "A new run works on the task.",
    ),
    (
        "done",
        RESUME_PR_LABEL,
        TRY_AGAIN,
        "A new run goes on with the pull request. Refused until every required check has passed.",
    ),
    (
        "dismiss",
        "Keep blocked",
        LEAVE_STOPPED,
        "Nothing runs. The task stays blocked.",
    ),
    (
        "dismiss",
        "Keep blocked — resume the held run",
        LEAVE_STOPPED,
        "Nothing runs until the held run is resumed. The pull request is kept.",
    ),
];

/// The label and consequence to show for `answer` of `request`.
pub(crate) fn shown_answer<'a>(
    request: &DecisionRequest,
    answer: &'a DecisionAnswer,
) -> (Cow<'a, str>, Cow<'a, str>) {
    let stored = (
        Cow::Borrowed(answer.label.as_str()),
        Cow::Borrowed(answer.consequence.as_str()),
    );
    if !is_open_final_recovery(request) {
        return stored;
    }
    // An answer that also gives up a reviewed change says so behind its label.
    let suffix = format!(" ({CANDIDATE_DISCARDED_PHRASE})");
    let (label, discards) = match answer.label.strip_suffix(&suffix) {
        Some(label) => (label, true),
        None => (answer.label.as_str(), false),
    };
    let own = SHORT_WORDS
        .iter()
        .find(|(id, own, _, _)| *id == answer.id && *own == label);
    match own {
        Some((_, _, label, sentence)) if discards => (
            Cow::Borrowed(label),
            Cow::Owned(format!(
                "{sentence} The reviewed {CANDIDATE_DISCARDED_PHRASE}."
            )),
        ),
        Some((_, _, label, sentence)) => (Cow::Borrowed(label), Cow::Borrowed(sentence)),
        None => stored,
    }
}

/// What `request` asks a person to do, naming its answers as they are shown.
pub(crate) fn shown_human_action(request: &DecisionRequest) -> Option<Cow<'_, str>> {
    let action = request.human_action.as_deref()?;
    let quoted = format!("\"{RESUME_PR_LABEL}\"");
    Some(
        if is_open_final_recovery(request) && action.contains(&quoted) {
            Cow::Owned(action.replace(&quoted, &format!("\"{TRY_AGAIN}\"")))
        } else {
            Cow::Borrowed(action)
        },
    )
}

fn is_open_final_recovery(request: &DecisionRequest) -> bool {
    request.gate == DecisionGate::BlockTriage
        && request.state == DecisionRequestState::Open
        && request.raised_by == "final_recovery"
}
