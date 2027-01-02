//! Durable dedup for settlement-pass refusal logs.
//!
//! Each clock tick is a new process, so memory of what was already logged
//! cannot live in the process. A coded "could not settle" refusal is written
//! to the task's history by `record_sweep_refusal`, and the full line is
//! logged only when that write is new or the reason changed. Refusals history
//! does not capture, and the time of the last hourly summary, live in the
//! workspace's existing `state/auto-tasks.json`. Every load-decide-merge-save
//! runs atomically under the cursor file lock so overlapping passes keep newer
//! keys, newer reasons, newer removals, and monotonic summary timestamps.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Owner pass that settles merged delivery pull requests.
pub(super) const PASS_SETTLE: &str = "settle";

/// Owner pass that lands an authorised delivery pull request.
pub(super) const PASS_LAND: &str = "land";

/// `record_sweep_refusal` failed, so history does not hold the refusal.
pub(super) const KIND_RECORD: &str = "record";

/// Uncoded "could not settle", or a coded one history failed to record.
pub(super) const KIND_SETTLE: &str = "settle";

/// "could not land a task's delivered pull request".
pub(super) const KIND_LAND: &str = "land";

/// How long a pass waits before its next summary of standing refusals.
const HOUR: chrono::Duration = chrono::Duration::hours(1);

/// Characters kept of the hourly reason breakdown, including the ellipsis.
const REASON_CHARS: usize = 160;

enum NoticeError {
    Read(OrbitError),
    Write(OrbitError),
}

/// One pass's view of the cursor file. First-error decisions and completion
/// updates serialize atomically under the cursor lock.
pub(super) struct PassNotices {
    path: PathBuf,
    pass: &'static str,
    /// Open keys for `self.pass` when this pass opened (and keys this pass
    /// itself persisted), used so completion only prunes unchanged keys that
    /// already existed before this pass began.
    initial_open: BTreeMap<String, String>,
    /// False when opening the cursor file failed to read or parse it.
    initial_known: bool,
    /// Emit the read-error warning at most once per pass.
    read_error_logged: bool,
    /// Task id → full reason, for the hourly summary. One entry per task.
    seen: BTreeMap<String, String>,
    /// Open keys this pass still stands for. Absent unchanged initial keys
    /// of this pass are pruned on completion.
    kept: BTreeSet<String>,
    suppressed: u64,
    /// Set once the pass has judged every candidate, so a failure before that
    /// does not drop standing notices.
    completed: bool,
    finished: bool,
}

