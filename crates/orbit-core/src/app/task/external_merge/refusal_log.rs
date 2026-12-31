//! Durable dedup for settlement-pass refusal logs.
//!
//! Each clock tick is a new process, so memory of what was already logged
//! cannot live in the process. A coded "could not settle" refusal is written
//! to the task's history by `record_sweep_refusal`, and the full line is
//! logged only when that write is new or the reason changed. Refusals history
//! does not capture, and the time of the last hourly summary, live in the
//! workspace's existing `state/auto-tasks.json`.

use chrono::{DateTime, Utc};
use orbit_types::workflow::SettlementRefusalLog;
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

/// One pass's view of the cursor file. Drop writes what this pass changed.
pub(super) struct PassNotices {
    path: PathBuf,
    pass: &'static str,
    /// `None` when the cursor file could not be read: log every refusal and
    /// do not rewrite the file.
    log: Option<SettlementRefusalLog>,
    /// Task id → full reason, for the hourly summary. One entry per task.
    seen: BTreeMap<String, String>,
    /// Open keys this pass still stands for. Absent keys of this pass are pruned.
    kept: BTreeSet<String>,
    suppressed: u64,
    dirty: bool,
    /// Set once the pass has judged every candidate, so a failure before that
    /// does not drop standing notices.
    completed: bool,
    finished: bool,
}

impl PassNotices {
    /// Load this workspace's notices. A missing file is an empty record and
    /// may be written. An unreadable file logs every current refusal and is
    /// left untouched.
    pub(super) fn open(state_dir: &Path, pass: &'static str) -> Self {
        let path = orbit_store::cursor_state_path(state_dir);
        let log = match orbit_store::AutoTaskStore::cursor_store(&path)
            .read()
            .auto_task()
            .get()
        {
            Ok(state) => Some(state.settlement_refusals),
            Err(error) => {
                tracing::warn!(
                    target: "orbit.core.external_merge",
                    pass,
                    error = %error,
                    "could not read settlement refusal notices; logging this pass in full"
                );
                None
            }
        };
        Self {
            path,
            pass,
            log,
            seen: BTreeMap::new(),
            kept: BTreeSet::new(),
            suppressed: 0,
            dirty: false,
            completed: false,
            finished: false,
        }
    }

    fn save(&self, updated: &SettlementRefusalLog) {
        let pass = self.pass;
        let saved = orbit_store::AutoTaskStore::cursor_store(&self.path).write(|tx| {
            let mut session = tx.auto_task()?;
            let before = session.state.settlement_refusals.clone();
            apply_pass(&mut session.state.settlement_refusals, pass, updated);
            if session.state.settlement_refusals == before {
                return Ok(());
            }
            session.put()?;
            Ok(())
        });
        if let Err(error) = saved {
            tracing::warn!(
                target: "orbit.core.external_merge",
                pass,
                error = %error,
                "could not record settlement refusal notices"
            );
        }
    }

    /// The pass finished judging. Standing notices this pass did not see are
    /// dropped, and the hourly line is considered.
    pub(super) fn complete(&mut self) {
        self.completed = true;
    }

    /// Count `task_id` as still waiting. Returns whether the full line should
    /// be logged: the first time this reason is seen, and again when it changes.
    pub(super) fn admit(&mut self, kind: &str, task_id: &str, reason: &str) -> bool {
        self.seen.insert(task_id.to_string(), reason.to_string());
        let Some(log) = self.log.as_mut() else {
            return true;
        };
        let key = open_key(self.pass, kind, task_id);
        self.kept.insert(key.clone());
        match log.open.get(&key).map(String::as_str) {
            Some(stored) if stored == reason => {
                self.suppressed += 1;
                false
            }
            _ => {
                log.open.insert(key, reason.to_string());
                self.dirty = true;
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

    fn persist(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let Some(mut log) = self.log.take() else {
            return;
        };
        if self.completed {
            let prefix = format!("{}/", self.pass);
            let before = log.open.len();
            log.open
                .retain(|key, _| !key.starts_with(&prefix) || self.kept.contains(key));
            if log.open.len() != before {
                self.dirty = true;
            }
            self.summarize(&mut log);
        }
        if self.dirty {
            self.save(&log);
        }
    }

    fn summarize(&mut self, log: &mut SettlementRefusalLog) {
        if self.seen.is_empty() {
            return;
        }
        let now = Utc::now();
        let due = match log
            .summary_at
            .get(self.pass)
            .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        {
            None => {
                log.summary_at
                    .insert(self.pass.to_string(), now.to_rfc3339());
                self.dirty = true;
                false
            }
            Some(at) => now.signed_duration_since(at) >= HOUR,
        };
        if !due {
            return;
        }
        log.summary_at
            .insert(self.pass.to_string(), now.to_rfc3339());
        self.dirty = true;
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
}

impl Drop for PassNotices {
    fn drop(&mut self) {
        self.persist();
    }
}

fn open_key(pass: &str, kind: &str, task_id: &str) -> String {
    format!("{pass}/{kind}/{task_id}")
}

/// Replace only this pass's open keys and summary time. Another pass's
/// entries, loaded under the cursor lock, stay as they are.
fn apply_pass(state: &mut SettlementRefusalLog, pass: &str, updated: &SettlementRefusalLog) {
    let prefix = format!("{pass}/");
    state.open.retain(|key, _| !key.starts_with(&prefix));
    for (key, reason) in &updated.open {
        if key.starts_with(&prefix) {
            state.open.insert(key.clone(), reason.clone());
        }
    }
    if let Some(at) = updated.summary_at.get(pass) {
        state.summary_at.insert(pass.to_string(), at.clone());
    }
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
