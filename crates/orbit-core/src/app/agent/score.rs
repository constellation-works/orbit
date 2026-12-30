//! The one score every role uses. A role supplies its unit of work, its
//! terms and their weights, and one [`RowInput`] per crew and model; this
//! module turns each term's count into a rate per 100 units (or per 100 of
//! the term's own [`Denominator`]), sums the weighted rates into the raw
//! score (or 100 plus weighted deviations when the role supplies
//! expectations), pulls each row above the fleet average down toward it in
//! proportion to how little work backs it, and ranks the rows that meet the
//! minimum support. A row none of whose units is judged yet has no score
//! and no rank, and stays out of the fleet average.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::BTreeMap;

use super::AgentRole;
use super::fact::TaskFacts;
use crate::unit::statistics::{SplitMix64, percentile};

/// Units of fleet-average evidence a row's score is blended with:
/// `score = min(raw, (units × raw + K × fleet_average) ÷ (units + K))`.
/// Blending only ever lowers a score: a row above the average is pulled down
/// toward it, and one below keeps its raw score, so a small row cannot rise
/// on the fleet's evidence or outrank a larger row with the same raw score.
pub(super) const SMOOTHING: f64 = 30.0;

/// Reviewed deliveries an implementer row, by-type cell or ranked model needs
/// before its review terms score. Below it the terms are provisional: rated
/// and shown, but left out of the raw score (or, on the model ranking, the
/// review-outcome measure is unmeasured and leaves the weight denominator).
/// Zero reviewed deliveries stays unmeasured. Matches [`SMOOTHING`]; one named
/// value for every surface, returned as `review_min_support`.
pub(super) const REVIEW_MIN_SUPPORT: usize = 30;

/// Resamples per ranked row's interval, and the seed every row's resample
/// starts from, so the same facts give the same interval on every request.
const INTERVAL_DRAWS: usize = 1000;

const INTERVAL_SEED: u64 = 0x7363_6f72_6563_6976;

/// One weighted term of a role's score.
pub(super) struct Term {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    /// Positive weights are credit; negative weights are problems.
    pub(super) weight: f64,
    pub(super) definition: &'static str,
    /// `credit` or `problem`.
    pub(super) group: &'static str,
}

/// One record behind a task's count.
pub(super) struct Occurrence {
    pub(super) at: DateTime<Utc>,
    pub(super) detail: String,
    pub(super) run_id: Option<String>,
}

/// A task's part of one term's count and the records behind it.
pub(super) struct TaskTally<'a> {
    task: &'a TaskFacts,
    count: f64,
    occurrences: Vec<Occurrence>,
}

/// One term's count on a row and the tasks behind it.
#[derive(Default)]
pub(super) struct Tally<'a> {
    count: f64,
    tasks: BTreeMap<&'a str, TaskTally<'a>>,
    units: BTreeMap<String, f64>,
}

impl<'a> Tally<'a> {
    /// The term's total count on the row or cell.
    pub(super) fn count(&self) -> f64 {
        self.count
    }

    /// Actual counts by task, for tier reference rates without rescanning.
    pub(super) fn task_counts(&self) -> impl Iterator<Item = (&TaskFacts, f64)> {
        self.tasks.values().map(|tally| (tally.task, tally.count))
    }

    /// The term's count on each scored row unit, for score resampling.
    pub(super) fn unit_counts(&self) -> impl Iterator<Item = (&str, f64)> {
        self.units
            .iter()
            .map(|(unit, count)| (unit.as_str(), *count))
    }

    /// Replace the summed count with its exact total. Signed fractional
    /// parts that cancel would otherwise leave rounding noise as a count.
    pub(super) fn set_count(&mut self, count: f64) {
        self.count = count;
    }

    pub(super) fn add(
        &mut self,
        task: &'a TaskFacts,
        unit: &str,
        count: f64,
        occurrence: Option<Occurrence>,
    ) {
        self.count += count;
        *self.units.entry(unit.to_string()).or_default() += count;
        let entry = self
            .tasks
            .entry(task.id.as_str())
            .or_insert_with(|| TaskTally {
                task,
                count: 0.0,
                occurrences: Vec::new(),
            });
        entry.count += count;
        entry.occurrences.extend(occurrence);
    }
}

