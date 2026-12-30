//! Suppress repeated `WARN` lines for unchanged settlement-pass refusals.
//!
//! Each `(pass, kind, task_id)` logs its full original `WARN` when first seen
//! and immediately whenever its reason changes. While the same refusal stands,
//! repeats stay silent and one hourly `WARN` summary per pass reports how many
//! tasks still wait and why. State lives strictly in memory so a process
//! restart logs every current refusal once again.

#[cfg(feature = "test-support")]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const SUMMARY_INTERVAL: Duration = Duration::from_secs(3600);

const MAX_SUMMARY_REASON_CHARS: usize = 160;

const MAX_SUMMARY_REASONS: usize = 10;

static TRACKER: LazyLock<Mutex<RefusalLogTracker>> =
    LazyLock::new(|| Mutex::new(RefusalLogTracker::default()));

#[cfg(feature = "test-support")]
thread_local! {
    static TEST_CLOCK_OFFSET: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Which owner pass emitted the refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PassKind {
    SettleMerged,
    AutoLand,
}

impl PassKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::SettleMerged => "settle_merged",
            Self::AutoLand => "auto_land",
        }
    }
}

/// Which of the three repeated refusal messages is being gated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RefusalKind {
    RecordSettlementRefusal,
    SettleMerged,
    AutoLand,
}

