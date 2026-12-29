//! Keeps `pr.awaiting_approval_label` on the pull requests that wait only for
//! a person, and takes it off when that ends.
//!
//! A small file in the workspace's state directory remembers which labels
//! Orbit asked for and what the forge last answered, so a pass without a
//! change sends no request, a task that left review still loses its label, and
//! a request that keeps failing waits longer each time. The file is read here
//! only.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_text;
use orbit_common::process::backoff::exponential_backoff_chrono;
use orbit_types::task::{Task, TaskStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{AcceptedHeads, accepted_heads, read_awaited_approval};
use crate::runtime::Run;

const LABELS_FILE: &str = "awaiting-approval-labels.json";

/// How long one forge answer stands while the records do not change.
const READ_EVERY: Duration = Duration::minutes(5);

const FIRST_RETRY: Duration = Duration::minutes(5);

const LONGEST_RETRY: Duration = Duration::hours(2);

/// What one pass leaves for the next, by task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LabelState {
    labels: BTreeMap<String, AskedLabel>,
    reads: BTreeMap<String, ForgeRead>,
}

/// One label Orbit asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AskedLabel {
    pull_request: u64,
    label: String,
    /// Whether the label is to come off rather than stay on.
    ending: bool,
    /// False until the forge confirmed the label. An unconfirmed request may
    /// still have taken effect, so it is repeated while wanted and undone
    /// after.
    confirmed: bool,
    /// Failures in a row of the request this entry still owes.
    failures: u32,
    retry_at: Option<DateTime<Utc>>,
}

impl AskedLabel {
    fn new(pull_request: u64, label: &str) -> Self {
        Self {
            pull_request,
            label: label.to_string(),
            ending: false,
            confirmed: false,
            failures: 0,
            retry_at: None,
        }
    }

    fn names(&self, pull_request: u64, label: &str) -> bool {
        self.pull_request == pull_request && self.label == label
    }

    fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.retry_at.is_none_or(|at| at <= now)
    }

    /// The label is no longer wanted: its removal starts with no failures.
    fn end(&mut self) {
        if !self.ending {
            self.ending = true;
            self.failures = 0;
            self.retry_at = None;
        }
    }

    fn fail(&mut self, task_id: &str, now: DateTime<Utc>, error: &OrbitError) {
        let wait = exponential_backoff_chrono(FIRST_RETRY, self.failures, LONGEST_RETRY);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + wait);
        tracing::warn!(
            %task_id,
            pull_request = self.pull_request,
            label = %self.label,
            failures = self.failures,
            retry_minutes = wait.num_minutes(),
            %error,
            "could not change the awaiting-approval label; the delivery is unaffected"
        );
    }
}

/// The forge's answer about `asked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ForgeRead {
    asked: AcceptedHeads,
    at: DateTime<Utc>,
    answer: Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Answer {
    Waiting,
    NotWaiting,
    /// The read failed, so the label stays as it is.
    Unread,
}

/// Bring the labels in line with [`awaited_approval`](super::awaited_approval)
/// for every task in review. Sends nothing while no label is configured. A
/// failed read or label call is logged and tried again on a later pass; it
/// changes nothing about the delivery.
pub fn refresh_awaiting_approval_labels(rt: &Run, now: DateTime<Utc>) -> Result<(), OrbitError> {
    let settings = rt.base().settings().pr_settings();
    let Some(label) = settings.awaiting_approval_label.clone() else {
        return Ok(());
    };
    if rt.base().role().is_replica() {
        return Ok(());
    }
    let path = rt.base().paths().state_dir.join(LABELS_FILE);
    let mut state = read_state(&path)?;
    let before = state.clone();
    let in_review = rt.stored().stores().tasks().list_tasks_filtered(
        Some(TaskStatus::Review),
        None,
        None,
        None,
        None,
        None,
    )?;
    let reads = std::mem::take(&mut state.reads);
    let mut wanted = BTreeMap::new();
    let mut unread = BTreeSet::new();
    for task in in_review {
        let (answer, read) = answer_for(rt, &task, reads.get(&task.id), now);
        match (answer, &read) {
            (Answer::Waiting, Some(read)) => {
                wanted.insert(task.id.clone(), read.asked.pull_request);
            }
            (Answer::Unread, _) => {
                unread.insert(task.id.clone());
            }
            _ => {}
        }
        if let Some(read) = read {
            state.reads.insert(task.id, read);
        }
    }
    if state != before {
        write_state(&path, &state)?;
    }
    remove_ended(rt, &path, &mut state, (&wanted, &unread), &label, now)?;
    add_wanted(rt, &path, &mut state, &wanted, &label, now)
}

