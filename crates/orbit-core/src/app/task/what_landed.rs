//! What landed for a task, asked before a person or an agent closes it from
//! review as done.
//!
//! [`task_landing`] is the one answer: a landing record in the task's
//! history, a commit on its landing branch that names it, or a linked pull
//! request merged into that branch. A forge or branch that cannot be read is
//! [`TaskLanding::Unknown`], never [`TaskLanding::Nothing`]. The dashboard
//! asks about the answer; the CLI and MCP writes take a reason instead
//! ([`admit_done`]).
//!
//! Orbit's own completions and answered decisions carry their own evidence
//! and are not asked.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_types::task::{
    DecisionGate, GITHUB_PR_EXTERNAL_REF_SYSTEM, NO_DIFF_EXPECTED_TAG, PullRequestDeliveryEvidence,
    Task, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::RESIDENT_TAG;
use orbit_types::workflow::handoff::{ExternalMergeSettlementEvidence, LandingCompletedNote};
use std::collections::{BTreeMap, BTreeSet};

use super::EXTERNAL_MERGE_SETTLED_EVENT;
use super::external_merge::{linked_manual_pull_request, pull_request_repository};
use super::pr_closure::accepted_handoff_pull_requests;
use crate::app::task;
use crate::runtime::Run;

/// History event of a task closed as done with a stated reason why it lands
/// nothing.
const CLOSED_WITHOUT_LANDING_EVENT: &str = "closed_without_landing";

/// Tag on a record of supervised work, which delivers no change of its own.
const ORCHESTRATION_TAG: &str = "orchestration";

/// What landed for one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskLanding {
    /// The task delivers no change, so nothing is asked.
    NotExpected,
    /// A change landed, with the evidence.
    Landed(String),
    /// Every source was read and none shows a landing.
    Nothing(String),
    /// No source shows a landing and at least one could not be read.
    Unknown(String),
}

impl TaskLanding {
    /// The stable name a close preview returns and its confirmation repeats.
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Self::NotExpected => "not_expected",
            Self::Landed(_) => "landed",
            Self::Nothing(_) => "nothing",
            Self::Unknown(_) => "unknown",
        }
    }

    /// What to tell the caller before the close, or `None` when it closes
    /// without a question.
    pub(crate) fn question(&self) -> Option<String> {
        match self {
            Self::NotExpected | Self::Landed(_) => None,
            Self::Nothing(detail) => Some(format!("Nothing landed for this task: {detail}.")),
            Self::Unknown(detail) => Some(format!(
                "It is not known whether anything landed for this task: {detail}."
            )),
        }
    }
}

/// Whether the latest close into done recorded that it landed nothing.
pub(super) fn last_close_without_landing(history: &[TaskHistoryEntry]) -> bool {
    // The close's history entries are written before its status transition.
    history
        .iter()
        .rev()
        .skip_while(|entry| entry.to_status != Some(TaskStatus::Done))
        .skip(1)
        .take_while(|entry| entry.to_status.is_none())
        .any(|entry| entry.event == CLOSED_WITHOUT_LANDING_EVENT)
}

/// The verified landing receipt in task history, without touching delivery runs
/// or Git. Its timestamp also excludes old receipts from unavailable counts.
///
/// An owner `landing_completed` event wins. Otherwise the latest transition
/// into done with verified merge evidence: an `external_merge_settled`
/// settlement (its typed [`ExternalMergeSettlementEvidence`] decision, or its
/// legacy note when no decision is recorded) or a pull request delivery (its
/// typed [`PullRequestDeliveryEvidence`] decision, or its legacy completion
/// note when no decision is recorded). The transition's time is the landing
/// time.
pub(crate) fn landing_receipt(history: &[TaskHistoryEntry]) -> Option<(String, DateTime<Utc>)> {
    landing_completed(history).or_else(|| {
        history.iter().rev().find_map(|entry| {
            if entry.to_status != Some(TaskStatus::Done) {
                return None;
            }
            if entry.event == EXTERNAL_MERGE_SETTLED_EVENT {
                let evidence = ExternalMergeSettlementEvidence::from_history_entry(entry)?;
                return Some((evidence.merge_commit, entry.at));
            }
            let evidence = PullRequestDeliveryEvidence::from_history_entry(entry)?;
            let commit = evidence.verified_merge_commit()?;
            Some((commit.to_string(), entry.at))
        })
    })
}

fn landing_completed(history: &[TaskHistoryEntry]) -> Option<(String, DateTime<Utc>)> {
    // Owner landings have no local delivery run; their completion event is
    // written only after the owner verifies the provider or target ref.
    history.iter().rev().find_map(|entry| {
        let note = LandingCompletedNote::from_history_entry(entry)?;
        Some((note.landed_commit()?.to_string(), entry.at))
    })
}