/// Context shown beside a row and never scored.
pub(super) struct Stat {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) value: Value,
}

/// Row-task observations and their severity-weighted escapes.
pub(super) type EscapePool = (usize, f64);

/// One peer row's escape observations across all tiers, this row's tiers, and
/// this row's `(tier, size)` buckets, stored as ranges into flat buffers on
/// [`PeerResample`] so resampling does no per-draw allocation.
pub(super) struct PeerRowCounts {
    pub(super) all: EscapePool,
    pub(super) tiers: std::ops::Range<usize>,
    pub(super) buckets: std::ops::Range<usize>,
}

/// Whole-row peer pools used to recompute one term's expected counts in each
/// bootstrap draw (implementer escaped regressions).
pub(super) struct PeerResample {
    pub(super) term_key: &'static str,
    pub(super) min_peer_tasks: usize,
    /// Number of distinct tiers among this row's tasks.
    pub(super) tier_count: usize,
    /// For each bucket index used by this row's tasks, its tier index in
    /// `0..tier_count`.
    pub(super) bucket_tiers: Vec<usize>,
    /// One entry per peer row (every other row in the window), in
    /// deterministic row order.
    pub(super) peers: Vec<PeerRowCounts>,
    /// Flat `(tier_index, units, escapes)` entries indexed by `PeerRowCounts::tiers`.
    pub(super) tier_entries: Vec<(usize, usize, f64)>,
    /// Flat `(bucket_index, units, escapes)` entries indexed by `PeerRowCounts::buckets`.
    pub(super) bucket_entries: Vec<(usize, usize, f64)>,
}

/// The pools of one draw of whole peer rows, reused across draws so that
/// resampling does no per-draw allocation.
pub(super) struct PeerDraw {
    counts: Vec<u32>,
    all: EscapePool,
    tiers: Vec<EscapePool>,
    buckets: Vec<EscapePool>,
}

impl PeerDraw {
    pub(super) fn new(peers: &PeerResample) -> Self {
        Self {
            counts: vec![0; peers.peers.len()],
            all: (0, 0.0),
            tiers: vec![(0, 0.0); peers.tier_count],
            buckets: vec![(0, 0.0); peers.bucket_tiers.len()],
        }
    }

    /// The expected escapes of one task in `bucket` under the drawn peers.
    pub(super) fn rate(&self, peers: &PeerResample, bucket: usize) -> f64 {
        let tier = peers.bucket_tiers[bucket];
        escape_peer_rate(
            [self.all, self.tiers[tier], self.buckets[bucket]],
            peers.min_peer_tasks,
        )
    }

    /// Draw as many whole rows as there are peers, with replacement, and
    /// pool their observations. `pick` returns one peer's index.
    pub(super) fn draw(&mut self, peers: &PeerResample, mut pick: impl FnMut() -> usize) {
        self.counts.fill(0);
        self.all = (0, 0.0);
        self.tiers.fill((0, 0.0));
        self.buckets.fill((0, 0.0));
        for _ in 0..peers.peers.len() {
            self.counts[pick()] += 1;
        }
        for (peer, &count) in peers.peers.iter().zip(&self.counts) {
            if count == 0 {
                continue;
            }
            let mult = count as usize;
            let mult_f = f64::from(count);
            self.all.0 += peer.all.0 * mult;
            self.all.1 += peer.all.1 * mult_f;
            for &(tier, units, escapes) in &peers.tier_entries[peer.tiers.clone()] {
                self.tiers[tier].0 += units * mult;
                self.tiers[tier].1 += escapes * mult_f;
            }
            for &(bucket, units, escapes) in &peers.bucket_entries[peer.buckets.clone()] {
                self.buckets[bucket].0 += units * mult;
                self.buckets[bucket].1 += escapes * mult_f;
            }
        }
    }
}

