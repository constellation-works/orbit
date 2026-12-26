//! Scorecard header, row assembly, and formatting helpers for pilots.

use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use super::grade::{
    Graded, PlacedTier, Score, assessed_in_window, chance_agreement, place_observed_tiers, ratio,
};
use super::{TERMS, TIERS};
use crate::app::agent::CREW_UNKNOWN;
use crate::app::agent::effort::ModelEffortKey;
use crate::app::agent::fact::TaskFacts;
use crate::app::agent::role::pilot_warnings::{self, CONFIRMED, DISMISSED, MISSED, WarningRow};
use crate::app::agent::score::{
    Denominator, Occurrence, RowInput, Stat, Tally, number, sample_units,
};
use crate::app::agent::{AgentFacts, ExecutionScope, ReviewScope, WindowBounds};
use crate::app::codebase::Contest;
use crate::unit::statistics;

/// Why a row's tier calibration is withheld.
const NOT_IDENTIFIABLE: &str = concat!(
    "Tier skill is not identifiable: no implementing model carries two or more assessed tiers ",
    "and two or more observed tiers, with one tier in both, among this row's placed tasks.",
);

type Key = ModelEffortKey;

/// The pilots header: warning metadata plus the observed-tier basis and
/// the raw-cost-ranking model association.
pub(super) fn header(facts: &AgentFacts, window: WindowBounds) -> Map<String, Value> {
    let mut header = pilot_warnings::header(facts, window);
    let assessed = assessed_in_window(facts, window);
    let placed = place_observed_tiers(facts, &assessed);
    header.insert("observed_tier".to_string(), placed.metadata());
    header
}

/// One row per pilot crew and model over the assessments written in the
/// window.
pub(super) fn rows(
    facts: &AgentFacts,
    window: WindowBounds,
    min_support: usize,
    _execution: ExecutionScope,
    _reviews: ReviewScope,
) -> Vec<RowInput<'_>> {
    let assessed = assessed_in_window(facts, window);
    let tiers = place_observed_tiers(facts, &assessed).tiers;
    let present: Vec<usize> = (0..TIERS.len())
        .filter(|tier| {
            tiers
                .values()
                .any(|placed| placed.assessed == *tier || placed.observed == *tier)
        })
        .collect();
    let mut work: BTreeMap<Key, Vec<(&Graded, &TaskFacts)>> = BTreeMap::new();
    for (graded, task) in assessed {
        work.entry(graded.key(facts))
            .or_default()
            .push((graded, task));
    }
    let mut warnings = pilot_warnings::rows(facts, window);
    for key in warnings.keys() {
        work.entry(key.clone()).or_default();
    }
    work.into_iter()
        .map(|(row, assessed)| {
            let warnings = warnings.remove(&row).unwrap_or_default();
            row_input(
                facts,
                row,
                &assessed,
                &tiers,
                &present,
                warnings,
                min_support,
            )
        })
        .collect()
}

