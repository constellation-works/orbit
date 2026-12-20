//! Per-task history reduction kept between workspace scans.

use chrono::{DateTime, Utc};
use orbit_types::task::{CONTEXT_FILES_WIDENED_EVENT, ContextFilesWidening, TaskStatus};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::block_cause::{SettledFailure, classify_block, entry_marks_run};
use super::scan::entered;
use super::types::{Anchor, Block};
use crate::app::codebase::landed;
use crate::app::codebase::pilot::PilotInputs;
use crate::app::codebase::pilot::inputs;
use crate::app::task;
use crate::runtime::Stored;

/// What one task's history, comments and failed claim settlements say,
/// apart from its envelope: everything a scan otherwise rereads the bundle
/// for, and what [`super::super::stored`] keeps between scans. Envelope fields
/// (status, title, footprint, tags, run) are joined at every scan, so an
/// envelope edit never needs these recomputed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(in crate::app::codebase) struct HistoryFacts {
    /// When the task last entered `done`, whatever its status now.
    pub(in crate::app::codebase) entered_done: Option<DateTime<Utc>>,
    /// When the task last entered `rejected`, whatever its status now.
    pub(in crate::app::codebase) entered_rejected: Option<DateTime<Utc>>,
    pub(in crate::app::codebase) widenings: Vec<(DateTime<Utc>, Vec<Anchor>)>,
    /// Whether a history entry only a job run writes is present.
    pub(in crate::app::codebase) marks_run: bool,
    pub(in crate::app::codebase) blocks: Vec<Block>,
    /// Ascending.
    pub(in crate::app::codebase) backlog_changes: Vec<(DateTime<Utc>, bool)>,
    /// The verified landing receipt: its commit and when it landed.
    pub(in crate::app::codebase) receipt: Option<(String, DateTime<Utc>)>,
    /// The task-pilot receipts, read for a task with a landing receipt.
    pub(in crate::app::codebase) pilot: Option<PilotInputs>,
    /// The receipt commit's changed paths, once a diff produced them. Never
    /// stored as unavailable: missing objects may be fetched later.
    pub(in crate::app::codebase) landed_paths: Option<BTreeSet<String>>,
}

impl HistoryFacts {
    /// Read the task's history (and, for a landed task, its comments) and
    /// derive its facts. The flag is false when a read failed: the facts
    /// then stand for an empty history and must not be stored.
    pub(in crate::app::codebase) fn compute(
        runtime: &Stored,
        id: &str,
        settlements: &[SettledFailure],
    ) -> (Self, bool) {
        let _span = tracing::trace_span!(
            target: "orbit.core.codebase",
            "codebase_task_facts_computed",
            task_id = %id,
        )
        .entered();
        let mut complete = true;
        let history = task::get_task_history(runtime, id).unwrap_or_else(|error| {
            tracing::warn!(task_id = %id, %error, "codebase analytics: task history unreadable");
            complete = false;
            Vec::new()
        });
        let widenings = history
            .iter()
            .filter(|entry| entry.event == CONTEXT_FILES_WIDENED_EVENT)
            .filter_map(|entry| {
                let widening = ContextFilesWidening::from_entry(entry)?;
                let anchors = widening
                    .selectors
                    .iter()
                    .filter_map(|selector| Anchor::parse(selector))
                    .collect::<Vec<_>>();
                Some((entry.at, anchors))
            })
            .collect();
        let blocks = history
            .iter()
            .filter(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .map(|entry| Block {
                at: entry.at,
                event: entry.event.clone(),
                cause: classify_block(entry, settlements),
            })
            .collect();
        let mut backlog_changes: Vec<_> = history
            .iter()
            .filter_map(|entry| Some((entry.at, entry.to_status? == TaskStatus::Backlog)))
            .collect();
        // Preserve event order at equal timestamps. A repeated status is not a re-entry.
        backlog_changes.sort_by_key(|&(at, _)| at);
        backlog_changes.dedup_by_key(|(_, eligible)| *eligible);
        let receipt = landed::receipt(&history);
        let pilot = receipt
            .is_some()
            .then(|| {
                inputs(runtime, id).unwrap_or_else(|error| {
                    tracing::warn!(task_id = %id, %error, "codebase analytics: task comments unreadable");
                    complete = false;
                    None
                })
            })
            .flatten();
        let facts = Self {
            entered_done: entered(&history, TaskStatus::Done),
            entered_rejected: entered(&history, TaskStatus::Rejected),
            widenings,
            marks_run: history.iter().any(entry_marks_run),
            blocks,
            backlog_changes,
            receipt,
            pilot,
            landed_paths: None,
        };
        (facts, complete)
    }
}