/// What landed for `task`. Reads history, then the local repository, and asks
/// the forge only when neither shows a landing, so call it before taking the
/// task lock.
pub(crate) fn task_landing(rt: &Run, task: &Task) -> Result<TaskLanding, OrbitError> {
    let history = task::get_task_history(rt.stored(), &task.id)?;
    if delivers_no_change(rt, task, &history)? {
        return Ok(TaskLanding::NotExpected);
    }
    if let Some((commit, _)) = landing_receipt(&history) {
        return Ok(TaskLanding::Landed(format!(
            "its history records the landing of commit {commit}"
        )));
    }
    let root = &rt.base().paths().repo_root;
    // A workspace without a repository has no branch to land on.
    if root.is_dir()
        && let Err(error) = git2::Repository::open(root)
        && error.code() == git2::ErrorCode::NotFound
    {
        return Ok(TaskLanding::NotExpected);
    }

    let target = task::delivery_target_branch(rt.stored(), task);
    let target = short_branch(&target);
    let mut unread = Vec::new();
    match landing_commit(rt, target, &task.id) {
        Ok(Some(commit)) => {
            return Ok(TaskLanding::Landed(format!(
                "commit {commit} on {target} names it"
            )));
        }
        Ok(None) => {}
        Err(reason) => unread.push(reason),
    }

    let (pulls, unreadable) = linked_pull_requests(rt, task, target, &history);
    unread.extend(unreadable);
    let mut unmerged = Vec::new();
    for (number, branch) in pulls {
        let branch = short_branch(&branch);
        match rt.host().task_pr_forge().merged_pull_request(root, number) {
            Ok(Some(merged)) if short_branch(&merged.base_branch) == branch => {
                return Ok(TaskLanding::Landed(format!(
                    "pull request #{number} merged into {branch}"
                )));
            }
            Ok(Some(merged)) => unmerged.push(format!(
                "pull request #{number} merged into {}, not {branch}",
                merged.base_branch
            )),
            Ok(None) => unmerged.push(format!("pull request #{number} is not merged")),
            Err(error) => {
                tracing::warn!(
                    task_id = %task.id, number, %error,
                    "linked pull request unreadable"
                );
                unread.push(format!("pull request #{number} could not be read"));
            }
        }
    }
    if !unread.is_empty() {
        return Ok(TaskLanding::Unknown(unread.join("; ")));
    }
    if unmerged.is_empty() {
        unmerged.push("it has no linked pull request".to_string());
    }
    Ok(TaskLanding::Nothing(format!(
        "{}, and no commit on {target}, as last fetched, names it",
        unmerged.join(", ")
    )))
}

