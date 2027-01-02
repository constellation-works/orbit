//! `completion.hold`: workspace rules that keep a completion-authorized
//! (`--complete`) run's task in `review` instead of `done`.
//!
//! A rule can only lower a `done` completion to `review`; it never grants
//! completion, which stays an explicit per-invocation authorization
//! ([`super::CompletionPolicy`]).

use serde::{Deserialize, Serialize};
use std::fmt;

use super::{SOURCE_REPAIR_READMITTED, SOURCE_REPAIR_RECONCILED, SOURCE_REPAIR_RESERVED};
use crate::identity::RecordActorKind;
use crate::task::{
    CANDIDATE_DISCARDED_EVENT, TaskComplexity, TaskDecision, TaskHistoryEntry, TaskStatus, TaskType,
};

/// The dotted config path of the rule list.
pub const COMPLETION_HOLD_KEY: &str = "completion.hold";

/// History event recording that a rule held a completion-authorized task in
/// `review`. Its decision is [`TaskDecision::CompletionHeld`].
pub const COMPLETION_HELD_EVENT: &str = "completion_held";

/// History event recording a durable pending completion-hold gate written
/// before a reviewer publication (`landing_push`) moves a held repair PR head.
/// Its decision is [`TaskDecision::CompletionHoldPending`].
pub const COMPLETION_HOLD_PENDING_EVENT: &str = "completion_hold_pending";

/// History event recording that a pending reviewer-publication completion gate
/// was reconciled against verified publication evidence and proven not to match
/// any configured `completion.hold` rule. Its decision is
/// [`TaskDecision::CompletionHoldReconciled`].
pub const COMPLETION_HOLD_RECONCILED_EVENT: &str = "completion_hold_reconciled";

/// History events with which a person releases an unresolved completion hold
/// ([`releases_completion_hold`]). Automation writes some of these names too,
/// so the name alone releases nothing.
const HOLD_RELEASE_EVENTS: &[&str] = &[
    "status_changed",
    "forced",
    "operator_requeued",
    CANDIDATE_DISCARDED_EVENT,
];

/// One `[[completion.hold]]` rule as written in `config.toml`.
///
/// The rule holds a task when any one of its fields matches: `paths` against
/// the files the pull request changes, `complexity_at_least` against the
/// task's assessed complexity, `types` against its type and `tags` against its
/// tags. A rule must set at least one of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionHoldRule {
    /// Optional label naming the rule in the hold record; defaults to its
    /// 1-based position (`completion.hold[2]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Path globs matched against the pull request's changed files. A
    /// `!`-prefixed glob excludes what it matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Hold tasks assessed at this complexity or above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complexity_at_least: Option<TaskComplexity>,
    /// Hold tasks of these types.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<TaskType>,
    /// Hold tasks carrying any of these tags (compared case-insensitively).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl CompletionHoldRule {
    /// The label a hold record names this rule by: its `name`, else its
    /// 1-based position in the list.
    pub fn label(&self, index: usize) -> String {
        match self.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => format!("{COMPLETION_HOLD_KEY}[{}]", index + 1),
        }
    }

    /// Whether the rule sets no field it could match on.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.complexity_at_least.is_none()
            && self.types.is_empty()
            && self.tags.is_empty()
    }
}

/// Which field of a rule matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionHoldField {
    Paths,
    ComplexityAtLeast,
    Types,
    Tags,
}

impl CompletionHoldField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paths => "paths",
            Self::ComplexityAtLeast => "complexity_at_least",
            Self::Types => "types",
            Self::Tags => "tags",
        }
    }
}

/// Why a completion-authorized run left a task in `review`: the rule, the
/// field that matched, the configured value and what it matched. Recorded on
/// the [`COMPLETION_HELD_EVENT`] history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionHold {
    /// The rule's label ([`CompletionHoldRule::label`]).
    pub rule: String,
    /// The field that matched.
    pub field: CompletionHoldField,
    /// The configured value that matched: a path glob, a complexity, a type
    /// or a tag.
    pub pattern: String,
    /// What it matched: a changed file, or the task's complexity, type or
    /// tag. A path rule whose changed files could not be read holds with the
    /// reason here.
    pub matched: String,
    /// The task whose complexity, type or tags matched, when the bundle that
    /// held names another task than the one this record is on; otherwise
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_task_id: Option<String>,
    /// The run that held the completion.
    pub run_id: String,
}