impl RefusalKind {
    fn label(self) -> &'static str {
        match self {
            Self::RecordSettlementRefusal => "could not record external-merge settlement refusal",
            Self::SettleMerged => "could not settle a task from its merged delivery pull request",
            Self::AutoLand => "could not land a task's delivered pull request",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PassKey {
    workspace: PathBuf,
    pass: PassKind,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RefusalKey {
    kind: RefusalKind,
    task_id: String,
}

#[derive(Debug, Clone)]
struct RefusalEntry {
    reason: String,
    summary_reason: String,
}

#[derive(Debug, Default)]
struct PassState {
    active: BTreeMap<RefusalKey, RefusalEntry>,
    last_summary: Option<Instant>,
    suppressed_repeats: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct RefusalSummary {
    pass: PassKind,
    waiting_tasks: usize,
    suppressed_repeats: u64,
    reasons: String,
}

#[derive(Debug, Default)]
struct RefusalLogTracker {
    passes: BTreeMap<PassKey, PassState>,
}

impl RefusalLogTracker {
    fn record(
        &mut self,
        pass_key: PassKey,
        key: RefusalKey,
        entry: RefusalEntry,
        now: Instant,
    ) -> bool {
        let state = self.passes.entry(pass_key).or_default();
        if let Some(existing) = state.active.get(&key)
            && existing.reason == entry.reason
        {
            state.suppressed_repeats += 1;
            return false;
        }
        if state.last_summary.is_none() {
            state.last_summary = Some(now);
        }
        state.active.insert(key, entry);
        true
    }

    fn finish_pass(
        &mut self,
        workspace: &Path,
        pass: PassKind,
        seen: &BTreeSet<RefusalKey>,
        now: Instant,
    ) -> Option<RefusalSummary> {
        let pass_key = PassKey {
            workspace: workspace.to_path_buf(),
            pass,
        };
        let state = self.passes.get_mut(&pass_key)?;
        state.active.retain(|key, _| seen.contains(key));
        if state.active.is_empty() {
            self.passes.remove(&pass_key);
            return None;
        }
        if state.suppressed_repeats == 0 {
            return None;
        }
        let last_summary = state.last_summary.unwrap_or(now);
        if now.saturating_duration_since(last_summary) < SUMMARY_INTERVAL {
            return None;
        }
        let waiting_tasks = state
            .active
            .keys()
            .map(|key| key.task_id.as_str())
            .collect::<BTreeSet<_>>()
            .len();
        let suppressed_repeats = state.suppressed_repeats;
        let reasons = format_reason_counts(&state.active);
        state.suppressed_repeats = 0;
        state.last_summary = Some(now);
        Some(RefusalSummary {
            pass,
            waiting_tasks,
            suppressed_repeats,
            reasons,
        })
    }
}

/// Tracks the refusals observed during one settlement or auto-landing pass.
pub(super) struct PassRefusalLog {
    workspace: PathBuf,
    pass: PassKind,
    seen: BTreeSet<RefusalKey>,
}

impl PassRefusalLog {
    pub(super) fn new(workspace: &Path, pass: PassKind) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            pass,
            seen: BTreeSet::new(),
        }
    }

    /// Return `true` when the caller should emit the full `WARN` event
    /// (first occurrence for this task and refusal kind, or changed reason).
    pub(super) fn should_log(
        &mut self,
        kind: RefusalKind,
        task_id: &str,
        reason: String,
        summary_reason: String,
    ) -> bool {
        let key = RefusalKey {
            kind,
            task_id: task_id.to_string(),
        };
        self.seen.insert(key.clone());
        let mut tracker = TRACKER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tracker.record(
            PassKey {
                workspace: self.workspace.clone(),
                pass: self.pass,
            },
            key,
            RefusalEntry {
                reason,
                summary_reason,
            },
            now(),
        )
    }

    /// Prune resolved refusals from this pass and emit the hourly summary if
    /// one is due. Call only when the pass finishes normally.
    pub(super) fn finish(self) {
        let summary = {
            let mut tracker = TRACKER
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tracker.finish_pass(&self.workspace, self.pass, &self.seen, now())
        };
        if let Some(summary) = summary {
            tracing::warn!(
                target: "orbit.core.external_merge",
                pass = summary.pass.as_str(),
                waiting_tasks = summary.waiting_tasks,
                suppressed_repeats = summary.suppressed_repeats,
                reasons = %summary.reasons,
                "settlement pass refusals still waiting"
            );
        }
    }
}

/// Condense an arbitrary error string to one bounded line for the hourly
/// summary while keeping full error text on the first/changed log line.
pub(super) fn compact_reason(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error");
    if first_line.chars().count() <= MAX_SUMMARY_REASON_CHARS {
        first_line.to_string()
    } else {
        let truncated: String = first_line.chars().take(MAX_SUMMARY_REASON_CHARS).collect();
        format!("{truncated}...")
    }
}

/// Clear in-memory refusal state for `workspace` to simulate a process restart.
#[cfg(feature = "test-support")]
pub fn reset_refusal_log(workspace: &Path) {
    let mut tracker = TRACKER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    tracker.passes.retain(|key, _| key.workspace != workspace);
}

/// Advance the current thread's refusal-log clock for deterministic tests.
#[cfg(feature = "test-support")]
pub fn advance_refusal_log_clock(delta: Duration) {
    TEST_CLOCK_OFFSET.with(|offset| offset.set(offset.get() + delta));
}

fn format_reason_counts(active: &BTreeMap<RefusalKey, RefusalEntry>) -> String {
    let mut counts: BTreeMap<(&'static str, &str), usize> = BTreeMap::new();
    for (key, entry) in active {
        *counts
            .entry((key.kind.label(), entry.summary_reason.as_str()))
            .or_insert(0) += 1;
    }
    let mut entries: Vec<_> = counts.into_iter().collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let omitted = entries.len().saturating_sub(MAX_SUMMARY_REASONS);
    let mut parts: Vec<String> = entries
        .into_iter()
        .take(MAX_SUMMARY_REASONS)
        .map(|((label, reason), count)| format!("{label} ({reason}): {count}"))
        .collect();
    if omitted > 0 {
        parts.push(format!("+{omitted} more reason(s)"));
    }
    parts.join("; ")
}

fn now() -> Instant {
    #[cfg(feature = "test-support")]
    {
        Instant::now() + TEST_CLOCK_OFFSET.with(Cell::get)
    }
    #[cfg(not(feature = "test-support"))]
    {
        Instant::now()
    }
}