fn row_input<'a>(
    facts: &AgentFacts,
    row: Key,
    assessed: &[(&'a Graded, &'a TaskFacts)],
    tiers: &BTreeMap<&str, PlacedTier<'_>>,
    present: &[usize],
    warnings: WarningRow<'a>,
    min_support: usize,
) -> RowInput<'a> {
    let mut denominators = warnings.denominators();
    let warning_stats = warnings.stats();
    let settled_units = warnings.settled_units.clone();
    let mut tallies: BTreeMap<&'static str, Tally<'a>> = warnings.tallies;
    let mut pilot = Score::default();
    let mut author = Score::default();
    let mut matrix = vec![vec![0usize; TIERS.len()]; TIERS.len()];
    let mut runs: BTreeMap<String, Option<f64>> = BTreeMap::new();
    let mut runs_without_model = 0;
    let mut placed_tasks: Vec<(&Graded, &TaskFacts, &PlacedTier<'_>)> = Vec::new();
    for &(graded, task) in assessed {
        pilot.add(&graded.pilot);
        author.add(&graded.author);
        if let Some(run) = &graded.run {
            runs.insert(run.run_id.clone(), run.seconds);
        }
        runs_without_model +=
            usize::from(graded.run.as_ref().is_none_or(|run| run.model.is_none()));
        let lift = graded.lift();
        if lift != 0.0 {
            let mut detail = format!(
                "pilot F1 {} against the filer's {}",
                percent(graded.pilot.f1()),
                percent(graded.author.f1())
            );
            if !graded.missed.is_empty() {
                detail.push_str(&format!("; missed {}", graded.missed.join(", ")));
            }
            if !graded.unused.is_empty() {
                detail.push_str(&format!("; unused {}", graded.unused.join(", ")));
            }
            tallies.entry("f1_lift").or_default().add(
                task,
                &task.id,
                lift,
                Some(Occurrence {
                    at: graded.at,
                    detail,
                    run_id: graded.run_id(),
                }),
            );
        }
        if let Some(tier) = tiers.get(graded.task_id.as_str()) {
            matrix[tier.assessed][tier.observed] += 1;
            placed_tasks.push((graded, task, tier));
        }
        for (path, contest) in &graded.costly {
            tallies.entry("costly_misses").or_default().add(
                task,
                &task.id,
                1.0,
                Some(Occurrence {
                    at: contest.at,
                    detail: costly_detail(path, contest),
                    run_id: graded.run_id(),
                }),
            );
        }
    }
    let agreement = chance_agreement(
        &placed_tasks
            .iter()
            .map(|(_, _, tier)| *tier)
            .collect::<Vec<_>>(),
    );
    for (&index, &part) in agreement.tasks.iter().filter(|(_, part)| **part != 0.0) {
        let (graded, task, tier) = placed_tasks[index];
        tallies.entry("tier_calibration").or_default().add(
            task,
            &task.id,
            part,
            Some(Occurrence {
                at: graded.at,
                detail: format!(
                    "assessed {}, observed {}, against chance on {}",
                    TIERS[tier.assessed].as_str(),
                    TIERS[tier.observed].as_str(),
                    tier.model
                ),
                run_id: graded.run_id(),
            }),
        );
    }
    if let Some(tally) = tallies.get_mut("tier_calibration") {
        tally.set_count(agreement.excess);
    }
    let units = assessed.len();
    // Unpriced when an assessment has no run or a run has no recorded cost.
    let cost = if runs.is_empty() || assessed.iter().any(|(graded, _)| graded.run.is_none()) {
        None
    } else {
        runs.keys().try_fold(0.0, |total, id| {
            facts
                .pilot_run_costs
                .get(id)
                .copied()
                .flatten()
                .map(|cost| total + cost)
        })
    };
    let mut durations: Vec<f64> = runs.values().filter_map(|seconds| *seconds).collect();
    let median = statistics::median(&mut durations);
    let selectors: usize = assessed
        .iter()
        .map(|(graded, _)| graded.pilot.declared)
        .sum();
    let placed = placed_tasks.len();
    let withheld = (placed > 0 && !agreement.identifiable).then_some(NOT_IDENTIFIABLE);
    denominators.insert(
        "tier_calibration",
        Denominator {
            units: placed,
            min_support,
            withheld,
        },
    );
    let unjudged = units == 0
        && !denominators.values().any(|denominator| {
            denominator.units > 0 && denominator.units >= denominator.min_support
        });
    let mut on_tier = 0;
    let mut too_easy = 0;
    let mut too_hard = 0;
    let mut within_one = 0;
    for (assessed_tier, counts) in matrix.iter().enumerate() {
        for (observed_tier, count) in counts.iter().enumerate() {
            match assessed_tier.cmp(&observed_tier) {
                Ordering::Equal => on_tier += count,
                Ordering::Less => too_easy += count,
                Ordering::Greater => too_hard += count,
            }
            if assessed_tier.abs_diff(observed_tier) <= 1 {
                within_one += count;
            }
        }
    }
    let percent_of_placed = |count: f64| {
        if placed == 0 {
            Value::Null
        } else {
            number(count * 100.0 / placed as f64)
        }
    };
    let tier_matrix = json!({
        "tiers": present.iter().map(|tier| TIERS[*tier].as_str()).collect::<Vec<_>>(),
        "rows": present.iter().map(|assessed_tier| {
            let observed: Vec<_> = present
                .iter()
                .map(|observed_tier| matrix[*assessed_tier][*observed_tier])
                .collect();
            json!({
                "assessed": TIERS[*assessed_tier].as_str(),
                "observed": observed,
            })
        }).collect::<Vec<_>>(),
        "placed": placed,
        "not_placed": units - placed,
        "on_tier": on_tier,
        "too_easy": too_easy,
        "too_hard": too_hard,
        "on_tier_percent": percent_of_placed(on_tier as f64),
        "chance_percent": percent_of_placed(on_tier as f64 - agreement.excess),
        "withheld": withheld,
    });
    let mut crews: BTreeSet<String> = assessed
        .iter()
        .filter_map(|(graded, _)| graded.crew().map(str::to_string))
        .collect();
    crews.extend(warnings.crews.iter().cloned());
    let crews: Vec<String> = crews.into_iter().collect();
    let assessed_ids: BTreeSet<&str> = assessed.iter().map(|(_, task)| task.id.as_str()).collect();
    // Warnings settle independently of the assessed cohort: tasks that are
    // older, unlanded or assessed under another row still feed the warning
    // terms and their denominator, so they stay in the interval's evidence.
    let mut exposure_units = sample_units(
        settled_units
            .keys()
            .filter(|id| !assessed_ids.contains(id.as_str()))
            .cloned(),
        TERMS,
        &tallies,
    );
    let mut sample_units = sample_units(
        assessed.iter().map(|(_, task)| task.id.clone()),
        TERMS,
        &tallies,
    );
    for unit in &mut sample_units {
        if tiers.contains_key(unit.id.as_str()) {
            unit.denominator_terms.insert("tier_calibration", 1);
        }
    }
    for unit in sample_units.iter_mut().chain(&mut exposure_units) {
        if let Some(&settled) = settled_units.get(&unit.id) {
            unit.denominator_terms.extend(
                [CONFIRMED, DISMISSED, MISSED]
                    .into_iter()
                    .map(|term| (term, settled)),
            );
        }
    }
    RowInput {
        crew: crews
            .first()
            .cloned()
            .unwrap_or_else(|| CREW_UNKNOWN.to_string()),
        crews,
        model: row.0,
        effort: row.1,
        units,
        effort_sources: assessed
            .iter()
            .fold(BTreeMap::new(), |mut sources, (graded, _)| {
                *sources
                    .entry(graded.key_with_source(facts).1.as_str())
                    .or_default() += 1;
                sources
            }),
        runs_without_model,
        provisional: None,
        tallies,
        stats: [
            stat(
                "lock_wait_hours",
                "Lock-wait hours on unused selectors",
                number(
                    assessed
                        .iter()
                        .map(|(graded, _)| graded.wait_ms as f64)
                        .sum::<f64>()
                        / 3_600_000.0,
                ),
            ),
            stat(
                "recall_percent",
                "Recall (%)",
                number(pilot.recall() * 100.0),
            ),
            stat(
                "precision_percent",
                "Precision (%)",
                number(pilot.precision() * 100.0),
            ),
            stat("f1_percent", "F1 (%)", number(pilot.f1() * 100.0)),
            stat(
                "filer_f1_percent",
                "Filer's F1 (%)",
                number(author.f1() * 100.0),
            ),
            stat(
                "missed_files",
                "Landed files no pilot selector covered",
                json!(pilot.landed - pilot.covered),
            ),
            stat(
                "unused_selectors",
                "Pilot selectors that covered no landed file",
                json!(pilot.declared - pilot.useful),
            ),
            stat(
                "selectors_per_task",
                "Selectors per task",
                number(ratio(selectors, units)),
            ),
            stat(
                "within_one_tier_percent",
                "Assessed within one tier (%)",
                if placed == 0 {
                    Value::Null
                } else {
                    number(within_one as f64 * 100.0 / placed as f64)
                },
            ),
            stat(
                "cost_per_assessment",
                "Cost per assessment (USD)",
                cost.map(|cost| json!(cost / units as f64))
                    .unwrap_or(Value::Null),
            ),
            stat(
                "median_run_seconds",
                "Median pilot run (seconds)",
                median.map(number).unwrap_or(Value::Null),
            ),
            stat("tier_matrix", "Assessed against observed tier", tier_matrix),
        ]
        .into_iter()
        .chain(warning_stats)
        .collect(),
        escaped_regressions_support: None,
        expected: None,
        denominators,
        sample_units,
        exposure_units,
        peer_resample: None,
        reviewed_units: None,
        unjudged,
    }
}

fn percent(fraction: f64) -> String {
    format!("{}%", (fraction * 1000.0).round() / 10.0)
}

fn costly_detail(path: &str, contest: &Contest) -> String {
    format!("{path}: uncovered, then a {}", contest.kind)
}

/// The detail of a costly-miss charge.
pub(in crate::app::agent) fn costly_charge_detail(path: &str, contest: &Contest) -> String {
    costly_detail(path, contest)
}

fn stat(key: &'static str, label: &'static str, value: Value) -> Stat {
    Stat { key, label, value }
}