impl PassNotices {
    /// Snapshot this pass's existing keys under the cursor lock. A missing
    /// file is an empty record and is left untouched until a refusal or
    /// summary needs to be written. An unreadable file logs every current
    /// refusal and is left untouched.
    pub(super) fn open(state_dir: &Path, pass: &'static str) -> Self {
        let path = orbit_store::cursor_state_path(state_dir);
        let mut notices = Self {
            path,
            pass,
            initial_open: BTreeMap::new(),
            initial_known: false,
            read_error_logged: false,
            seen: BTreeMap::new(),
            kept: BTreeSet::new(),
            suppressed: 0,
            completed: false,
            finished: false,
        };
        if matches!(
            std::fs::symlink_metadata(&notices.path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            notices.initial_known = true;
            return notices;
        }
        let prefix = format!("{pass}/");
        let loaded = orbit_store::AutoTaskStore::cursor_store(&notices.path).write(|tx| {
            let session = match tx.auto_task() {
                Ok(session) => session,
                Err(error) => return Ok(Err(NoticeError::Read(error))),
            };
            Ok(Ok(session
                .state
                .settlement_refusals
                .open
                .into_iter()
                .filter(|(key, _)| key.starts_with(&prefix))
                .collect::<BTreeMap<_, _>>()))
        });
        match loaded {
            Ok(Ok(open)) => {
                notices.initial_open = open;
                notices.initial_known = true;
            }
            Ok(Err(NoticeError::Read(error))) => notices.warn_read_error(&error),
            Ok(Err(NoticeError::Write(error))) | Err(error) => warn_write_error(pass, &error),
        }
        notices
    }

    /// The pass finished judging. Unchanged initial notices this pass did not
    /// see are dropped, and the hourly line is considered.
    pub(super) fn complete(&mut self) {
        self.completed = true;
    }

    /// Count `task_id` as still waiting. Atomically decides and persists under
    /// the cursor lock whether the full line should be logged: the first time
    /// this reason is seen, and again when it changes (without letting an
    /// older overlapping pass overwrite or revive what a newer one changed
    /// or removed).
    pub(super) fn admit(&mut self, kind: &str, task_id: &str, reason: &str) -> bool {
        let key = open_key(self.pass, kind, task_id);
        self.kept.insert(key.clone());
        let initial_known = self.initial_known;
        let initial_reason = self.initial_open.get(&key).map(String::as_str);
        let mut removed = false;
        let outcome = orbit_store::AutoTaskStore::cursor_store(&self.path).write(|tx| {
            let mut session = match tx.auto_task() {
                Ok(session) => session,
                Err(error) => return Ok(Err(NoticeError::Read(error))),
            };
            let stored = session.state.settlement_refusals.open.get(&key).cloned();
            match stored.as_deref() {
                Some(existing) if existing == reason => Ok(Ok(false)),
                Some(existing) if initial_known && Some(existing) != initial_reason => {
                    // Another pass changed this key after this pass opened.
                    // Keep the newer value rather than rolling it back.
                    Ok(Ok(false))
                }
                None if initial_reason == Some(reason) => {
                    // Another pass saw this refusal end after this pass
                    // opened. This pass's observation is the older one.
                    removed = true;
                    Ok(Ok(false))
                }
                _ => {
                    session
                        .state
                        .settlement_refusals
                        .open
                        .insert(key.clone(), reason.to_string());
                    if let Err(error) = session.put() {
                        return Ok(Err(NoticeError::Write(error)));
                    }
                    Ok(Ok(true))
                }
            }
        });
        // A removed refusal is not waiting, so the hourly summary omits it.
        // `seen` is per task, so leave another kind's entry for it standing.
        if !removed {
            self.seen.insert(task_id.to_string(), reason.to_string());
        }
        match outcome {
            Ok(Ok(true)) => {
                if self.initial_known {
                    self.initial_open.insert(key, reason.to_string());
                }
                true
            }
            Ok(Ok(false)) => {
                if !removed {
                    self.suppressed += 1;
                }
                false
            }
            Ok(Err(NoticeError::Read(error))) => {
                self.warn_read_error(&error);
                true
            }
            Ok(Err(NoticeError::Write(error))) | Err(error) => {
                warn_write_error(self.pass, &error);
                true
            }
        }
    }

    /// A coded settle refusal whose history write is the log-once signal.
    /// `recorded` is what `record_sweep_refusal` returned: the full line was
    /// logged by the caller only when it is true.
    pub(super) fn note_coded(&mut self, task_id: &str, reason: &str, recorded: bool) {
        self.seen.insert(task_id.to_string(), reason.to_string());
        if !recorded {
            self.suppressed += 1;
        }
    }

    fn warn_read_error(&mut self, error: &OrbitError) {
        if self.read_error_logged {
            return;
        }
        self.read_error_logged = true;
        tracing::warn!(
            target: "orbit.core.external_merge",
            pass = self.pass,
            error = %error,
            "could not read settlement refusal notices; logging this pass in full"
        );
    }

    fn persist(&mut self) {
        if self.finished || !self.completed {
            return;
        }
        self.finished = true;
        let can_prune = self.initial_known && !self.initial_open.is_empty();
        let need_summary = !self.seen.is_empty();
        if !can_prune && !need_summary {
            return;
        }
        let pass = self.pass;
        let prefix = format!("{pass}/");
        let initial_known = self.initial_known;
        let initial_open = &self.initial_open;
        let kept = &self.kept;
        let outcome = orbit_store::AutoTaskStore::cursor_store(&self.path).write(|tx| {
            let mut session = match tx.auto_task() {
                Ok(session) => session,
                Err(error) => return Ok(Err(NoticeError::Read(error))),
            };
            let before = session.state.settlement_refusals.clone();
            if initial_known {
                // Prune only keys already present and unchanged when this pass
                // opened so newer keys or updates from overlapping passes stay.
                session
                    .state
                    .settlement_refusals
                    .open
                    .retain(|key, reason| {
                        !key.starts_with(&prefix)
                            || kept.contains(key)
                            || initial_open.get(key) != Some(reason)
                    });
            }
            let summary_due = need_summary
                && advance_summary_at(
                    &mut session.state.settlement_refusals.summary_at,
                    pass,
                    Utc::now(),
                );
            if session.state.settlement_refusals != before
                && let Err(error) = session.put()
            {
                return Ok(Err(NoticeError::Write(error)));
            }
            Ok(Ok(summary_due))
        });
        match outcome {
            Ok(Ok(true)) => {
                let reasons = reason_breakdown(&self.seen);
                tracing::warn!(
                    target: "orbit.core.external_merge",
                    pass = self.pass,
                    waiting_tasks = self.seen.len(),
                    suppressed_repeats = self.suppressed,
                    reasons = %reasons,
                    "settlement pass refusals still waiting"
                );
            }
            Ok(Ok(false)) => {}
            Ok(Err(NoticeError::Read(error))) => self.warn_read_error(&error),
            Ok(Err(NoticeError::Write(error))) | Err(error) => warn_write_error(pass, &error),
        }
    }
}

impl Drop for PassNotices {
    fn drop(&mut self) {
        self.persist();
    }
}

fn open_key(pass: &str, kind: &str, task_id: &str) -> String {
    format!("{pass}/{kind}/{task_id}")
}

/// Anchor or advance `pass`'s hourly summary timestamp monotonically.
/// Returns `true` when the caller should emit the hourly summary line.
fn advance_summary_at(
    summary_at: &mut BTreeMap<String, String>,
    pass: &str,
    now: DateTime<Utc>,
) -> bool {
    let existing = summary_at
        .get(pass)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok());
    match existing {
        None => {
            summary_at.insert(pass.to_string(), now.to_rfc3339());
            false
        }
        Some(at) if now.signed_duration_since(at) >= HOUR => {
            summary_at.insert(pass.to_string(), now.to_rfc3339());
            true
        }
        Some(_) => false,
    }
}

fn warn_write_error(pass: &str, error: &OrbitError) {
    tracing::warn!(
        target: "orbit.core.external_merge",
        pass,
        error = %error,
        "could not record settlement refusal notices"
    );
}

fn reason_breakdown(seen: &BTreeMap<String, String>) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for reason in seen.values() {
        *counts.entry(reason.as_str()).or_default() += 1;
    }
    let mut parts = Vec::with_capacity(counts.len());
    for (reason, count) in &counts {
        parts.push(format!("{count}× {reason}"));
    }
    truncate_chars(&parts.join("; "), REASON_CHARS)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}