/// Whether `task` waits only for a person, from `last` while that still
/// stands, and the read to keep.
fn answer_for(
    rt: &Run,
    task: &Task,
    last: Option<&ForgeRead>,
    now: DateTime<Utc>,
) -> (Answer, Option<ForgeRead>) {
    let unread = |error: &OrbitError| {
        tracing::warn!(
            task_id = %task.id,
            %error,
            "could not tell whether a pull request waits only for approval; \
             its label stays as it is"
        );
        Answer::Unread
    };
    let asked = match accepted_heads(rt, task) {
        Ok(Some(asked)) => asked,
        Ok(None) => return (Answer::NotWaiting, None),
        Err(error) => return (unread(&error), last.cloned()),
    };
    if let Some(last) = last.filter(|last| {
        last.asked == asked && last.at <= now && now.signed_duration_since(last.at) < READ_EVERY
    }) {
        return (last.answer, Some(last.clone()));
    }
    let answer = match read_awaited_approval(rt, &asked) {
        Ok(Some(_)) => Answer::Waiting,
        Ok(None) => Answer::NotWaiting,
        Err(error) => unread(&error),
    };
    let read = ForgeRead {
        asked,
        at: now,
        answer,
    };
    (answer, Some(read))
}

/// Take off each label whose task no longer waits, or that has another name
/// or pull request now.
fn remove_ended(
    rt: &Run,
    path: &Path,
    state: &mut LabelState,
    (wanted, unread): (&BTreeMap<String, u64>, &BTreeSet<String>),
    label: &str,
    now: DateTime<Utc>,
) -> Result<(), OrbitError> {
    let forge = rt.host().task_pr_forge();
    let ids: Vec<String> = state.labels.keys().cloned().collect();
    for id in ids.into_iter().filter(|id| !unread.contains(id)) {
        let (pull_request, asked_label) = {
            let Some(asked) = state.labels.get_mut(&id) else {
                continue;
            };
            if wanted
                .get(&id)
                .is_some_and(|pull_request| asked.names(*pull_request, label))
            {
                continue;
            }
            asked.end();
            if !asked.is_due(now) {
                continue;
            }
            (asked.pull_request, asked.label.clone())
        };
        // Another task may still want the same label on a shared pull request,
        // including an unread sibling whose entry has not started ending.
        let shared = wanted
            .values()
            .any(|pull| *pull == pull_request && asked_label == label)
            || unread.iter().any(|other| {
                other != &id
                    && state.labels.get(other).is_some_and(|entry| {
                        !entry.ending && entry.names(pull_request, &asked_label)
                    })
            });
        let removed = if shared {
            Ok(())
        } else {
            forge.remove_pull_request_label(
                &rt.base().paths().repo_root,
                pull_request,
                &asked_label,
            )
        };
        match removed {
            Ok(()) => {
                state.labels.remove(&id);
            }
            Err(error) => {
                if let Some(asked) = state.labels.get_mut(&id) {
                    asked.fail(&id, now, &error);
                }
            }
        }
        write_state(path, state)?;
    }
    Ok(())
}

/// Put the label on each pull request that waits and does not have it yet.
fn add_wanted(
    rt: &Run,
    path: &Path,
    state: &mut LabelState,
    wanted: &BTreeMap<String, u64>,
    label: &str,
    now: DateTime<Utc>,
) -> Result<(), OrbitError> {
    let forge = rt.host().task_pr_forge();
    for (id, pull_request) in wanted {
        let mut asked = match state.labels.get(id) {
            // Its removal is still owed under the old name or pull request.
            Some(had) if !had.names(*pull_request, label) => continue,
            Some(had) if !had.ending => had.clone(),
            _ => AskedLabel::new(*pull_request, label),
        };
        if asked.confirmed || !asked.is_due(now) {
            continue;
        }
        // Written first, so a request whose answer is lost is still undone.
        state.labels.insert(id.clone(), asked.clone());
        write_state(path, state)?;
        match forge.add_pull_request_label(&rt.base().paths().repo_root, *pull_request, label) {
            Ok(()) => {
                asked.confirmed = true;
                asked.failures = 0;
                asked.retry_at = None;
            }
            Err(error) => asked.fail(id, now, &error),
        }
        state.labels.insert(id.clone(), asked);
        write_state(path, state)?;
    }
    Ok(())
}

fn read_state(path: &Path) -> Result<LabelState, OrbitError> {
    match std::fs::read_to_string(path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|error| OrbitError::Store(format!("read {}: {error}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LabelState::default()),
        Err(error) => Err(error.into()),
    }
}

fn write_state(path: &Path, state: &LabelState) -> Result<(), OrbitError> {
    let body = serde_json::to_string(state)
        .map_err(|error| OrbitError::Store(format!("encode the asked labels: {error}")))?;
    Ok(atomic_write_text(path, &body)?)
}