/// The peer evidence behind an implementer row's escaped-regression
/// expectation.
pub(super) struct EscapeSupport {
    /// Other rows' row-task observations in the `(tier, size)` buckets the
    /// row's tasks fall in, each bucket counted once.
    pub(super) peer_tasks: usize,
    /// Peer observations a bucket needs before its rate is used alone.
    pub(super) min_peer_tasks: usize,
    /// The row's tasks whose bucket has fewer.
    pub(super) thin_tasks: usize,
    /// Whether any thin bucket's rate borrowed from a broader pool.
    pub(super) adjusted: bool,
    /// Whether any task's bucket had no peers at all.
    pub(super) fallback: bool,
}

/// A term rated per 100 of its own units rather than the row's.
pub(super) struct Denominator {
    pub(super) units: usize,
    /// Below this many units the term is provisional: rated and shown, but
    /// left out of the raw score.
    pub(super) min_support: usize,
    /// Why these units cannot measure the term at all. A withheld term is
    /// provisional whatever its support, and has no rate.
    pub(super) withheld: Option<&'static str>,
}

impl Denominator {
    fn provisional(&self) -> bool {
        self.units < self.min_support || self.withheld.is_some()
    }
}

/// One model-and-recorded-effort row's work and term tallies in the
/// window. `crew` is the first contributing crew, kept so a detail
/// selection by crew still resolves; `crews` lists every crew whose units
/// the row groups.
pub(super) struct RowInput<'a> {
    pub(super) crew: String,
    pub(super) crews: Vec<String>,
    pub(super) model: String,
    /// The row's recorded effort in the shared encoding (`None` is the
    /// provider default, `Some("unknown")` is unrecorded historical work).
    pub(super) effort: super::effort::RecordedEffort,
    /// The role's units of work in the window.
    pub(super) units: usize,
    /// The row's units by the source that decided their effort
    /// ([`super::effort::EffortSource`] wire names), so a crew-label effort
    /// is told apart from a recorded one.
    pub(super) effort_sources: BTreeMap<&'static str, usize>,
    pub(super) runs_without_model: usize,
    /// Reviews younger than the miss lookback; reviewers only.
    pub(super) provisional: Option<usize>,
    pub(super) tallies: BTreeMap<&'static str, Tally<'a>>,
    pub(super) stats: Vec<Stat>,
    /// Implementers only: what the escape expectation rests on.
    pub(super) escaped_regressions_support: Option<EscapeSupport>,
    /// Implementer reference counts for the row's tier mix; other roles
    /// retain their uncentred score when absent.
    pub(super) expected: Option<BTreeMap<&'static str, f64>>,
    /// Terms rated per 100 of their own units; every other term is rated
    /// per 100 of `units`.
    pub(super) denominators: BTreeMap<&'static str, Denominator>,
    /// Each row unit's observed counts, expectations and term-specific
    /// denominator exposure. These are resampled for the interval; the row's
    /// score still uses the aggregate fields above.
    pub(super) sample_units: Vec<SampleUnit>,
    /// Units outside the row's population that still carry counts or
    /// denominator exposure for a term with its own denominator (settled
    /// warnings on tasks the row did not assess). They are resampled as a
    /// second stratum, so the interval describes the same evidence as the
    /// score; they never change `units`.
    pub(super) exposure_units: Vec<SampleUnit>,
    /// Whole-row peer pools for terms whose expected count comes from other
    /// rows' bucketed rates (implementer escaped regressions). Resampled as
    /// whole rows alongside `sample_units` so the interval reflects peer-rate
    /// uncertainty; `None` for roles without peer expectations.
    pub(super) peer_resample: Option<PeerResample>,
    /// Tasks with a settled review behind them (implementers only):
    /// the population of the review terms' rates and expectations.
    /// Zero means unmeasured, with null rates and neutral contributions.
    pub(super) reviewed_units: Option<usize>,
    /// No supported outcome can be scored yet: a reviewer has no judged
    /// units, or a pilot has no assessed tasks and too few settled assessments
    /// for warning terms. Enough settled assessments can score warnings without
    /// assessed tasks, but the row still needs task support to rank.
    /// An unjudged row has no score or rank, is listed last, and stays out of
    /// the fleet average.
    pub(super) unjudged: bool,
}

