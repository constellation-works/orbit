//! Selector parsing, grading, and observed tier calibration for pilots.

use chrono::{DateTime, Utc};
use orbit_common::fs::path_glob::RelativePathGlob;
use orbit_types::task::TaskComplexity;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{DERIVED, TIERS};
use crate::app::agent::effort::{
    EffortSource, MainActivity, MainInvocationUnit, ModelEffortKey, main_effort_with_source,
    model_effort_key,
};
use crate::app::agent::fact::TaskFacts;
use crate::app::agent::score::number;
use crate::app::agent::{AgentFacts, WindowBounds};
use crate::app::codebase::{Anchor, Contest, HeldWait, PilotEvidence, PilotRun};
use crate::unit::statistics;

/// Wire name of the quantity the observed tier ranks placed tasks by.
const OBSERVED_TIER_BASIS: &str = "cost_relative_to_model_median";

/// Minimum priced tasks an implementing model needs in the window before its
/// median cost can normalize a task's cost.
const MIN_MODEL_TASKS: usize = 2;

/// Where a generated or mirrored output comes from.
pub(super) enum Source {
    /// The same relative path under another prefix.
    Mirror(&'static str),
    /// Any file under these prefixes.
    Within(&'static [&'static str]),
}

/// One declared selector that can cover files.
struct Declared<'a> {
    raw: &'a str,
    anchor: Anchor,
    /// Set for a selector whose path holds a wildcard.
    glob: Option<RelativePathGlob>,
}

impl Declared<'_> {
    /// A file selector covers its file, a directory selector the files
    /// beneath it, and a wildcard selector the files its pattern matches.
    fn covers(&self, path: &str) -> bool {
        if let Some(glob) = &self.glob {
            return glob.matches(path);
        }
        self.anchor.path == path
            || (self.anchor.dir
                && path
                    .strip_prefix(&self.anchor.path)
                    .is_some_and(|rest| rest.starts_with('/')))
    }

    /// Whether the selector reaches any file under `prefix`.
    fn reaches(&self, prefix: &str) -> bool {
        self.anchor.path.starts_with(prefix)
            || (self.anchor.dir && prefix.starts_with(&format!("{}/", self.anchor.path)))
    }

    /// [`Self::covers`], or covers the source a generated output comes from.
    fn covers_landed(&self, path: &str) -> bool {
        self.covers(path)
            || DERIVED.iter().any(|(output, source)| {
                let rest = if output.ends_with('/') {
                    path.strip_prefix(output)
                } else {
                    (path == *output).then_some("")
                };
                rest.is_some_and(|rest| match source {
                    Source::Mirror(prefix) => self.covers(&format!("{prefix}{rest}")),
                    Source::Within(prefixes) => prefixes.iter().any(|prefix| self.reaches(prefix)),
                })
            })
    }

    /// Whether a lock through this selector holds `path`: the selector
    /// covers it, or `path` is a directory holding the selector's path.
    fn reserves(&self, path: &Anchor) -> bool {
        self.covers(&path.path)
            || (path.dir
                && self
                    .anchor
                    .path
                    .strip_prefix(&path.path)
                    .is_some_and(|rest| rest.starts_with('/')))
    }
}

/// Sums behind recall and precision over one or more tasks.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::app::agent) struct Score {
    /// Landed files some selector covered.
    pub(super) covered: usize,
    pub(super) landed: usize,
    /// Selectors that covered at least one landed file.
    pub(super) useful: usize,
    pub(super) declared: usize,
}

impl Score {
    pub(super) fn recall(&self) -> f64 {
        ratio(self.covered, self.landed)
    }

    pub(super) fn precision(&self) -> f64 {
        ratio(self.useful, self.declared)
    }

    /// The harmonic mean of precision and recall; 0 when both are.
    pub(super) fn f1(&self) -> f64 {
        let (precision, recall) = (self.precision(), self.recall());
        if precision + recall == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / (precision + recall)
        }
    }

    pub(super) fn add(&mut self, other: &Score) {
        self.covered += other.covered;
        self.landed += other.landed;
        self.useful += other.useful;
        self.declared += other.declared;
    }
}