/// Whether `task` is a record that closes on an answer or a report instead of
/// a change: `no-diff-expected`, an orchestration record, or a holder of a
/// decision or act request.
fn delivers_no_change(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<bool, OrbitError> {
    if task.tags.iter().any(|tag| {
        [
            NO_DIFF_EXPECTED_TAG,
            ORCHESTRATION_TAG,
            RESIDENT_TAG,
            super::decision::ACT_REQUEST_DECISION_TAG,
        ]
        .contains(&tag.as_str())
    }) {
        return Ok(true);
    }
    // An agent asks only on a human crew's task, and the answer completes it.
    let human = rt.host().is_human_crew(task.crew.as_deref());
    Ok(task::task_decision_requests_in(
        rt,
        task,
        history,
        &task::get_task_comments(rt.stored(), &task.id)?,
        Utc::now(),
    )?
    .iter()
    .any(|request| match request.gate {
        DecisionGate::AgentRequest | DecisionGate::ActRequest => human,
        DecisionGate::PluginRequest => true,
        _ => false,
    }))
}

fn short_branch(branch: &str) -> &str {
    branch.strip_prefix("origin/").unwrap_or(branch)
}

/// A commit on `branch` whose message names the task, from the branch as last
/// fetched and as it is locally. Never fetches. Errs with the reason when
/// neither can be read.
fn landing_commit(rt: &Run, branch: &str, id: &str) -> Result<Option<String>, String> {
    let root = &rt.base().paths().repo_root;
    let refs = [
        format!("refs/remotes/origin/{branch}"),
        format!("refs/heads/{branch}"),
    ]
    .into_iter()
    .filter(|name| super::base_revision::commit_at(root, name).is_ok())
    .collect::<Vec<_>>();
    let unread = || format!("branch {branch} could not be read");
    if refs.is_empty() {
        return Err(unread());
    }
    let refs = refs.iter().map(String::as_str).collect::<Vec<_>>();
    orbit_engine::delivery_commit(rt.base().env(), root, id, &refs).map_err(|error| {
        tracing::warn!(task_id = %id, branch, %error, "landing branch unreadable");
        unread()
    })
}

/// The pull requests linked to `task`, each with the branch it must merge
/// into, and why any link cannot be followed.
fn linked_pull_requests(
    rt: &Run,
    task: &Task,
    target: &str,
    history: &[TaskHistoryEntry],
) -> (BTreeMap<u64, String>, Vec<String>) {
    let mut pulls = accepted_handoff_pull_requests(rt.stored(), &task.id);
    let mut unread = BTreeSet::new();
    let origin = task::origin_repository(&rt.base().paths().repo_root);
    for reference in task
        .external_refs
        .iter()
        .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
    {
        let elsewhere = |number| {
            let named = pull_request_repository(reference.url.as_deref()?, number)?;
            Some(!named.eq_ignore_ascii_case(origin.as_deref()?))
        };
        match reference.id.parse::<u64>() {
            Ok(number) if elsewhere(number) != Some(true) => {
                pulls.entry(number).or_insert_with(|| target.to_string());
            }
            Ok(_) => {
                unread.insert(format!(
                    "pull request {} is in another repository",
                    reference.url.as_deref().unwrap_or(&reference.id)
                ));
            }
            Err(_) => {
                unread.insert(format!("pull request {} could not be read", reference.id));
            }
        }
    }
    match linked_manual_pull_request(history) {
        Ok(Some(number)) => {
            pulls.entry(number).or_insert_with(|| target.to_string());
        }
        Ok(None) => {}
        Err(reason) => {
            unread.insert(reason);
        }
    }
    (pulls, unread.into_iter().collect())
}

/// The landing a CLI, MCP or dashboard field write to done is judged by, read
/// before the task lock. `None` when the write closes no task in review.
pub(super) fn observe_for_done(
    rt: &Run,
    id: &str,
    target: Option<TaskStatus>,
) -> Result<Option<TaskLanding>, OrbitError> {
    if target != Some(TaskStatus::Done) {
        return Ok(None);
    }
    let task = task::get_task(rt.stored(), id)?;
    if task.status != TaskStatus::Review {
        return Ok(None);
    }
    task_landing(rt, &task).map(Some)
}

/// Admit a move of `task` to `target`, under its lock. A task in review closes
/// as done when `landing` shows a landing or needs none, or when `reason`
/// states why it lands nothing. The returned entry records that reason.
pub(super) fn admit_done(
    task: &Task,
    target: Option<TaskStatus>,
    landing: Option<&TaskLanding>,
    reason: Option<&str>,
    actor: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let id = &task.id;
    if task.status != TaskStatus::Review || target != Some(TaskStatus::Done) {
        return match reason {
            None => Ok(None),
            Some(_) => Err(OrbitError::InvalidInput(format!(
                "`lands_nothing` states why a task in review closes as done without a landing; \
                 task {id} is in {} and this write does not do that",
                task.status
            ))),
        };
    }
    let landing = landing.ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "task {id} moved to review during this write; try again"
        ))
    })?;
    let reason = reason.map(str::trim);
    if reason == Some("") {
        return Err(OrbitError::InvalidInput(
            "`lands_nothing` needs a reason".to_string(),
        ));
    }
    let finding = match (landing, reason) {
        (_, None) => {
            return match landing.question() {
                None => Ok(None),
                Some(question) => Err(OrbitError::InvalidInput(format!(
                    "task {id} was not closed. {question} Land the change first. If the task \
                     lands nothing, close it with the reason: `--lands-nothing \"<reason>\"` on \
                     `orbit task update`, or `lands_nothing` on orbit.task.update"
                ))),
            };
        }
        (TaskLanding::Landed(evidence), Some(_)) => {
            return Err(OrbitError::InvalidInput(format!(
                "`lands_nothing` does not apply to task {id}: {evidence}. Close it without that \
                 reason"
            )));
        }
        (TaskLanding::NotExpected, Some(_)) => "This task delivers no change.".to_string(),
        (_, Some(_)) => landing.question().unwrap_or_default(),
    };
    Ok(Some(
        TaskHistoryEntry::new(Utc::now(), actor, CLOSED_WITHOUT_LANDING_EVENT).with_note(Some(
            format!(
                "{finding} Reason: {}",
                redact_all(reason.unwrap_or_default())
            ),
        )),
    ))
}

/// Refuse a completion that cannot carry a reason, pointing at the update
/// that can. `first` is what to do before that update.
pub(crate) fn refuse_unlanded(
    id: &str,
    landing: &TaskLanding,
    first: &str,
) -> Result<(), OrbitError> {
    match landing.question() {
        None => Ok(()),
        Some(question) => Err(OrbitError::InvalidInput(format!(
            "task {id} was not closed. {question} Land the change first. If the task lands \
             nothing, {first}, then close it with `orbit task update {id} --status done \
             --lands-nothing \"<reason>\"` (orbit.task.update: `lands_nothing`)"
        ))),
    }
}
