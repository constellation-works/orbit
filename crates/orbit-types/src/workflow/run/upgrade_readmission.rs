//! The owner's circuit breaker on automatic readmission after Orbit upgrade
//! refusals.
//!
//! A run whose agent an Orbit upgrade refused mid-step (`[upgrade_pending]`)
//! returns its task to the backlog with its candidate kept, and the next
//! admission resumes it. When the refusal does not clear, that loop never
//! ends on its own. The owner therefore counts such outcomes per task, in the
//! task's own history, so the count is shared by owner-local runs, claimed
//! leaves settled by any follower, successor drains and every host.
//!
//! An *episode* is the run of history since the task's last verified progress:
//! a status change to `review` or `done` (a delivery stage completed), or an
//! operator's reset ([`UPGRADE_READMISSION_RESET_EVENT`]). Requeues, probes,
//! waiting and time do not end it. Inside an episode the owner allows
//! [`UPGRADE_READMISSION_LIMIT`] qualifying outcomes — the first failed
//! attempt and two automatic retries — and the last of them blocks the task
//! ([`UPGRADE_READMISSION_EXHAUSTED_EVENT`]) with its candidate kept, so no
//! fourth worker starts.
//!
//! Each outcome is keyed by its attempt (the owner run or the claim), written
//! into its history note as `attempt=<id>`, so a replayed finalization or a
//! duplicate settlement of the same attempt adds nothing. The limit is an
//! aggregate over the episode: alternating refusal kinds, hosts or builds are
//! not progress.

use chrono::{DateTime, Utc};

use crate::task::{TaskHistoryEntry, TaskStatus};

/// Qualifying no-progress upgrade outcomes an episode allows; the last one
/// blocks the task instead of requeueing it.
pub const UPGRADE_READMISSION_LIMIT: usize = 3;

/// History event of the outcome that exhausted the episode and blocked the
/// task with its candidate kept.
pub const UPGRADE_READMISSION_EXHAUSTED_EVENT: &str = "upgrade_readmission_exhausted";

/// History event an operator's reasoned requeue of an exhausted task writes,
/// after rechecking upgrade compatibility; it starts a new episode.
pub const UPGRADE_READMISSION_RESET_EVENT: &str = "upgrade_readmission_reset";

const ATTEMPT_TOKEN: &str = "attempt=";

/// What ended the previous episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReadmissionProgress {
    pub event: String,
    pub at: DateTime<Utc>,
}

/// What the owner does with a new qualifying outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeReadmission {
    /// The attempt is already counted: a replayed or duplicate settlement.
    Duplicate,
    /// Return the task to the backlog; this is outcome `ordinal` of
    /// [`UPGRADE_READMISSION_LIMIT`].
    Requeue { ordinal: usize },
    /// Block the task with its candidate kept.
    Exhausted,
}

/// The task's current automatic-readmission episode, read from its history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeReadmissionEpisode {
    /// Distinct attempt ids of the episode's qualifying outcomes, oldest first.
    pub attempts: Vec<String>,
    /// Whether an outcome already exhausted the episode.
    pub exhausted: bool,
    /// The progress that opened the episode, if history records one.
    pub last_progress: Option<UpgradeReadmissionProgress>,
}

impl UpgradeReadmissionEpisode {
    /// The episode `history` (oldest first) ends in.
    #[must_use]
    pub fn of(history: &[TaskHistoryEntry]) -> Self {
        let mut episode = Self::default();
        let mut attempts = Vec::new();
        for entry in history.iter().rev() {
            if ends_episode(entry) {
                episode.last_progress = Some(UpgradeReadmissionProgress {
                    event: entry.event.clone(),
                    at: entry.at,
                });
                break;
            }
            if !is_qualifying(entry) {
                continue;
            }
            episode.exhausted |= entry.event == UPGRADE_READMISSION_EXHAUSTED_EVENT;
            let id = attempt_id(entry);
            if !attempts.contains(&id) {
                attempts.push(id);
            }
        }
        attempts.reverse();
        episode.attempts = attempts;
        episode
    }

    /// The decision for a new qualifying outcome of `attempt_id`.
    #[must_use]
    pub fn decide(&self, attempt_id: &str) -> UpgradeReadmission {
        if self.attempts.iter().any(|seen| seen == attempt_id) {
            UpgradeReadmission::Duplicate
        } else if self.exhausted || self.attempts.len() + 1 >= UPGRADE_READMISSION_LIMIT {
            UpgradeReadmission::Exhausted
        } else {
            UpgradeReadmission::Requeue {
                ordinal: self.attempts.len() + 1,
            }
        }
    }

    /// The exhausted task's status note: the attempts, the blocker, the
    /// candidate, the last progress and the next safe action. `attempt_id`
    /// is the exhausting attempt, which the note keys.
    #[must_use]
    pub fn exhausted_note(
        &self,
        task_id: &str,
        attempt_id: &str,
        blocker: &str,
        candidate: &str,
    ) -> String {
        let mut attempts = self.attempts.clone();
        if !attempts.iter().any(|seen| seen == attempt_id) {
            attempts.push(attempt_id.to_string());
        }
        let progress = self.last_progress.as_ref().map_or_else(
            || "none recorded".to_string(),
            |progress| format!("{} at {}", progress.event, progress.at.to_rfc3339()),
        );
        format!(
            "upgrade readmission exhausted: attempts {attempts}; candidate: {candidate}; \
             blocker: {blocker}; next: once the upgrade settles (`orbit doctor`), `orbit task \
             requeue {task_id} --reason '<why>'` rechecks it and starts a new episode; last \
             progress: {progress}; {token}",
            attempts = attempts.join(", "),
            token = upgrade_attempt_token(attempt_id),
        )
    }
}

/// The `attempt=<id>` token an outcome's history note carries.
#[must_use]
pub fn upgrade_attempt_token(attempt_id: &str) -> String {
    format!("{ATTEMPT_TOKEN}{attempt_id}")
}

/// Whether the latest status decision in `history` is an upgrade requeue,
/// so the task waits on the upgrade that refused it.
#[must_use]
pub fn awaits_upgrade_settlement(history: &[TaskHistoryEntry]) -> bool {
    history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .is_some_and(|entry| {
            entry.event == super::UPGRADE_PENDING_REQUEUED_EVENT
                && entry.to_status == Some(TaskStatus::Backlog)
        })
}

fn ends_episode(entry: &TaskHistoryEntry) -> bool {
    entry.event == UPGRADE_READMISSION_RESET_EVENT
        || matches!(entry.to_status, Some(TaskStatus::Review | TaskStatus::Done))
}

fn is_qualifying(entry: &TaskHistoryEntry) -> bool {
    entry.event == super::UPGRADE_PENDING_REQUEUED_EVENT
        || entry.event == UPGRADE_READMISSION_EXHAUSTED_EVENT
}

/// The attempt an outcome's note names: its `attempt=` token, else the run
/// an older requeue note named, else the entry's own time.
fn attempt_id(entry: &TaskHistoryEntry) -> String {
    let note = entry.note.as_deref().unwrap_or_default();
    [ATTEMPT_TOKEN, "run_id="]
        .iter()
        .find_map(|token| {
            let (_, rest) = note.rsplit_once(token)?;
            let id = rest
                .split(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | ')'))
                .next()?;
            (!id.is_empty()).then(|| id.to_string())
        })
        .unwrap_or_else(|| entry.at.to_rfc3339())
}