/// One assessed task, graded once per scan.
#[derive(Debug, Clone)]
pub(in crate::app::agent) struct Graded {
    pub(in crate::app::agent) task_id: String,
    /// When the newest assessment was written: its window.
    pub(in crate::app::agent) at: DateTime<Utc>,
    pub(in crate::app::agent) run: Option<PilotRun>,
    pub(super) pilot: Score,
    pub(super) author: Score,
    /// Landed files no pilot selector covered.
    pub(super) missed: Vec<String>,
    /// Pilot selectors that covered no landed file.
    pub(super) unused: Vec<String>,
    /// Missed landed files the task's work was contested on, each once with
    /// its first contest.
    pub(in crate::app::agent) costly: Vec<(String, Contest)>,
    /// Waits others spent on paths the task held only through pilot
    /// selectors that covered none of its landed files.
    pub(super) wait_ms: i64,
}

impl Graded {
    /// The row the assessment counts in: its model and the recorded effort
    /// of its pilot run's main piloting invocation.
    pub(in crate::app::agent) fn key(&self, facts: &AgentFacts) -> ModelEffortKey {
        self.key_with_source(facts).0
    }

    pub(in crate::app::agent) fn crew(&self) -> Option<&str> {
        self.run.as_ref().and_then(|run| run.crew.as_deref())
    }

    pub(in crate::app::agent) fn run_id(&self) -> Option<String> {
        self.run.as_ref().map(|run| run.run_id.clone())
    }

    /// [`Graded::key`] and the source that decided the effort.
    pub(super) fn key_with_source(&self, facts: &AgentFacts) -> (ModelEffortKey, EffortSource) {
        let run = self.run.as_ref();
        let (effort, source) = main_effort_with_source(
            facts,
            MainInvocationUnit {
                run_id: self.run_id().as_deref(),
                activity: MainActivity::Pilot,
                task_id: Some(&self.task_id),
                model: run.and_then(|run| run.model.as_deref()),
                activity_id: run.and_then(|run| run.activity_id.as_deref()),
                after: None,
                until: None,
                reported: None,
                crew: run.and_then(|run| run.crew.as_deref()),
            },
        );
        (
            model_effort_key(run.and_then(|run| run.model.as_deref()), effort),
            source,
        )
    }

    pub(super) fn lift(&self) -> f64 {
        self.pilot.f1() - self.author.f1()
    }
}

/// One placed task: its tiers as indexes into [`TIERS`], and the model that
/// implemented it.
pub(super) struct PlacedTier<'a> {
    pub(super) assessed: usize,
    pub(super) observed: usize,
    pub(super) model: &'a str,
}

/// How often placed tasks' assessed and observed tiers agree beyond what
/// chance gives within each implementing model.
///
/// Comparing within a model keeps the model's mix of tiers, and how widely its
/// relative costs spread, out of the credit. A model whose tasks all carry one
/// assessed tier, or one observed tier, or whose assessed and observed tiers
/// share none, agrees exactly as often as chance, so it adds nothing.
pub(super) struct ChanceAgreement {
    /// Tasks on tier minus the chance-expected number: the sum of `tasks`.
    pub(super) excess: f64,
    /// Whether any implementing model's assessed and observed tiers can pair
    /// differently: each spans two or more tiers and one tier is in both.
    /// Without one, every pairing of its tasks agrees alike, so tier skill
    /// cannot be told from chance.
    pub(super) identifiable: bool,
    /// Each task's part of `excess`: its match, less its share of the chance
    /// level of its assessed and observed tiers.
    pub(super) tasks: BTreeMap<usize, f64>,
}

/// Placed tasks' observed tiers plus the window-level diagnostics naming the
/// basis and the implementing-model association in the raw cost ranking.
pub(super) struct ObservedTiers<'a> {
    pub(super) tiers: BTreeMap<&'a str, PlacedTier<'a>>,
    unplaced_no_model_or_distribution: usize,
    models_with_distribution: usize,
    model_explained: Option<f64>,
}

impl ObservedTiers<'_> {
    pub(super) fn metadata(&self) -> Value {
        json!({
            "basis": OBSERVED_TIER_BASIS,
            "min_model_tasks": MIN_MODEL_TASKS,
            "placed_tasks": self.tiers.len(),
            "unplaced_no_model_or_distribution": self.unplaced_no_model_or_distribution,
            "models_with_distribution": self.models_with_distribution,
            "cost_ranking_model_explained": self.model_explained.map(number),
        })
    }
}

