//! Expected change size: the size-adjusted expectation the scored
//! escaped-regression term compares with, and the display-only diff
//! economy. Expected size comes from the fleet's task cell, never an
//! individual row's own diff.

use serde_json::Value;
use std::collections::BTreeMap;

use super::performance::{ESCAPED_REGRESSIONS, Key, MIN_TIER_TASKS, configured_type, tier};
use crate::app::agent::fact::TaskFacts;
use crate::app::agent::score::{EscapeSupport, RowInput, Stat, number};
use crate::app::agent::{AgentFacts, WindowBounds};
use crate::unit::statistics;

/// Peer row-task observations a `(tier, size)` bucket needs before its escape
/// rate is used alone. A thinner bucket borrows the rest from a broader pool.
const ESCAPE_MIN_PEERS: usize = MIN_TIER_TASKS;

/// Row-task observations and their severity-weighted escapes.
type Pool = (usize, f64);

/// The escape rate expected from pools of other rows' observations, given
/// broadest first, each contained in the one before: all tiers, the task's
/// tier, its `(tier, size)` bucket. A pool below [`ESCAPE_MIN_PEERS`] fills
/// the shortfall at the broader rate, so the result is continuous at the
/// floor. A pool as large as the one before is the same evidence and is not
/// borrowed from twice. Without any peers the rate is zero.
fn peer_rate([all, tier, bucket]: [Pool; 3]) -> f64 {
    let (mut broader, mut rate) = match all {
        (0, _) => (0, 0.0),
        (units, count) => (units, count / units as f64),
    };
    for (units, count) in [tier, bucket] {
        if units == broader {
            continue;
        }
        rate = if units >= ESCAPE_MIN_PEERS {
            count / units as f64
        } else {
            (count + (ESCAPE_MIN_PEERS - units) as f64 * rate) / ESCAPE_MIN_PEERS as f64
        };
        broader = units;
    }
    rate
}

/// Append diff economy after all rows' tallies exist, so the fleet and the
/// rows count the same row-task observations, and return each row's
/// expected escaped regressions per task, in row and then task order (the
/// order of `work`). A row's expectation is the sum of its tasks'. Medians
/// count unique landed tasks.
pub(super) fn append_diff_context(
    facts: &AgentFacts,
    window: WindowBounds,
    work: &BTreeMap<Key, Vec<&TaskFacts>>,
    rows: &mut [RowInput<'_>],
) -> Vec<Vec<f64>> {
    let cell = |task: &TaskFacts| {
        (
            tier(task),
            configured_type(task, window, &facts.performance_types),
        )
    };
    let mut landed = BTreeMap::new();
    for row in rows.iter() {
        if let Some(tally) = row.tallies.get("weighted_landed") {
            for (task, _) in tally.task_counts() {
                landed.insert(task.id.as_str(), task);
            }
        }
    }
    let mut sizes: BTreeMap<_, Vec<f64>> = BTreeMap::new();
    for task in landed.values() {
        if let Some(&lines) = facts.landed_lines.get(&task.id) {
            sizes.entry(cell(task)).or_default().push(lines as f64);
        }
    }
    let medians: BTreeMap<_, _> = sizes
        .into_iter()
        .filter_map(|(key, mut values)| statistics::median(&mut values).map(|median| (key, median)))
        .collect();
    // Size medians include the fleet; regression rates exclude the entire row.
    let bucket = |task: &TaskFacts| {
        (
            tier(task),
            medians
                .get(&cell(task))
                .map(|size| size.max(1.0).log2().floor() as u32),
        )
    };
    let mut fleet: BTreeMap<_, (usize, f64)> = BTreeMap::new();
    let mut by_row = Vec::new();
    for (row, tasks) in rows.iter().zip(work.values()) {
        let mut own: BTreeMap<_, (usize, f64)> = BTreeMap::new();
        for task in tasks {
            own.entry(bucket(task)).or_default().0 += 1;
        }
        if let Some(tally) = row.tallies.get(ESCAPED_REGRESSIONS) {
            for (task, count) in tally.task_counts() {
                own.entry(bucket(task)).or_default().1 += count;
            }
        }
        for (&key, &(units, count)) in &own {
            let total = fleet.entry(key).or_default();
            total.0 += units;
            total.1 += count;
        }
        by_row.push(own);
    }
    let mut expected_regressions = Vec::with_capacity(rows.len());
    for ((row, tasks), own) in rows.iter_mut().zip(work.values()).zip(&by_row) {
        // Every pool leaves the whole row out: a row never sets its own
        // expectation.
        let peers: BTreeMap<_, Pool> = fleet
            .iter()
            .map(|(key, total)| {
                let own = own.get(key).copied().unwrap_or_default();
                (*key, (total.0 - own.0, total.1 - own.1))
            })
            .collect();
        let pooled = |tier: Option<&str>| {
            peers
                .iter()
                .filter(|(key, _)| tier.is_none_or(|tier| key.0 == tier))
                .fold((0, 0.0), |sum: Pool, (_, peer)| {
                    (sum.0 + peer.0, sum.1 + peer.1)
                })
        };
        let all = pooled(None);
        let mut support = EscapeSupport {
            peer_tasks: 0,
            min_peer_tasks: ESCAPE_MIN_PEERS,
            thin_tasks: 0,
            adjusted: false,
            fallback: false,
        };
        let mut rates = BTreeMap::new();
        let expected: Vec<f64> = tasks
            .iter()
            .map(|task| {
                let key = bucket(task);
                let direct = peers[&key];
                if direct.0 < ESCAPE_MIN_PEERS {
                    support.thin_tasks += 1;
                    support.adjusted |= all.0 > direct.0;
                }
                support.fallback |= direct.0 == 0;
                *rates.entry(key).or_insert_with(|| {
                    support.peer_tasks += direct.0;
                    peer_rate([all, pooled(Some(key.0)), direct])
                })
            })
            .collect();
        expected_regressions.push(expected);
        row.escaped_regressions_support = Some(support);
        let mut ratios = Vec::new();
        if let Some(tally) = row.tallies.get("weighted_landed") {
            for (task, _) in tally.task_counts() {
                if let Some(&lines) = facts.landed_lines.get(&task.id)
                    && let Some(&reference) = medians.get(&cell(task))
                    && reference > 0.0
                {
                    ratios.push(lines as f64 / reference);
                }
            }
        }
        row.stats.push(Stat {
            key: "diff_economy",
            label: "Diff economy (× fleet median)",
            value: statistics::median(&mut ratios)
                .map(number)
                .unwrap_or(Value::Null),
        });
    }
    expected_regressions
}