impl CompletionHold {
    /// One line naming the rule and its match, as the comment and history
    /// note carry it.
    pub fn summary(&self) -> String {
        let task = self
            .matched_task_id
            .as_deref()
            .map(|id| format!(" (bundled task {id})"))
            .unwrap_or_default();
        format!(
            "held for review: {} {} matched {}{task} (rule {})",
            self.field.as_str(),
            self.pattern,
            self.matched,
            self.rule
        )
    }
}

impl fmt::Display for CompletionHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// Durable pending completion-hold gate written before a reviewer publication
/// (`landing_push`) advances a held repair pull request head, and reconciled
/// idempotently against verified publication evidence or explicit operator
/// disposition afterward.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionHoldPublicationGate {
    /// The executing run publishing the reviewer commit.
    pub run_id: String,
    /// Pull request number being updated.
    pub pr_number: String,
    /// Published head leased before the reviewer push.
    pub from_head_sha: String,
    /// Reviewer head being published.
    pub to_head_sha: String,
    /// Fail-closed completion hold surfaced until reconciled.
    pub hold: CompletionHold,
}

/// How a pending reviewer-publication completion-hold gate was established and
/// reconciled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionHoldReconciliationProvenance {
    /// Reconciled from exact host-recorded `pr_auto_fix_pushed` publication
    /// evidence.
    #[default]
    VerifiedPublication,
    /// Reconciled via explicit operator disposition against an observed live
    /// pull request head and remote base commit when no `pr_auto_fix_pushed`
    /// receipt was persisted; authorship remains unattributed and no
    /// `pr_auto_fix_pushed` entry is minted.
    ObservedPublicationOperatorDisposition,
}

/// Recorded settlement of a pending reviewer-publication completion-hold gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionHoldGateSettlement {
    /// Settled to a concrete completion hold on the reconciled head.
    Held(CompletionHold),
    /// Settled as matching no configured `completion.hold` rule, preserving
    /// reconciliation provenance.
    Reconciled {
        /// How publication evidence was established before clearing the gate.
        provenance: CompletionHoldReconciliationProvenance,
        /// Operator who recorded an explicit disposition, if any.
        reconciled_by: Option<String>,
    },
}

/// The rank of an assessed complexity on the `low < medium < hard < xhard`
/// scale; `None` for `unassessed`.
pub fn completion_hold_complexity_rank(complexity: TaskComplexity) -> Option<u8> {
    match complexity {
        TaskComplexity::Low => Some(0),
        TaskComplexity::Medium => Some(1),
        TaskComplexity::Hard => Some(2),
        TaskComplexity::XHard => Some(3),
        TaskComplexity::Unassessed => None,
    }
}

/// The hold the task is in now:
/// - In `review`: the latest [`COMPLETION_HELD_EVENT`] record when the task
///   has not left `review` since the hold was recorded (including a hold
///   recorded just before entering `review`, such as local delivery's
///   `git_merge` before `mark_review`).
/// - In `in-progress`: ONLY when the task left a held `review` via a managed
///   [`SOURCE_REPAIR_READMITTED`] readmission, exposing the pending gate
///   during repair ([`pending_source_repair_completion_hold`]).
///
/// Leaving `review` via any ordinary transition (`done`, `backlog`, `blocked`,
/// `archived`, `rejected`, `status_changed`, `started`, etc.) makes any prior
/// hold stale so it never resurfaces on ordinary lifecycle transitions.
pub fn current_completion_hold(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Option<&CompletionHold> {
    if status == TaskStatus::InProgress {
        return pending_source_repair_completion_hold(status, history);
    }
    if status != TaskStatus::Review {
        return None;
    }
    review_completion_hold(history)
}

/// The latest active hold or durable pending gate recorded in `history` while
/// the task has not left `review` since. A [`COMPLETION_HOLD_RECONCILED_EVENT`]
/// written after a pending gate clears the active hold without erasing
/// historical [`COMPLETION_HELD_EVENT`] evidence.
fn review_completion_hold(history: &[TaskHistoryEntry]) -> Option<&CompletionHold> {
    for entry in history.iter().rev() {
        if matches!(entry.to_status, Some(status) if status != TaskStatus::Review) {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::CompletionHeld(hold)) if entry.event == COMPLETION_HELD_EVENT => {
                return Some(hold);
            }
            Some(TaskDecision::CompletionHoldPending(gate))
                if entry.event == COMPLETION_HOLD_PENDING_EVENT =>
            {
                return Some(&gate.hold);
            }
            Some(TaskDecision::CompletionHoldReconciled { .. })
                if entry.event == COMPLETION_HOLD_RECONCILED_EVENT =>
            {
                return None;
            }
            _ => {}
        }
    }
    None
}