/// The path selectors among `raw`, one per anchor. Module and command
/// selectors name no files and are left out.
fn declared(raw: &[String]) -> Vec<Declared<'_>> {
    let mut seen = BTreeSet::new();
    raw.iter()
        .filter_map(|raw| {
            let anchor = Anchor::parse(raw)?;
            if !seen.insert(anchor.clone()) {
                return None;
            }
            let glob = anchor
                .path
                .contains(['*', '?'])
                .then(|| {
                    let pattern = if anchor.dir {
                        format!("{}/**", anchor.path)
                    } else {
                        anchor.path.clone()
                    };
                    RelativePathGlob::new(&pattern).ok()
                })
                .flatten();
            Some(Declared { raw, anchor, glob })
        })
        .collect()
}

pub(super) fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// Grade `selectors` against a landed diff: the score, the landed files no
/// selector covered, and each path selector with whether it covered one.
fn grade<'a>(
    selectors: &'a [String],
    landed: &BTreeSet<String>,
) -> (Score, Vec<String>, Vec<(Declared<'a>, bool)>) {
    let mut declared: Vec<(Declared<'a>, bool)> = declared(selectors)
        .into_iter()
        .map(|selector| (selector, false))
        .collect();
    let mut missed = Vec::new();
    for path in landed {
        let mut covered = false;
        for (selector, useful) in &mut declared {
            if selector.covers_landed(path) {
                *useful = true;
                covered = true;
            }
        }
        if !covered {
            missed.push(path.clone());
        }
    }
    let score = Score {
        covered: landed.len() - missed.len(),
        landed: landed.len(),
        useful: declared.iter().filter(|(_, useful)| *useful).count(),
        declared: declared.len(),
    };
    (score, missed, declared)
}

/// Grade contests and retain wait duration separately for operational diagnostics.
pub(in crate::app::agent) fn grade_all(evidence: PilotEvidence) -> Vec<Graded> {
    let mut waits: BTreeMap<String, Vec<HeldWait>> = BTreeMap::new();
    for wait in evidence.waits {
        waits.entry(wait.holder.clone()).or_default().push(wait);
    }
    evidence
        .assessments
        .into_iter()
        .map(|assessment| {
            let (pilot, missed, selectors) = grade(&assessment.after, &assessment.landed);
            let unused = selectors
                .iter()
                .filter(|(_, useful)| !*useful)
                .map(|(selector, _)| selector.raw.to_string())
                .collect();
            let mut contested = assessment.contested.clone();
            contested.sort_by_key(|contest| contest.at);
            let costly = missed
                .iter()
                .filter_map(|path| {
                    let contest = contested.iter().find(|contest| {
                        contest.path.path == *path
                            || (contest.path.dir
                                && path
                                    .strip_prefix(&contest.path.path)
                                    .is_some_and(|rest| rest.starts_with('/')))
                    })?;
                    Some((path.clone(), contest.clone()))
                })
                .collect();
            let held = waits
                .remove(&assessment.task_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|wait| {
                    let mut reserving = selectors
                        .iter()
                        .filter(|(selector, _)| selector.reserves(&wait.path))
                        .peekable();
                    reserving.peek().is_some() && reserving.all(|(_, useful)| !*useful)
                })
                .map(|wait| wait.wait_ms)
                .sum();
            let (author, _, _) = grade(&assessment.author, &assessment.landed);
            Graded {
                task_id: assessment.task_id,
                at: assessment.at,
                run: assessment.run,
                pilot,
                author,
                missed,
                unused,
                costly,
                wait_ms: held,
            }
        })
        .collect()
}

/// The tier a task was assessed at, as an index into [`TIERS`].
fn tier_index(complexity: Option<TaskComplexity>) -> Option<usize> {
    complexity.and_then(|complexity| TIERS.iter().position(|tier| *tier == complexity))
}

/// A task's total implementation cost: every attempt's run, each priced by
/// its implementation invocations alone. `None` when an attempt names no run
/// or its run has no priced implementation cost.
fn implementation_cost(facts: &AgentFacts, task: &TaskFacts) -> Option<f64> {
    if task.attempts.is_empty() {
        return None;
    }
    let runs: BTreeSet<&str> = task
        .attempts
        .iter()
        .map(|attempt| attempt.runner.accounting_run_id())
        .collect::<Option<_>>()?;
    runs.iter().try_fold(0.0, |total, id| {
        facts
            .run_costs
            .get(*id)
            .copied()
            .flatten()
            .map(|cost| total + cost)
    })
}

/// The single implementing model recorded across all of a task's attempts.
/// `None` when there are no attempts, any attempt has no recorded model, or
/// attempts ran on more than one model (so cross-model retry spend never
/// enters or skews one model's cost distribution).
fn implementing_model(task: &TaskFacts) -> Option<&str> {
    let mut models = task.attempts.iter().map(|attempt| {
        attempt
            .runner
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
    });
    let model = models.next()??;
    models.all(|other| other == Some(model)).then_some(model)
}

/// Share of variance in the raw implementation-cost ranks associated with
/// the implementing model (eta-squared on average 1-based ranks, 0..=1),
/// measured over the tiered, priced, model-known cohort the caller passes.
/// `None` when that cohort holds fewer than two tasks or all costs tie.
/// Association only: inputs are model labels and cost ranks, never the
/// route selection or assessed tier.
fn model_explained_rank_variance(entries: &[(&str, f64)]) -> Option<f64> {
    let n = entries.len();
    if n < 2 {
        return None;
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| entries[a].1.total_cmp(&entries[b].1));
    let mut ranks = vec![0.0; n];
    let mut start = 0;
    while start < n {
        let cost = entries[order[start]].1;
        let mut end = start + 1;
        while end < n && entries[order[end]].1 == cost {
            end += 1;
        }
        let avg_rank = (start + 1 + end) as f64 / 2.0;
        for &index in &order[start..end] {
            ranks[index] = avg_rank;
        }
        start = end;
    }
    let mean = ranks.iter().sum::<f64>() / n as f64;
    let total_ss: f64 = ranks.iter().map(|rank| (rank - mean).powi(2)).sum();
    if total_ss == 0.0 {
        return None;
    }
    let mut groups: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
    for (index, (model, _)) in entries.iter().enumerate() {
        let entry = groups.entry(*model).or_default();
        entry.0 += 1;
        entry.1 += ranks[index];
    }
    let between_ss: f64 = groups
        .values()
        .map(|&(count, sum)| {
            let group_mean = sum / count as f64;
            count as f64 * (group_mean - mean).powi(2)
        })
        .sum();
    Some((between_ss / total_ss).clamp(0.0, 1.0))
}

/// Whether a model's tier counts span two or more tiers.
fn varies(counts: &[i64]) -> bool {
    counts.iter().filter(|count| **count > 0).count() > 1
}

/// Grade `placed` tasks against chance; `tasks` is keyed by index into
/// `placed`.
pub(super) fn chance_agreement(placed: &[&PlacedTier<'_>]) -> ChanceAgreement {
    let mut models: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, task) in placed.iter().enumerate() {
        models.entry(task.model).or_default().push(index);
    }
    let mut agreement = ChanceAgreement {
        excess: 0.0,
        identifiable: false,
        tasks: BTreeMap::new(),
    };
    for indexes in models.values() {
        let mut assessed = [0i64; TIERS.len()];
        let mut observed = [0i64; TIERS.len()];
        let mut on_tier = 0i64;
        for &index in indexes {
            let task = placed[index];
            assessed[task.assessed] += 1;
            observed[task.observed] += 1;
            on_tier += i64::from(task.assessed == task.observed);
        }
        // Agreement changes with the pairing only when both margins span two or
        // more tiers and one tier appears on both sides: a constant margin, or
        // tiers that share none, fixes the agreement at chance.
        let shared_tier = assessed
            .iter()
            .zip(&observed)
            .any(|(a, o)| *a > 0 && *o > 0);
        agreement.identifiable |= varies(&assessed) && varies(&observed) && shared_tier;
        // Integer numerators, so agreement exactly at chance is exactly zero.
        let tasks = indexes.len() as i64;
        let chance: i64 = assessed.iter().zip(&observed).map(|(a, o)| a * o).sum();
        agreement.excess += (tasks * on_tier - chance) as f64 / tasks as f64;
        for &index in indexes {
            let task = placed[index];
            let matched = i64::from(task.assessed == task.observed);
            let part = tasks * tasks * matched
                - tasks * (observed[task.assessed] + assessed[task.observed])
                + chance;
            agreement
                .tasks
                .insert(index, part as f64 / (tasks * tasks) as f64);
        }
    }
    agreement
}

/// Assessed tasks whose newest pilot receipt falls in `window`.
pub(super) fn assessed_in_window(
    facts: &AgentFacts,
    window: WindowBounds,
) -> Vec<(&Graded, &TaskFacts)> {
    let tasks: BTreeMap<&str, &TaskFacts> = facts
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect();
    facts
        .pilots
        .iter()
        .filter(|graded| window.admits(graded.at))
        .filter_map(|graded| Some((graded, *tasks.get(graded.task_id.as_str())?)))
        .collect()
}

/// Each placed task's assessed and observed tier: the window's assessed
/// tasks with a tier, a priced implementation, a single recorded implementing
/// model across all attempts, and a model with at least [`MIN_MODEL_TASKS`]
/// priced tasks and a positive median, ranked by `cost / model_median` and cut
/// into tiers in the proportions they were assessed at.
pub(super) fn place_observed_tiers<'a>(
    facts: &AgentFacts,
    assessed: &[(&'a Graded, &'a TaskFacts)],
) -> ObservedTiers<'a> {
    let mut candidates: Vec<(&'a str, usize, &'a str, f64)> = Vec::new();
    let mut by_model: BTreeMap<&'a str, Vec<f64>> = BTreeMap::new();
    let mut unplaced_no_model_or_distribution = 0usize;
    for (graded, task) in assessed {
        let Some(assessed_tier) = tier_index(task.complexity) else {
            continue;
        };
        let Some(cost) = implementation_cost(facts, task).filter(|c| c.is_finite() && *c >= 0.0)
        else {
            continue;
        };
        let Some(model) = implementing_model(task) else {
            unplaced_no_model_or_distribution += 1;
            continue;
        };
        by_model.entry(model).or_default().push(cost);
        candidates.push((graded.task_id.as_str(), assessed_tier, model, cost));
    }
    let rank_entries: Vec<(&str, f64)> = candidates
        .iter()
        .map(|&(_, _, model, cost)| (model, cost))
        .collect();
    let model_explained = model_explained_rank_variance(&rank_entries);
    let mut medians: BTreeMap<&'a str, f64> = BTreeMap::new();
    for (model, mut costs) in by_model {
        if costs.len() < MIN_MODEL_TASKS {
            continue;
        }
        if let Some(median) = statistics::median(&mut costs).filter(|median| *median > 0.0) {
            medians.insert(model, median);
        }
    }
    let models_with_distribution = medians.len();
    let mut placed: Vec<(&'a str, usize, &'a str, f64)> = Vec::new();
    for (task_id, assessed_tier, model, cost) in candidates {
        let Some(&median) = medians.get(model) else {
            unplaced_no_model_or_distribution += 1;
            continue;
        };
        placed.push((task_id, assessed_tier, model, cost / median));
    }
    let mut proportions = [0usize; TIERS.len()];
    for &(_, tier, _, _) in &placed {
        proportions[tier] += 1;
    }
    placed.sort_by(|left, right| left.3.total_cmp(&right.3));
    let observed: Vec<usize> = proportions
        .iter()
        .enumerate()
        .flat_map(|(tier, count)| std::iter::repeat_n(tier, *count))
        .collect();
    let mut tiers = BTreeMap::new();
    let mut start = 0;
    while start < placed.len() {
        let mut end = start + 1;
        while end < placed.len() && placed[end].3 == placed[start].3 {
            end += 1;
        }
        // A tie spanning a cut provides no evidence for any individual tier.
        if observed[start] == observed[end - 1] {
            for &(id, assessed, model, _) in &placed[start..end] {
                let tier = PlacedTier {
                    assessed,
                    observed: observed[start],
                    model,
                };
                tiers.insert(id, tier);
            }
        }
        start = end;
    }
    ObservedTiers {
        tiers,
        unplaced_no_model_or_distribution,
        models_with_distribution,
        model_explained,
    }
}
