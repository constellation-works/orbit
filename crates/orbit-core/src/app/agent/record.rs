//! Readers of the task records every scorecard counts from: implementation
//! run spans, spec signals, rework causes and the pull request a task landed
//! through. Shared by the agent scorecards' roles.
//!
//! Every reader takes a record Orbit wrote (history entries, their notes and
//! failure settlements). Nothing reads a self-report.

use chrono::{DateTime, Utc};
use orbit_types::task::{
    FINAL_RECOVERY_DECIDED_EVENT, PullRequestDeliveryEvidence, TaskDecision, TaskDocumentKind,
    TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::handoff::LandingCompletedNote;
use orbit_types::workflow::{RecoveryFault, TASK_BLOCKED_BY_AGENT_EVENT};
use serde::{Deserialize, Serialize};

use crate::app::codebase::{BlockCause, SettledFailure, actor_kind, classify_block};

/// Status events that start an implementation run: worktree setup, a claim's
/// pull, or a resumed run's readmission.
const RUN_START_EVENTS: &[&str] = &["started", "pulled_by", "resume_readmitted"];

/// Final recovery handing the task to a person.
const FINAL_RECOVERY_ESCALATED_EVENT: &str = "final_recovery_escalated";

/// `orbit task requeue` returning a blocked task to the backlog.
const OPERATOR_REQUEUED_EVENT: &str = "operator_requeued";

/// Status writes a person or agent session made by hand.
const MANUAL_STATUS_EVENTS: &[&str] = &["status_changed", "forced"];

/// The note lead of a failure handoff that published a `[BLOCKED]` PR.
pub(in crate::app::agent) const BLOCKED_PR_NOTE: &str = "failure handoff published PR #";

/// Words of an agent blocker kind that say the task itself is in question:
/// a criterion that cannot be met, a contradictory or ambiguous requirement.
const SPEC_BLOCKER_WORDS: &[&str] = &[
    "criterion",
    "criteria",
    "acceptance",
    "spec",
    "specification",
    "requirement",
    "requirements",
    "ambiguous",
    "ambiguity",
    "contradictory",
    "contradiction",
    "scope",
];

/// The longest detail an occurrence keeps from a history note.
const DETAIL_CHARS: usize = 200;

/// What a rework occurrence is attributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(in crate::app::agent) enum Cause {
    /// The task's own specification: an edit to what it asks, a criteria
    /// blocker or escalation.
    Spec,
    /// The crew's work: a run failure no final recovery judged otherwise,
    /// an implementer fault final recovery recorded, or a review rejection.
    Crew,
    /// An infrastructure failure the run failure classification or a final
    /// recovery's recorded fault names.
    Infrastructure,
    /// Anything else: base conflicts, manual blocks, unclassified causes.
    Other,
}

/// One implementation run: from the entry that moved the task into
/// `in-progress` to the next status change, open while none followed.
#[derive(Debug, Clone, Copy)]
pub(in crate::app::agent) struct Run {
    pub(in crate::app::agent) start: DateTime<Utc>,
    pub(in crate::app::agent) end: Option<DateTime<Utc>>,
}

/// Whether the task landed: done, or archived after it was done.
pub(in crate::app::agent) fn landed(status: TaskStatus, history: &[TaskHistoryEntry]) -> bool {
    status == TaskStatus::Done
        || (status == TaskStatus::Archived
            && history
                .iter()
                .any(|entry| entry.to_status == Some(TaskStatus::Done)))
}

/// Each implementation run: an entry into `in-progress` by a run-start event
/// up to the next status change. A start with no change since closes the
/// earlier run at the new start.
pub(in crate::app::agent) fn run_spans(history: &[TaskHistoryEntry]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut open: Option<DateTime<Utc>> = None;
    for entry in history {
        if entry.to_status == Some(TaskStatus::InProgress)
            && RUN_START_EVENTS.contains(&entry.event.as_str())
        {
            if let Some(start) = open.take() {
                runs.push(Run {
                    start,
                    end: Some(entry.at),
                });
            }
            open = Some(entry.at);
        } else if let Some(start) = open
            && entry
                .to_status
                .is_some_and(|status| status != TaskStatus::InProgress)
        {
            runs.push(Run {
                start,
                end: Some(entry.at),
            });
            open = None;
        }
    }
    if let Some(start) = open {
        runs.push(Run { start, end: None });
    }
    runs
}

