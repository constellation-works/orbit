//! The model ranking's view of the implementer scorecard: one record per
//! implemented task of each crew-and-model row, carrying the scorecard's own
//! attributed counts and same-mix expectations for that task, so the ranking
//! pools, resamples and compares them without recomputing either.

use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};

use super::performance::{TERMS, counted, evaluate_implementers, key, tier};
use crate::app::agent::fact::ExecutionMode;
use crate::app::agent::score::PeerResample;
use crate::app::agent::{AgentFacts, ExecutionScope, WindowBounds};

/// One implemented task of one model-and-effort row.
pub(in crate::app::agent) struct LedgerTask {
    /// The crews whose counted attempts on this task fall in the row,
    /// sorted. A task two crews both worked names both.
    pub(in crate::app::agent) crews: Vec<String>,
    /// The pilot's tier, or `unassessed`.
    pub(in crate::app::agent) tier: &'static str,
    /// The row's earliest counted attempt start on the task.
    pub(in crate::app::agent) start: DateTime<Utc>,
    /// Whether a review of the row's candidate settled.
    pub(in crate::app::agent) reviewed: bool,
    /// The scorecard's attributed count per term on this task.
    pub(in crate::app::agent) actual: BTreeMap<&'static str, f64>,
    /// The scorecard's expected count per term for this task.
    pub(in crate::app::agent) expected: BTreeMap<&'static str, f64>,
    /// The task's bucket in its row's [`LedgerRow::peer_resample`].
    pub(in crate::app::agent) escape_bucket: usize,
    /// Recorded cost of the row's runs on the task; `None` when the task is
    /// not managed or any counted attempt has no priced run.
    pub(in crate::app::agent) cost: Option<f64>,
    /// Landed diff size (lines added plus deleted) when the scan recorded one.
    pub(in crate::app::agent) lines: Option<u64>,
}

/// One model-and-recorded-effort row of the implementer scorecard and its
/// tasks; each task carries the crews that contributed it.
pub(in crate::app::agent) struct LedgerRow {
    pub(in crate::app::agent) model: String,
    pub(in crate::app::agent) tasks: Vec<LedgerTask>,
    /// The other rows' pools behind this row's escaped-regression
    /// expectations. Its peers are every other ledger row, in ledger order.
    pub(in crate::app::agent) peer_resample: Option<PeerResample>,
}

/// Every implementer row of the window with its tasks, in scorecard order.
pub(in crate::app::agent) fn implementer_ledger(
    facts: &AgentFacts,
    window: WindowBounds,
    execution: ExecutionScope,
) -> Vec<LedgerRow> {
    let evaluated = evaluate_implementers(facts, window, execution);
    evaluated
        .rows
        .into_iter()
        .zip(&evaluated.tasks)
        .map(|(row, tasks)| {
            let row_key = (row.model.clone(), row.effort.clone());
            let tasks = tasks
                .iter()
                .map(|expectation| {
                    let task = expectation.task;
                    let actual = TERMS
                        .iter()
                        .map(|term| {
                            let count = row
                                .tallies
                                .get(term.key)
                                .into_iter()
                                .flat_map(|tally| tally.task_counts())
                                .filter(|(counted_task, _)| counted_task.id == task.id)
                                .map(|(_, count)| count)
                                .sum();
                            (term.key, count)
                        })
                        .collect();
                    let attempts: Vec<_> = task
                        .attempts
                        .iter()
                        .filter(|attempt| {
                            counted(attempt, window) && key(facts, task, attempt) == row_key
                        })
                        .collect();
                    let start = attempts
                        .iter()
                        .map(|attempt| attempt.start)
                        .min()
                        .unwrap_or(task.created_at);
                    let cost = if task.execution == ExecutionMode::Managed {
                        let runs: Option<BTreeSet<&str>> = attempts
                            .iter()
                            .map(|attempt| attempt.runner.accounting_run_id())
                            .collect();
                        runs.filter(|runs| !runs.is_empty()).and_then(|runs| {
                            runs.into_iter().try_fold(0.0, |total, id| {
                                facts
                                    .run_costs
                                    .get(id)
                                    .copied()
                                    .flatten()
                                    .map(|cost| total + cost)
                            })
                        })
                    } else {
                        None
                    };
                    LedgerTask {
                        crews: attempts
                            .iter()
                            .filter_map(|attempt| attempt.runner.crew.clone())
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect(),
                        tier: tier(task),
                        start,
                        reviewed: expectation.reviewed,
                        actual,
                        expected: expectation.expected.clone(),
                        escape_bucket: expectation.escape_bucket,
                        cost,
                        lines: facts.landed_lines.get(&task.id).copied(),
                    }
                })
                .collect();
            LedgerRow {
                model: row.model,
                tasks,
                peer_resample: row.peer_resample,
            }
        })
        .collect()
}