impl RowInput<'_> {
    /// The units `key` is rated per 100 of.
    fn units_of(&self, key: &str) -> usize {
        self.denominators
            .get(key)
            .map_or(self.units, |denominator| denominator.units)
    }

    /// Whether `key` is below its own minimum support.
    fn provisional_term(&self, key: &str) -> bool {
        self.denominators
            .get(key)
            .is_some_and(Denominator::provisional)
    }

    /// Why `key` is withheld from the score, if it is.
    fn withheld(&self, key: &str) -> Option<&'static str> {
        self.denominators
            .get(key)
            .and_then(|denominator| denominator.withheld)
    }
}

/// One row unit's contribution to the bootstrap sample.
#[derive(Default)]
pub(super) struct SampleUnit {
    pub(super) id: String,
    counts: BTreeMap<&'static str, f64>,
    pub(super) expected: BTreeMap<&'static str, f64>,
    pub(super) denominator_terms: BTreeMap<&'static str, usize>,
    /// Index into [`PeerResample::bucket_tiers`] for implementer units.
    pub(super) escape_bucket: Option<usize>,
}

/// A row with its rates and scores.
pub(super) struct Scored<'a> {
    pub(super) input: RowInput<'a>,
    per_100: BTreeMap<&'static str, f64>,
    raw: f64,
    score: f64,
    below_support: bool,
    rank: Option<usize>,
    /// The 10th and 90th percentiles of the row's resampled score; set only
    /// on ranked rows.
    interval: Option<(f64, f64)>,
}