/// The description and acceptance criteria an `updated` entry names.
pub(in crate::app::agent) fn spec_documents(entry: &TaskHistoryEntry) -> Option<Vec<&'static str>> {
    let updated = entry.updated_documents()?;
    // History can list documents in any order or repeat them. Display each
    // specification document once in its canonical enum order.
    let mut documents: Vec<_> = updated
        .iter()
        .copied()
        .filter(|document| document.is_specification())
        .collect();
    documents.sort_unstable();
    documents.dedup();
    let documents: Vec<_> = documents
        .into_iter()
        .map(TaskDocumentKind::as_str)
        .collect();
    (!documents.is_empty()).then_some(documents)
}

/// The kind of an agent blocker whose words name the task's criteria or
/// requirements.
pub(in crate::app::agent) fn spec_blocker_kind(entry: &TaskHistoryEntry) -> Option<&str> {
    if entry.event != TASK_BLOCKED_BY_AGENT_EVENT {
        return None;
    }
    let kind = entry.agent_blocker_kind()?;
    kind.split(['_', '.', ':', '-'])
        .any(|word| SPEC_BLOCKER_WORDS.contains(&word.to_ascii_lowercase().as_str()))
        .then_some(kind)
}

/// A final-recovery escalation whose paired `final_recovery_decided` entry
/// attributed the failure to the task's specification.
pub(in crate::app::agent) fn cites_criteria(
    entry: &TaskHistoryEntry,
    history: &[TaskHistoryEntry],
) -> bool {
    entry.event == FINAL_RECOVERY_ESCALATED_EVENT
        && recovery_fault(entry, history) == Some(RecoveryFault::Specification)
}

/// Whether the entry is a spec signal: an edit to what the task asks, or a
/// block or escalation attributed to its specification.
fn is_spec_signal(entry: &TaskHistoryEntry, history: &[TaskHistoryEntry]) -> bool {
    spec_documents(entry).is_some()
        || spec_blocker_kind(entry).is_some()
        || cites_criteria(entry, history)
}

/// The cause a block or run exit records. `history` is the task's history,
/// read for the final-recovery verdict on the run the entry names.
///
/// A run's exit is the crew's only while nothing judged it otherwise: when
/// final recovery recorded whose fault that run's failure was, its typed
/// fault decides, and a fault it could not establish charges no one. A
/// final-recovery escalation is a handoff to a person, not a judgment of the
/// work, so without a recorded fault it charges no one either.
pub(in crate::app::agent) fn block_cause(
    entry: &TaskHistoryEntry,
    history: &[TaskHistoryEntry],
    settlements: &[SettledFailure],
) -> Cause {
    if is_spec_signal(entry, history) {
        return Cause::Spec;
    }
    match classify_block(entry, settlements) {
        BlockCause::Infra(_) => Cause::Infrastructure,
        // An agent blocker that does not name the criteria is an external
        // dependency or decision, not the crew's work.
        BlockCause::Run if entry.event == TASK_BLOCKED_BY_AGENT_EVENT => Cause::Other,
        BlockCause::Run => match recovery_fault(entry, history) {
            Some(fault) => fault_cause(fault),
            None if entry.event == FINAL_RECOVERY_ESCALATED_EVENT => Cause::Other,
            None => Cause::Crew,
        },
        BlockCause::BaseConflict(_)
        | BlockCause::Manual(_)
        | BlockCause::NotFailure
        | BlockCause::Unclassified => Cause::Other,
    }
}

/// The fault final recovery recorded for the run `entry` names: of that
/// run's `final_recovery_decided` entries, the one nearest the entry in time
/// (the applier stamps its decision beside the transition it writes).
fn recovery_fault(entry: &TaskHistoryEntry, history: &[TaskHistoryEntry]) -> Option<RecoveryFault> {
    let run_id = entry.transition_run_id()?;
    history
        .iter()
        .filter(|decided| decided.event == FINAL_RECOVERY_DECIDED_EVENT)
        .filter_map(|decided| match &decided.decision {
            Some(TaskDecision::FinalRecovery {
                run_id: decided_run,
                fault,
                ..
            }) if decided_run == run_id => {
                Some(((decided.at - entry.at).num_milliseconds().abs(), *fault))
            }
            _ => None,
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, fault)| fault)
}

/// The cause a final-recovery fault names. Only an implementer fault is the
/// crew's; a fault in review, Orbit, an outside service or one the evidence
/// did not settle charges no agent.
fn fault_cause(fault: RecoveryFault) -> Cause {
    match fault {
        RecoveryFault::Implementer => Cause::Crew,
        RecoveryFault::Specification => Cause::Spec,
        RecoveryFault::Infrastructure => Cause::Infrastructure,
        RecoveryFault::Review
        | RecoveryFault::Orbit
        | RecoveryFault::External
        | RecoveryFault::Unknown => Cause::Other,
    }
}