/// Whether `history` records a durable [`COMPLETION_HOLD_PENDING_EVENT`] gate
/// for `(run_id, pr_number, from_head_sha -> to_head_sha)` in the current
/// `review` stay (without leaving `review` afterward).
pub fn has_pending_completion_hold_gate(
    history: &[TaskHistoryEntry],
    run_id: &str,
    pr_number: &str,
    from_head_sha: &str,
    to_head_sha: &str,
) -> bool {
    for entry in history.iter().rev() {
        if matches!(entry.to_status, Some(status) if status != TaskStatus::Review) {
            return false;
        }
        if entry.event == COMPLETION_HOLD_PENDING_EVENT
            && let Some(TaskDecision::CompletionHoldPending(gate)) = &entry.decision
            && gate.run_id == run_id
            && gate.pr_number == pr_number
            && gate.from_head_sha == from_head_sha
            && gate.to_head_sha == to_head_sha
        {
            return true;
        }
    }
    false
}

/// The currently active (unsettled) [`COMPLETION_HOLD_PENDING_EVENT`] gate in
/// the current `review` stay, or `None` when no pending gate is active.
pub fn active_pending_completion_hold_gate(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Option<&CompletionHoldPublicationGate> {
    if status != TaskStatus::Review {
        return None;
    }
    for entry in history.iter().rev() {
        if matches!(entry.to_status, Some(s) if s != TaskStatus::Review) {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::CompletionHoldPending(gate))
                if entry.event == COMPLETION_HOLD_PENDING_EVENT =>
            {
                return Some(gate);
            }
            Some(TaskDecision::CompletionHeld(_)) if entry.event == COMPLETION_HELD_EVENT => {
                return None;
            }
            Some(TaskDecision::CompletionHoldReconciled { .. })
                if entry.event == COMPLETION_HOLD_RECONCILED_EVENT =>
            {
                return None;
            }
            _ => {}
        }
    }
    None
}

