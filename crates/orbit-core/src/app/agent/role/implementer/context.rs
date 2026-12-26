//! Expected change size: the size-adjusted expectation the scored
//! escaped-regression term compares with, and the display-only diff
//! economy. Expected size comes from the fleet's task cell, never an
//! individual row's own diff.

use serde_json::Value;
use std::collections::BTreeMap;

use super::performance::{ESCAPED_REGRESSIONS, Key, MIN_TIER_TASKS, configured_type, tier};
use crate::app::agent::fact::TaskFacts;
use crate::app::agent::score::{
    EscapePool, EscapeSupport, PeerResample, PeerRowCounts, RowInput, Stat, escape_peer_rate,
    number,
};
use crate::app::agent::{AgentFacts, WindowBounds};
use crate::unit::statistics;

/// Peer row-task observations a `(tier, size)` bucket needs before its escape
/// rate is used alone. A thinner bucket borrows the rest from a broader pool.
const ESCAPE_MIN_PEERS: usize = MIN_TIER_TASKS;

/// One task's expected escaped regressions and its row-local bucket index
/// into [`PeerResample::bucket_tiers`].
pub(super) struct TaskEscape {
    pub(super) expected: f64,
    pub(super) bucket: usize,
}

/// Append diff economy and peer-resampling context after all rows' tallies
/// exist, so the fleet and the rows count the same row-task observations, and
/// return each row's expected escaped regressions and local bucket index per
/// task, in row and then task order (the order of `work`). A row's
/// expectation is the sum of its tasks'. Medians count unique landed tasks.
pub(super) fn append_diff_context(
    facts: &AgentFacts,
    window: WindowBounds,
    work: &BTreeMap<Key, Vec<&TaskFacts>>,
    rows: &mut [RowInput<'_>],
) -> Vec<Vec<TaskEscape>> {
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
    let mut fleet: BTreeMap<_, EscapePool> = BTreeMap::new();
    let mut by_row = Vec::new();
    for (row, tasks) in rows.iter().zip(work.values()) {
        let mut own: BTreeMap<_, EscapePool> = BTreeMap::new();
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
    // Global dense indices for all buckets and tiers present in the window,
    // so building each row's compact peer-resampling table uses flat indexing.
    let global_buckets: BTreeMap<_, usize> = fleet
        .keys()
        .enumerate()
        .map(|(index, &key)| (key, index))
        .collect();
    let mut global_tiers: BTreeMap<&'static str, usize> = BTreeMap::new();
    for &(tier_name, _) in fleet.keys() {
        let next = global_tiers.len();
        global_tiers.entry(tier_name).or_insert(next);
    }
    let row_all: Vec<EscapePool> = by_row
        .iter()
        .map(|own| {
            own.values()
                .fold((0, 0.0), |sum, &(u, c)| (sum.0 + u, sum.1 + c))
        })
        .collect();
    let row_tiers: Vec<Vec<(usize, usize, f64)>> = by_row
        .iter()
        .map(|own| {
            let mut per_tier: BTreeMap<usize, EscapePool> = BTreeMap::new();
            for (&(tier_name, _), &(units, count)) in own {
                let entry = per_tier.entry(global_tiers[tier_name]).or_default();
                entry.0 += units;
                entry.1 += count;
            }
            per_tier
                .into_iter()
                .map(|(tier_idx, (units, count))| (tier_idx, units, count))
                .collect()
        })
        .collect();
    let row_buckets: Vec<Vec<(usize, usize, f64)>> = by_row
        .iter()
        .map(|own| {
            own.iter()
                .map(|(&key, &(units, count))| (global_buckets[&key], units, count))
                .collect()
        })
        .collect();
    let rows_len = rows.len();
    let mut expected_regressions = Vec::with_capacity(rows_len);
    let mut local_tier_of_global = vec![None; global_tiers.len()];
    let mut local_bucket_of_global = vec![None; global_buckets.len()];
    for (row_idx, ((row, tasks), own)) in
        rows.iter_mut().zip(work.values()).zip(&by_row).enumerate()
    {
        // Every pool leaves the whole row out: a row never sets its own
        // expectation.
        let peers: BTreeMap<_, EscapePool> = fleet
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
                .fold((0, 0.0), |sum: EscapePool, (_, peer)| {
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
        for task in tasks {
            let key = bucket(task);
            let direct = peers[&key];
            if direct.0 < ESCAPE_MIN_PEERS {
                support.thin_tasks += 1;
                support.adjusted |= all.0 > direct.0;
            }
            support.fallback |= direct.0 == 0;
            rates.entry(key).or_insert_with(|| {
                support.peer_tasks += direct.0;
                escape_peer_rate([all, pooled(Some(key.0)), direct], ESCAPE_MIN_PEERS)
            });
        }
        local_tier_of_global.fill(None);
        local_bucket_of_global.fill(None);
        let mut tier_count = 0usize;
        let mut bucket_tiers = Vec::with_capacity(rates.len());
        let mut local_bucket_id = BTreeMap::new();
        for &key in rates.keys() {
            let gt = global_tiers[key.0];
            let lt = match local_tier_of_global[gt] {
                Some(lt) => lt,
                None => {
                    let lt = tier_count;
                    tier_count += 1;
                    local_tier_of_global[gt] = Some(lt);
                    lt
                }
            };
            let lb = bucket_tiers.len();
            bucket_tiers.push(lt);
            local_bucket_of_global[global_buckets[&key]] = Some(lb);
            local_bucket_id.insert(key, lb);
        }
        let expected: Vec<TaskEscape> = tasks
            .iter()
            .map(|task| {
                let key = bucket(task);
                TaskEscape {
                    expected: rates[&key],
                    bucket: local_bucket_id[&key],
                }
            })
            .collect();
        expected_regressions.push(expected);
        let mut peer_rows = Vec::with_capacity(rows_len.saturating_sub(1));
        let mut tier_entries = Vec::new();
        let mut bucket_entries = Vec::new();
        for peer_idx in 0..rows_len {
            if peer_idx == row_idx {
                continue;
            }
            let tier_start = tier_entries.len();
            for &(gt, units, escapes) in &row_tiers[peer_idx] {
                if let Some(lt) = local_tier_of_global[gt] {
                    tier_entries.push((lt, units, escapes));
                }
            }
            let tier_end = tier_entries.len();
            let bucket_start = bucket_entries.len();
            for &(gb, units, escapes) in &row_buckets[peer_idx] {
                if let Some(lb) = local_bucket_of_global[gb] {
                    bucket_entries.push((lb, units, escapes));
                }
            }
            let bucket_end = bucket_entries.len();
            peer_rows.push(PeerRowCounts {
                all: row_all[peer_idx],
                tiers: tier_start..tier_end,
                buckets: bucket_start..bucket_end,
            });
        }
        row.peer_resample = Some(PeerResample {
            term_key: ESCAPED_REGRESSIONS,
            min_peer_tasks: ESCAPE_MIN_PEERS,
            tier_count,
            bucket_tiers,
            peers: peer_rows,
            tier_entries,
            bucket_entries,
        });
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
