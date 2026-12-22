use orbit_types::task::{TaskComplexity, TaskStatus};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::run::MAX_EXCLUDED_SAMPLE;
use crate::app::task::pilot::is_no_diff_task;
use crate::app::task::pilot::skips_pilot;

/// Bounded evidence for routine (non-explicit) discovery exclusions: every
/// excluded task is counted by reason, but only a capped sample is itemized
/// so response size stops scaling with terminal workspace history. Explicit
/// selections report every excluded task.
#[derive(Default)]
pub(super) struct ExcludedEvidence {
    pub(super) explicit: bool,
    pub(super) sample: Vec<Value>,
    pub(super) total: usize,
    pub(super) by_reason: BTreeMap<&'static str, usize>,
}

impl ExcludedEvidence {
    pub(super) fn explicit() -> Self {
        Self {
            explicit: true,
            ..Self::default()
        }
    }

    pub(super) fn record(
        &mut self,
        task_id: &str,
        reason: &'static str,
        active_preparations: &BTreeMap<String, BTreeSet<String>>,
    ) {
        self.record_entry(task_id, reason, None, active_preparations);
    }

    pub(super) fn record_with_status(
        &mut self,
        task_id: &str,
        reason: &'static str,
        status: TaskStatus,
        active_preparations: &BTreeMap<String, BTreeSet<String>>,
    ) {
        self.record_entry(task_id, reason, Some(status), active_preparations);
    }

    fn record_entry(
        &mut self,
        task_id: &str,
        reason: &'static str,
        status: Option<TaskStatus>,
        active_preparations: &BTreeMap<String, BTreeSet<String>>,
    ) {
        self.total += 1;
        *self.by_reason.entry(reason).or_default() += 1;
        // Explicit selections report every skipped task; only automatic discovery
        // samples exclusions from potentially unbounded workspace history.
        if !self.explicit
            && reason != "already_preparing"
            && self.sample.len() >= MAX_EXCLUDED_SAMPLE
        {
            return;
        }
        let mut entry = json!({ "task_id": task_id, "reason": reason });
        if let Some(status) = status
            && let Value::Object(fields) = &mut entry
        {
            fields.insert("status".to_string(), json!(status));
        }
        if matches!(reason, "active_pilot_prepared" | "already_preparing")
            && let Some(run_ids) = active_preparations.get(task_id)
            && let Value::Object(fields) = &mut entry
        {
            fields.insert("prepared_by_run_ids".to_string(), json!(run_ids));
        }
        self.sample.push(entry);
    }
}

pub(super) fn automatic_exclusion_reason(
    status: TaskStatus,
    context_files: &[String],
    complexity: Option<TaskComplexity>,
    tags: &[String],
    exclude_no_diff: bool,
    exclude_no_pilot: bool,
) -> Option<&'static str> {
    if !matches!(status, TaskStatus::Proposed | TaskStatus::Backlog) {
        return Some("status_not_eligible");
    }
    if !context_files.is_empty() && complexity.is_some_and(TaskComplexity::is_assessed) {
        return Some("context_files_not_empty");
    }
    // In `task_pilot` routine runs, no-diff tasks (`no-diff-expected` and
    // its alias `no-diff-needed`) produce their deliverable outside the
    // repository and are skipped so routine ticks do not re-pilot them;
    // `no-pilot` is skipped whenever unforced.
    pilot_skip_exclusion_reason(tags, exclude_no_diff, exclude_no_pilot)
}

/// Tag-based pilot skip alone (`no-pilot` on any unforced run;
/// `no-diff-expected` / `no-diff-needed` on unforced `task_pilot` routine runs):
/// an independent gate checked separately wherever `context_files_not_empty` is
/// waived for a stale repilot.
pub(super) fn pilot_skip_exclusion_reason(
    tags: &[String],
    exclude_no_diff: bool,
    exclude_no_pilot: bool,
) -> Option<&'static str> {
    let skipped =
        (exclude_no_pilot && skips_pilot(tags)) || (exclude_no_diff && is_no_diff_task(tags));
    skipped.then_some("no_diff_task")
}

pub(super) fn task_snapshot(
    id: &str,
    title: &str,
    status: TaskStatus,
    complexity: Option<TaskComplexity>,
    tags: &[String],
    context_files: &[String],
) -> Value {
    json!({
        "task_id": id,
        "title": title,
        "status": status,
        "complexity": complexity,
        "tags": tags,
        "context_files_before": context_files,
    })
}