/// Why work restarted at `at`: specification when anything since `since`
/// changed or questioned what the task asks, else the cause of the latest
/// status change in that span other than a requeue by hand.
pub(in crate::app::agent) fn restart_cause(
    history: &[TaskHistoryEntry],
    since: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
    classify: &dyn Fn(&TaskHistoryEntry) -> Cause,
) -> Cause {
    let span: Vec<&TaskHistoryEntry> = history
        .iter()
        .filter(|entry| since.is_none_or(|since| entry.at > since) && entry.at < at)
        .collect();
    if span.iter().any(|entry| is_spec_signal(entry, history)) {
        return Cause::Spec;
    }
    span.iter()
        .rev()
        .find(|entry| {
            entry
                .to_status
                .is_some_and(|status| status != TaskStatus::InProgress)
                && !is_operator_requeue(entry)
        })
        .map_or(Cause::Other, |entry| classify(entry))
}

/// `orbit task requeue`, or a status write by a person or agent session that
/// moved the task from `blocked` to `backlog`.
pub(in crate::app::agent) fn is_operator_requeue(entry: &TaskHistoryEntry) -> bool {
    if entry.event == OPERATOR_REQUEUED_EVENT {
        return true;
    }
    MANUAL_STATUS_EVENTS.contains(&entry.event.as_str())
        && entry.from_status == Some(TaskStatus::Blocked)
        && entry.to_status == Some(TaskStatus::Backlog)
        && matches!(actor_kind(&entry.by), "operator" | "agent")
}

/// The pull request number a `[BLOCKED]` failure handoff entry published.
pub(in crate::app::agent) fn blocked_pr(entry: &TaskHistoryEntry) -> Option<&str> {
    entry
        .note
        .as_deref()
        .and_then(|note| note.strip_prefix(BLOCKED_PR_NOTE))
        .map(leading_digits)
        .filter(|number| !number.is_empty())
}

/// The pull request a done task landed through, when its history records a
/// typed delivery decision, an owner `landing_completed` JSON record or the
/// completion note that came before the typed decision.
pub(in crate::app::agent) fn landing_pr(history: &[TaskHistoryEntry]) -> Option<String> {
    history
        .iter()
        .rev()
        .filter(|entry| entry.to_status == Some(TaskStatus::Done))
        .find_map(|entry| {
            match &entry.decision {
                Some(TaskDecision::ExternalMergeSettled(evidence)) => {
                    return evidence.is_valid().then(|| evidence.pr_number.to_string());
                }
                Some(TaskDecision::PullRequestDelivered(_)) => {
                    return PullRequestDeliveryEvidence::from_history_entry(entry)
                        .map(|evidence| evidence.pr_number.to_string());
                }
                Some(_) => return None,
                None => {}
            }
            LandingCompletedNote::pr_number_from_entry(entry)
                .or_else(|| untyped_completion_pr(entry))
        })
}

/// The pull request in the note a completion wrote before it recorded the
/// delivery as a typed decision: `completion authorized by run <run>` (or
/// `by operator '<name>' for run <run>`), then `; delivered by pull request
/// #<n> merged as <sha>`. The whole note must have that shape, so the same
/// words quoted in another note give nothing.
// compat-until: 2027-01-23 (ORB-40898)
fn untyped_completion_pr(entry: &TaskHistoryEntry) -> Option<String> {
    let note = entry.note.as_deref()?;
    let authorized = note
        .rsplit_once("; delivered by pull request #")?
        .0
        .strip_prefix("completion authorized by ")?;
    let run = match authorized.strip_prefix("operator '") {
        Some(operator) => operator.rsplit_once("' for run ")?.1,
        None => authorized.strip_prefix("run ")?,
    };
    if run.is_empty() || run.contains(char::is_whitespace) {
        return None;
    }
    PullRequestDeliveryEvidence::from_history_entry(entry)
        .map(|evidence| evidence.pr_number.to_string())
}

pub(in crate::app::agent) fn leading_digits(text: &str) -> &str {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    &text[..end]
}

/// `text` trimmed and cut to the longest detail an occurrence keeps.
pub(in crate::app::agent) fn bounded(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(DETAIL_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// A closed enum's wire label.
pub(in crate::app::agent) fn label<T: serde::Serialize>(value: &T) -> String {
    orbit_common::protocol::serde_string_label(value).unwrap_or_default()
}