impl Scored<'_> {
    /// Whether `crew` contributed units to this row.
    pub(super) fn has_crew(&self, crew: &str) -> bool {
        self.input.crew == crew || self.input.crews.iter().any(|name| name == crew)
    }

    /// The row's `model @ effort` label.
    pub(super) fn label(&self) -> String {
        super::effort::row_label(&self.input.model, &self.input.effort)
    }

    /// The ranking row. An unjudged row's `raw` and `score` are null.
    pub(super) fn row(&self, terms: &[Term]) -> Value {
        let counts: serde_json::Map<String, Value> = terms
            .iter()
            .map(|term| (term.key.to_string(), number(self.count(term.key))))
            .collect();
        let per_100: serde_json::Map<String, Value> = self
            .per_100
            .iter()
            .map(|(key, rate)| ((*key).to_string(), self.measured_rate(key, *rate)))
            .collect();
        let mut payload = json!({
            "crew": self.input.crew,
            "crews": self.input.crews,
            "model": self.input.model,
            "reasoning_effort": self.input.effort,
            "effort_label": super::effort::effort_label(&self.input.effort),
            "label": self.label(),
            "units": self.input.units,
            "effort_sources": self.input.effort_sources,
            "below_support": self.below_support,
            "unjudged": self.input.unjudged,
            "rank": self.rank,
            "counts": counts,
            "per_100": per_100,
            "raw": (!self.input.unjudged).then(|| number(self.raw)),
            "score": (!self.input.unjudged).then(|| number(self.score)),
            "interval": self.interval.map(|(low, high)| json!({
                "p10": number(low),
                "p90": number(high),
            })),
            "runs_without_model": self.input.runs_without_model,
            "provisional": self.input.provisional,
            "stats": self.input.stats.iter().map(|stat| json!({
                "key": stat.key,
                "label": stat.label,
                "value": stat.value,
            })).collect::<Vec<_>>(),
        });
        if let Some(support) = &self.input.escaped_regressions_support {
            payload["escaped_regressions_fallback"] = json!(support.fallback);
            payload["escaped_regressions_support"] = json!({
                "peer_tasks": support.peer_tasks,
                "min_peer_tasks": support.min_peer_tasks,
                "thin_tasks": support.thin_tasks,
                "adjusted": support.adjusted,
            });
        }
        if !self.input.denominators.is_empty() {
            payload["term_units"] = json!(
                self.input
                    .denominators
                    .iter()
                    .map(|(key, denominator)| ((*key).to_string(), json!(denominator.units)))
                    .collect::<serde_json::Map<String, Value>>()
            );
            payload["provisional_terms"] = json!(
                self.input
                    .denominators
                    .iter()
                    .filter(|(_, denominator)| denominator.provisional())
                    .map(|(key, _)| *key)
                    .collect::<Vec<_>>()
            );
            let withheld: serde_json::Map<String, Value> = self
                .input
                .denominators
                .keys()
                .filter_map(|key| {
                    let reason = self.input.withheld(key)?;
                    Some(((*key).to_string(), json!(reason)))
                })
                .collect();
            if !withheld.is_empty() {
                payload["withheld_terms"] = Value::Object(withheld);
            }
        }
        if let Some(reviewed) = self.input.reviewed_units {
            payload["reviewed_units"] = json!(reviewed);
        }
        if let Some(expected) = &self.input.expected {
            payload["expected"] = json!(
                expected
                    .iter()
                    .map(|(key, count)| ((*key).to_string(), number(*count)))
                    .collect::<serde_json::Map<String, Value>>()
            );
            payload["score_base"] = json!(100);
            // The rounded `expected` and `per_100` fields stay the display
            // contract. The chart and score breakdown need the same full-
            // precision signed excess the raw score sums, including a term
            // whose displayed expected count rounds to zero or is below 1e-9.
            payload["contributions"] = json!(
                terms
                    .iter()
                    .map(|term| (term.key.to_string(), json!(self.contribution(term))))
                    .collect::<serde_json::Map<String, Value>>()
            );
        }
        payload
    }

    fn contribution(&self, term: &Term) -> f64 {
        contribution(&self.input, &self.per_100, term)
    }

    /// Each term's count, rate and contribution to the raw score, with the
    /// tasks behind the count, largest first.
    pub(super) fn terms(&self, terms: &[Term]) -> Vec<Value> {
        terms
            .iter()
            .map(|term| {
                let mut tasks: Vec<&TaskTally<'_>> = self
                    .input
                    .tallies
                    .get(term.key)
                    .map(|tally| tally.tasks.values().collect())
                    .unwrap_or_default();
                tasks.sort_by(|left, right| {
                    right
                        .count
                        .abs()
                        .partial_cmp(&left.count.abs())
                        .unwrap_or(Ordering::Equal)
                        .then(right.task.created_at.cmp(&left.task.created_at))
                });
                let mut payload = json!({
                    "key": term.key,
                    "label": term.label,
                    "weight": term.weight,
                    "group": term.group,
                    "count": number(self.count(term.key)),
                    "per_100": self.measured_rate(term.key, self.per_100[term.key]),
                    "contribution": number(self.contribution(term)),
                    "tasks": tasks.iter().map(|tally| json!({
                        "task_id": tally.task.id,
                        "title": tally.task.title,
                        "status": tally.task.status.to_string(),
                        "count": number(tally.count),
                        "occurrences": tally.occurrences.iter().map(|occurrence| json!({
                            "at": occurrence.at.to_rfc3339(),
                            "detail": occurrence.detail,
                            "run_id": occurrence.run_id,
                        })).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                });
                if let Some(denominator) = self.input.denominators.get(term.key) {
                    payload["units"] = json!(denominator.units);
                    payload["provisional"] = json!(denominator.provisional());
                    if let Some(reason) = denominator.withheld {
                        payload["withheld"] = json!(reason);
                    }
                }
                payload
            })
            .collect()
    }

    fn measured_rate(&self, key: &str, rate: f64) -> Value {
        let unreviewed =
            self.input.reviewed_units == Some(0) && self.input.denominators.contains_key(key);
        if unreviewed || self.input.withheld(key).is_some() {
            Value::Null
        } else {
            number(rate)
        }
    }

    fn count(&self, key: &str) -> f64 {
        self.input.tallies.get(key).map_or(0.0, |tally| tally.count)
    }
}

/// The escape rate expected from pools of other rows' observations, given
/// broadest first, each contained in the one before: all tiers, the task's
/// tier, its `(tier, size)` bucket. A pool below `min_peer_tasks` fills the
/// shortfall at the broader rate, so the result is continuous at the floor. A
/// pool as large as the one before is the same evidence and is not borrowed
/// from twice. Without any peers the rate is zero.
pub(super) fn escape_peer_rate([all, tier, bucket]: [EscapePool; 3], min_peer_tasks: usize) -> f64 {
    let (mut broader, mut rate) = match all {
        (0, _) => (0, 0.0),
        (units, count) => (units, count / units as f64),
    };
    for (units, count) in [tier, bucket] {
        if units == broader {
            continue;
        }
        rate = if units >= min_peer_tasks {
            count / units as f64
        } else {
            (count + (min_peer_tasks - units) as f64 * rate) / min_peer_tasks as f64
        };
        broader = units;
    }
    rate
}

/// Build one sample unit for each unit in the row and attach its observed
/// term counts from the tallies.
pub(super) fn sample_units<'a>(
    unit_ids: impl IntoIterator<Item = String>,
    terms: &[Term],
    tallies: &BTreeMap<&'static str, Tally<'a>>,
) -> Vec<SampleUnit> {
    let mut units: BTreeMap<String, SampleUnit> = unit_ids
        .into_iter()
        .map(|id| {
            (
                id.clone(),
                SampleUnit {
                    id,
                    ..SampleUnit::default()
                },
            )
        })
        .collect();
    for term in terms {
        if let Some(tally) = tallies.get(term.key) {
            for (id, count) in tally.unit_counts() {
                if let Some(unit) = units.get_mut(id) {
                    unit.counts.insert(term.key, count);
                }
            }
        }
    }
    units.into_values().collect()
}

/// Score and order `rows`: rows meeting `min_support` first, best score
/// first, each ranked; then the rest without a rank, and unjudged rows last.
/// Also returns the fleet average, the units-weighted mean raw score of the
/// judged rows; `None` without judged units.
pub(super) fn score<'a>(
    terms: &[Term],
    rows: Vec<RowInput<'a>>,
    min_support: usize,
) -> (Option<f64>, Vec<Scored<'a>>) {
    let mut scored: Vec<Scored<'a>> = rows
        .into_iter()
        .map(|input| {
            let per_100: BTreeMap<&'static str, f64> = terms
                .iter()
                .map(|term| {
                    let count = input.tallies.get(term.key).map_or(0.0, |tally| tally.count);
                    (
                        term.key,
                        count * 100.0 / input.units_of(term.key).max(1) as f64,
                    )
                })
                .collect();
            let raw = if input.expected.is_some() { 100.0 } else { 0.0 }
                + terms
                    .iter()
                    .map(|term| contribution(&input, &per_100, term))
                    .sum::<f64>();
            let below_support = input.units < min_support;
            Scored {
                input,
                per_100,
                raw,
                score: raw,
                below_support,
                rank: None,
                interval: None,
            }
        })
        .collect();
    let judged = || scored.iter().filter(|row| !row.input.unjudged);
    let units: f64 = judged().map(|row| row.input.units as f64).sum();
    let fleet_average = (units > 0.0).then(|| {
        judged()
            .map(|row| row.input.units as f64 * row.raw)
            .sum::<f64>()
            / units
    });
    if let Some(average) = fleet_average {
        for row in &mut scored {
            let units = row.input.units as f64;
            let blended = (units * row.raw + SMOOTHING * average) / (units + SMOOTHING);
            row.score = row.raw.min(blended);
        }
    }
    scored.sort_by(|left, right| {
        left.input
            .unjudged
            .cmp(&right.input.unjudged)
            .then(left.below_support.cmp(&right.below_support))
            .then(
                right
                    .score
                    .partial_cmp(&left.score)
                    .unwrap_or(Ordering::Equal),
            )
            .then(right.input.units.cmp(&left.input.units))
            .then(left.input.model.cmp(&right.input.model))
            .then(
                super::effort::effort_label(&left.input.effort)
                    .cmp(&super::effort::effort_label(&right.input.effort)),
            )
            .then(left.input.crew.cmp(&right.input.crew))
    });
    for (index, row) in scored
        .iter_mut()
        .filter(|row| !row.below_support && !row.input.unjudged)
        .enumerate()
    {
        row.rank = Some(index + 1);
    }
    if let Some(average) = fleet_average {
        for row in scored.iter_mut().filter(|row| row.rank.is_some()) {
            row.interval = resampled_interval(terms, &row.input, average);
        }
    }
    (fleet_average, scored)
}