/// The most recent [`COMPLETION_HOLD_PENDING_EVENT`] gate recorded in the
/// current `review` stay (whether still active or already settled).
pub fn latest_pending_completion_hold_gate(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Option<&CompletionHoldPublicationGate> {
    if status != TaskStatus::Review {
        return None;
    }
    for entry in history.iter().rev() {
        if matches!(entry.to_status, Some(s) if s != TaskStatus::Review) {
            return None;
        }
        if entry.event == COMPLETION_HOLD_PENDING_EVENT
            && let Some(TaskDecision::CompletionHoldPending(gate)) = &entry.decision
        {
            return Some(gate);
        }
    }
    None
}

/// How the durable [`COMPLETION_HOLD_PENDING_EVENT`] gate for
/// `(run_id, pr_number, from_head_sha -> to_head_sha)` was settled in the
/// current `review` stay, if already settled.
pub fn settled_completion_hold_reconciliation(
    history: &[TaskHistoryEntry],
    run_id: &str,
    pr_number: &str,
    from_head_sha: &str,
    to_head_sha: &str,
) -> Option<CompletionHoldGateSettlement> {
    let (gate_index, _) = history.iter().enumerate().rev().find(|(_, entry)| {
        entry.event == COMPLETION_HOLD_PENDING_EVENT
            && matches!(
                &entry.decision,
                Some(TaskDecision::CompletionHoldPending(gate))
                    if gate.run_id == run_id
                        && gate.pr_number == pr_number
                        && gate.from_head_sha == from_head_sha
                        && gate.to_head_sha == to_head_sha
            )
    })?;
    let after = &history[gate_index + 1..];
    if after
        .iter()
        .any(|entry| matches!(entry.to_status, Some(status) if status != TaskStatus::Review))
    {
        return None;
    }
    for entry in after.iter().rev() {
        match &entry.decision {
            Some(TaskDecision::CompletionHeld(hold))
                if entry.event == COMPLETION_HELD_EVENT && hold.run_id == run_id =>
            {
                return Some(CompletionHoldGateSettlement::Held(hold.clone()));
            }
            Some(TaskDecision::CompletionHoldReconciled {
                run_id: settled_run,
                pr_number: settled_pr,
                head_sha,
                provenance,
                reconciled_by,
            }) if entry.event == COMPLETION_HOLD_RECONCILED_EVENT
                && settled_run == run_id
                && settled_pr == pr_number
                && head_sha == to_head_sha =>
            {
                return Some(CompletionHoldGateSettlement::Reconciled {
                    provenance: *provenance,
                    reconciled_by: reconciled_by.clone(),
                });
            }
            _ => {}
        }
    }
    None
}

/// Whether the durable [`COMPLETION_HOLD_PENDING_EVENT`] gate for
/// `(run_id, pr_number, from_head_sha -> to_head_sha)` has already been
/// settled in the current `review` stay by a subsequent `CompletionHeld` for
/// `run_id` or `CompletionHoldReconciled` for `(run_id, pr_number, to_head_sha)`.
pub fn completion_hold_gate_settled(
    history: &[TaskHistoryEntry],
    run_id: &str,
    pr_number: &str,
    from_head_sha: &str,
    to_head_sha: &str,
) -> bool {
    settled_completion_hold_reconciliation(history, run_id, pr_number, from_head_sha, to_head_sha)
        .is_some()
}

/// The unresolved completion hold carried across an active managed
/// `source_repair` readmission while the task is `in-progress`.
///
/// Returns `Some` only when `status == TaskStatus::InProgress` and the latest
/// status transition is [`SOURCE_REPAIR_READMITTED`] into `in-progress`, with
/// a matching `preserved_completion_hold` on the preceding
/// [`SOURCE_REPAIR_RESERVED`] / [`SOURCE_REPAIR_RECONCILED`] entry (or, for
/// legacy history predating `preserved_completion_hold`, an active `review`
/// hold immediately before a `review -> in-progress` readmission).
pub fn pending_source_repair_completion_hold(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Option<&CompletionHold> {
    if status != TaskStatus::InProgress {
        return None;
    }
    let (transition_index, transition) = history
        .iter()
        .enumerate()
        .rev()
        .find(|(_, entry)| entry.to_status.is_some())?;
    if transition.event != SOURCE_REPAIR_READMITTED
        || transition.to_status != Some(TaskStatus::InProgress)
    {
        return None;
    }
    for entry in history[..transition_index].iter().rev() {
        if entry.to_status.is_some() {
            break;
        }
        match &entry.decision {
            Some(TaskDecision::SourceRepairReconciled(reconciliation))
                if entry.event == SOURCE_REPAIR_RECONCILED =>
            {
                if let Some(hold) = reconciliation
                    .authorization
                    .preserved_completion_hold
                    .as_ref()
                {
                    return Some(hold);
                }
            }
            Some(TaskDecision::SourceRepairReserved(admission))
                if entry.event == SOURCE_REPAIR_RESERVED =>
            {
                if let Some(hold) = admission.preserved_completion_hold.as_ref() {
                    return Some(hold);
                }
            }
            _ => {}
        }
    }
    if transition.from_status == Some(TaskStatus::Review) {
        return review_completion_hold(&history[..transition_index]);
    }
    None
}

/// Whether `entry` is a person's release: a release event whose recorded
/// actor is a human. An agent session, a job run, a routine and an entry that
/// records no actor release nothing.
fn releases_completion_hold(entry: &TaskHistoryEntry) -> bool {
    HOLD_RELEASE_EVENTS.contains(&entry.event.as_str())
        && entry
            .actor
            .as_ref()
            .is_some_and(|actor| actor.actor_kind == RecordActorKind::Human)
}

/// The unresolved completion hold carried out of `review` or a managed
/// `source_repair` readmission into `blocked` or `backlog`.
///
/// Every entry into `blocked` or `backlog` keeps the hold, whether its event
/// is known or not, until a person releases it: `status_changed`, `forced`,
/// `operator_requeued` or `candidate_discarded` recorded by a human actor.
/// Any other status (`done`, `archived`, `rejected`, a fresh `started`) ends
/// the chain, so a resolved or unrelated hold never comes back.
pub fn unresolved_source_repair_completion_hold(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Option<&CompletionHold> {
    match status {
        TaskStatus::Review => review_completion_hold(history),
        TaskStatus::InProgress => pending_source_repair_completion_hold(status, history),
        TaskStatus::Blocked | TaskStatus::Backlog => {
            for (index, entry) in history.iter().enumerate().rev() {
                if releases_completion_hold(entry) {
                    return None;
                }
                match entry.to_status {
                    None => {}
                    Some(TaskStatus::InProgress) if entry.event == SOURCE_REPAIR_READMITTED => {
                        return pending_source_repair_completion_hold(
                            TaskStatus::InProgress,
                            &history[..=index],
                        );
                    }
                    Some(TaskStatus::Blocked | TaskStatus::Backlog) => {
                        // A stop straight out of review leaves that stay's hold.
                        if entry.from_status == Some(TaskStatus::Review) {
                            return review_completion_hold(&history[..index]);
                        }
                    }
                    Some(_) => return None,
                }
            }
            None
        }
        _ => None,
    }
}