/// A ranked row's interval: its own units are resampled with replacement,
/// rescoring observed counts and expectations for those units. When the row
/// supplies [`PeerResample`] (implementer escaped regressions), whole peer
/// rows are resampled with replacement in the same draws and that term's
/// expected count is recomputed from the drawn peers' bucket, tier and
/// all-tiers pools; other fleet references, smoothing and the fleet average
/// stay fixed. Term-specific denominators are resampled with their units.
/// The 10th and 90th percentiles of the draws bound it.
fn resampled_interval(
    terms: &[Term],
    input: &RowInput<'_>,
    fleet_average: f64,
) -> Option<(f64, f64)> {
    if input.units == 0 || input.sample_units.len() != input.units {
        return None;
    }
    struct DrawUnit {
        counts: Vec<f64>,
        expected: Vec<f64>,
        denominator_units: Vec<usize>,
        escape_bucket: Option<usize>,
    }
    let draw_unit = |unit: &SampleUnit| DrawUnit {
        counts: terms
            .iter()
            .map(|term| unit.counts.get(term.key).copied().unwrap_or(0.0))
            .collect(),
        expected: terms
            .iter()
            .map(|term| unit.expected.get(term.key).copied().unwrap_or(0.0))
            .collect(),
        denominator_units: terms
            .iter()
            .map(|term| {
                if input.denominators.contains_key(term.key) {
                    unit.denominator_terms.get(term.key).copied().unwrap_or(0)
                } else {
                    1
                }
            })
            .collect(),
        escape_bucket: unit.escape_bucket,
    };
    let pool: Vec<_> = input.sample_units.iter().map(draw_unit).collect();
    let exposure_pool: Vec<_> = input.exposure_units.iter().map(draw_unit).collect();
    let peer_resample = input.peer_resample.as_ref().and_then(|peers| {
        let term_index = terms.iter().position(|term| term.key == peers.term_key)?;
        Some((term_index, peers))
    });
    let mut peer_draw = peer_resample.map(|(_, peers)| PeerDraw::new(peers));
    let mut drawn_buckets = peer_resample
        .map(|(_, peers)| vec![0usize; peers.bucket_tiers.len()])
        .unwrap_or_default();
    let units = input.units as f64;
    let mut rng = SplitMix64::seeded(INTERVAL_SEED);
    let mut sums = vec![0.0; terms.len()];
    let mut expected_sums = vec![0.0; terms.len()];
    let mut sampled_denominators = vec![0usize; terms.len()];
    let mut scores = Vec::with_capacity(INTERVAL_DRAWS);
    for _ in 0..INTERVAL_DRAWS {
        sums.fill(0.0);
        expected_sums.fill(0.0);
        sampled_denominators.fill(0);
        if peer_resample.is_some() {
            drawn_buckets.fill(0);
        }
        for step in 0..input.units + exposure_pool.len() {
            let unit = if step < input.units {
                let unit = &pool[rng.index(pool.len())];
                if let Some(bucket) = unit.escape_bucket
                    && let Some(slot) = drawn_buckets.get_mut(bucket)
                {
                    *slot += 1;
                }
                unit
            } else {
                &exposure_pool[rng.index(exposure_pool.len())]
            };
            for index in 0..terms.len() {
                sums[index] += unit.counts[index];
                expected_sums[index] += unit.expected[index];
                sampled_denominators[index] += unit.denominator_units[index];
            }
        }
        if let Some((term_index, peers)) = peer_resample
            && let Some(peer_draw) = peer_draw.as_mut()
            && !peers.peers.is_empty()
        {
            peer_draw.draw(peers, || rng.index(peers.peers.len()));
            let mut expected = 0.0;
            for (bucket, &drawn) in drawn_buckets.iter().enumerate() {
                if drawn == 0 {
                    continue;
                }
                expected += drawn as f64 * peer_draw.rate(peers, bucket);
            }
            expected_sums[term_index] = expected;
        }
        let mut raw = if input.expected.is_some() { 100.0 } else { 0.0 };
        for (index, term) in terms.iter().enumerate() {
            let denominator = if input.denominators.contains_key(term.key) {
                sampled_denominators[index]
            } else {
                input.units
            };
            if denominator == 0
                || input
                    .denominators
                    .get(term.key)
                    .is_some_and(|meta| denominator < meta.min_support || meta.withheld.is_some())
            {
                continue;
            }
            let denominator = denominator as f64;
            raw += term.weight
                * (sums[index] * 100.0 / denominator - expected_sums[index] * 100.0 / denominator);
        }
        let blended = (units * raw + SMOOTHING * fleet_average) / (units + SMOOTHING);
        scores.push(raw.min(blended));
    }
    Some((
        percentile(&mut scores, 10.0)?,
        percentile(&mut scores, 90.0)?,
    ))
}

/// A term's part of the raw score: weight × (rate − expected rate), or 0
/// while the term has no units or is below its own minimum support.
///
/// Per-task expectations are accumulated in `f64`, so mathematically equal
/// observed and expected rates can differ by a few ULPs. Noise within
/// floating-point rounding snaps to positive `0.0` so equal rates plot on the
/// middle ring, while every genuine excess keeps full `f64` precision for
/// both `raw` and `contributions`.
fn contribution(input: &RowInput<'_>, per_100: &BTreeMap<&'static str, f64>, term: &Term) -> f64 {
    if input.provisional_term(term.key) || input.units_of(term.key) == 0 {
        return 0.0;
    }
    let expected = input
        .expected
        .as_ref()
        .and_then(|counts| counts.get(term.key))
        .copied()
        .unwrap_or(0.0);
    let observed_rate = per_100[term.key];
    let expected_rate = expected * 100.0 / input.units_of(term.key).max(1) as f64;
    let tolerance = 32.0 * f64::EPSILON * observed_rate.abs().max(expected_rate.abs());
    if (observed_rate - expected_rate).abs() <= tolerance {
        return 0.0;
    }
    let excess = term.weight * (observed_rate - expected_rate);
    if excess == 0.0 { 0.0 } else { excess }
}

/// The window's provisional units, the sum of the rows' counts. Only
/// reviewers keep them; `None` for any other role.
pub(super) fn provisional(role: AgentRole, rows: &[Scored<'_>]) -> Option<usize> {
    (role == AgentRole::Reviewers)
        .then(|| rows.iter().filter_map(|row| row.input.provisional).sum())
}

/// The role's terms as every response carries them. A term in `units`,
/// rated per 100 of its own denominator, also names that unit.
pub(super) fn terms_json(terms: &[Term], units: &[(&str, &str)]) -> Vec<Value> {
    terms
        .iter()
        .map(|term| {
            let mut payload = json!({
                "key": term.key,
                "label": term.label,
                "weight": term.weight,
                "definition": term.definition,
                "group": term.group,
            });
            if let Some((_, unit)) = units.iter().find(|(key, _)| *key == term.key) {
                payload["unit"] = json!(unit);
            }
            payload
        })
        .collect()
}

/// A whole number as an integer, anything else rounded to two places.
pub(super) fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        json!(value as i64)
    } else {
        json!((value * 100.0).round() / 100.0)
    }
}
