//! Pilots: the crew and model of the task-pilot run behind each task's
//! newest assessment, graded on the done tasks it assessed against the files
//! their landed commit changed.
//!
//! The unit is an assessed task: a done task whose newest pilot receipt was
//! written in the window, bulk and `no-diff-expected` tasks left out (see
//! [`crate::app::codebase::pilot_evidence`]). Recall, precision and
//! F1 grade the pilot's final selectors, and the filer's selectors from
//! before any pilot ran are the baseline the F1 lift is measured from. The
//! observed tier ranks the window's assessed tasks by total implementation
//! cost relative to their implementing model's median cost (for models with
//! at least two priced tasks and a positive median) and cuts the ranking in
//! the proportions the pilots assigned, so calibration measures within-model
//! ordering rather than crew-routing price gaps between models. Only placed
//! tasks support calibration; missing tiers, prices, a single recorded
//! implementing model across all attempts (including cross-model retries), or
//! within-model distributions are not misses. Cost is never a term.
//!
//! The warning terms grade every assessment, held or clean, by how it
//! settled ([`super::pilot_warnings`]), rated per 100 settled assessments
//! rather than per assessed task.

use chrono::{DateTime, Utc};
use orbit_common::fs::path_glob::RelativePathGlob;
use orbit_types::task::TaskComplexity;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use super::RoleSpec;
use super::pilot_warnings::{self, CONFIRMED, DISMISSED, MISSED, SETTLED_UNIT, WarningRow};
use crate::app::agent::CREW_UNKNOWN;
use crate::app::agent::effort::{
    EffortSource, MainActivity, MainInvocationUnit, ModelEffortKey, main_effort_with_source,
    model_effort_key,
};
use crate::app::agent::fact::TaskFacts;
use crate::app::agent::score::{
    Denominator, Occurrence, RowInput, Stat, Tally, Term, number, sample_units,
};
use crate::app::agent::{AgentFacts, ExecutionScope, ReviewScope, WindowBounds};
use crate::app::codebase::{Anchor, Contest, HeldWait, PilotEvidence, PilotRun};
use crate::unit::statistics;

pub(super) const ROLE: RoleSpec = RoleSpec {
    unit: "assessed tasks",
    terms: TERMS,
    term_units: &[
        ("tier_calibration", "placed tasks"),
        (CONFIRMED, SETTLED_UNIT),
        (DISMISSED, SETTLED_UNIT),
        (MISSED, SETTLED_UNIT),
    ],
    rows: Some(rows),
    header: Some(header),
};

const TERMS: &[Term] = &[
    Term {
        key: "f1_lift",
        label: "F1 lift",
        weight: 1.0,
        definition: "F1 points gained over the filer's own selectors from before any pilot ran, per task.",
        group: "credit",
    },
    Term {
        key: "tier_calibration",
        label: "Tier calibration",
        weight: 0.25,
        definition: concat!(
            "Placed tasks whose assessed complexity matches their observed tier, per 100 ",
            "placed tasks. The observed tier ranks tasks by implementation cost relative to ",
            "their implementing model's median cost, removing crew-routing price gaps between ",
            "models. Tasks without a tier, a priced implementation, a single recorded implementing ",
            "model across all attempts (excluding cross-model retries), or a model with at least ",
            "two priced tasks and a positive median are unmeasured. Equal ratios spanning a tier ",
            "boundary are also unmeasured; below the requested minimum placement support this term ",
            "is provisional and not scored.",
        ),
        group: "credit",
    },
    Term {
        key: CONFIRMED,
        label: "Confirmed warnings",
        weight: 3.0,
        definition: "Held assessments proved right: before approval someone other than the pilot edited the description or acceptance criteria, or the task was rejected or archived; or an unedited approval's delivery then blocked or was rejected.",
        group: "credit",
    },
    Term {
        key: DISMISSED,
        label: "Dismissed warnings",
        weight: -1.0,
        definition: "Held assessments overridden as harmless: approved with no field edit by anyone other than the pilot, then done with no block.",
        group: "problem",
    },
    Term {
        key: MISSED,
        label: "Missed scope blocks",
        weight: -3.0,
        definition: "Clean assessments whose task was promoted, then blocked on a decision blocked-task triage proposed. Reads 0 while no triage record is in the window; the payload's sources say so.",
        group: "problem",
    },
    Term {
        key: "costly_misses",
        label: "Costly misses",
        weight: -1.0,
        definition: "Landed files no pilot selector covered that a base-conflict block or a refused lock request of the task named.",
        group: "problem",
    },
];

/// The tiers a pilot assigns, cheapest first; `unassessed` is no tier.
const TIERS: [TaskComplexity; 4] = [
    TaskComplexity::Low,
    TaskComplexity::Medium,
    TaskComplexity::Hard,
    TaskComplexity::XHard,
];

/// Wire name of the quantity the observed tier ranks placed tasks by.
const OBSERVED_TIER_BASIS: &str = "cost_relative_to_model_median";

/// Minimum priced tasks an implementing model needs in the window before its
/// median cost can normalize a task's cost.
const MIN_MODEL_TASKS: usize = 2;

/// Sources whose CLI help, CLI output and MCP tool goldens are regenerated
/// from: a golden counts as covered when a selector reaches one of them.
const CLI_MCP_SOURCES: &[&str] = &[
    "crates/orbit-cli/src/",
    "crates/orbit-mcp/src/",
    "crates/orbit-tools/src/",
    "crates/orbit-common/src/governance/",
];

/// Generated or mirrored outputs, by path prefix (a trailing `/`) or exact
/// path. A landed output counts as covered when a selector covers its source.
const DERIVED: &[(&str, Source)] = &[
    (
        "plugin/skills/",
        Source::Mirror("crates/orbit-core/assets/skills/"),
    ),
    (
        "crates/orbit-cli/tests/help_goldens/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    (
        "crates/orbit-cli/tests/output_goldens/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    (
        "crates/orbit-cli/tests/snapshots/",
        Source::Within(CLI_MCP_SOURCES),
    ),
    ("docs/INDEX.md", Source::Within(&["docs/"])),
    ("docs/design/FEATURES.md", Source::Within(&["docs/"])),
];

/// Where a generated or mirrored output comes from.
enum Source {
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
    covered: usize,
    landed: usize,
    /// Selectors that covered at least one landed file.
    useful: usize,
    declared: usize,
}

impl Score {
    fn add(&mut self, other: &Score) {
        self.covered += other.covered;
        self.landed += other.landed;
        self.useful += other.useful;
        self.declared += other.declared;
    }

    fn recall(&self) -> f64 {
        ratio(self.covered, self.landed)
    }

    fn precision(&self) -> f64 {
        ratio(self.useful, self.declared)
    }

    /// The harmonic mean of precision and recall; 0 when both are.
    fn f1(&self) -> f64 {
        let (precision, recall) = (self.precision(), self.recall());
        if precision + recall == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / (precision + recall)
        }
    }
}

/// One assessed task, graded once per scan.
#[derive(Debug, Clone)]
pub(in crate::app::agent) struct Graded {
    pub(in crate::app::agent) task_id: String,
    /// When the newest assessment was written: its window.
    pub(in crate::app::agent) at: DateTime<Utc>,
    pub(in crate::app::agent) run: Option<PilotRun>,
    pilot: Score,
    author: Score,
    /// Landed files no pilot selector covered.
    missed: Vec<String>,
    /// Pilot selectors that covered no landed file.
    unused: Vec<String>,
    /// Missed landed files the task's work was contested on, each once with
    /// its first contest.
    pub(in crate::app::agent) costly: Vec<(String, Contest)>,
    /// Waits others spent on paths the task held only through pilot
    /// selectors that covered none of its landed files.
    wait_ms: i64,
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
    fn key_with_source(&self, facts: &AgentFacts) -> (ModelEffortKey, EffortSource) {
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

    fn lift(&self) -> f64 {
        self.pilot.f1() - self.author.f1()
    }
}

/// Placed tasks' observed tiers plus the window-level diagnostics naming the
/// basis and the implementing-model association in the raw cost ranking.
struct ObservedTiers<'a> {
    tiers: BTreeMap<&'a str, (usize, usize)>,
    unplaced_no_model_or_distribution: usize,
    models_with_distribution: usize,
    model_explained: Option<f64>,
}

impl ObservedTiers<'_> {
    fn metadata(&self) -> Value {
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

type Key = ModelEffortKey;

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

fn ratio(numerator: usize, denominator: usize) -> f64 {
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
        .map(|attempt| attempt.runner.run_id.as_deref())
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

/// Assessed tasks whose newest pilot receipt falls in `window`.
fn assessed_in_window(facts: &AgentFacts, window: WindowBounds) -> Vec<(&Graded, &TaskFacts)> {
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
fn place_observed_tiers<'a>(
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
    let mut placed: Vec<(&'a str, usize, f64)> = Vec::new();
    for (task_id, assessed_tier, model, cost) in candidates {
        let Some(&median) = medians.get(model) else {
            unplaced_no_model_or_distribution += 1;
            continue;
        };
        placed.push((task_id, assessed_tier, cost / median));
    }
    let mut proportions = [0usize; TIERS.len()];
    for &(_, tier, _) in &placed {
        proportions[tier] += 1;
    }
    placed.sort_by(|left, right| left.2.total_cmp(&right.2));
    let observed: Vec<usize> = proportions
        .iter()
        .enumerate()
        .flat_map(|(tier, count)| std::iter::repeat_n(tier, *count))
        .collect();
    let mut tiers = BTreeMap::new();
    let mut start = 0;
    while start < placed.len() {
        let mut end = start + 1;
        while end < placed.len() && placed[end].2 == placed[start].2 {
            end += 1;
        }
        // A tie spanning a cut provides no evidence for any individual tier.
        if observed[start] == observed[end - 1] {
            for &(id, assessed, _) in &placed[start..end] {
                tiers.insert(id, (assessed, observed[start]));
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

/// The pilots header: warning metadata plus the observed-tier basis and
/// the raw-cost-ranking model association.
fn header(facts: &AgentFacts, window: WindowBounds) -> Map<String, Value> {
    let mut header = pilot_warnings::header(facts, window);
    let assessed = assessed_in_window(facts, window);
    let placed = place_observed_tiers(facts, &assessed);
    header.insert("observed_tier".to_string(), placed.metadata());
    header
}

/// One row per pilot crew and model over the assessments written in the
/// window.
fn rows(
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
                .any(|(assessed, observed)| assessed == tier || observed == tier)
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
    tiers: &BTreeMap<&str, (usize, usize)>,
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
        if let Some(&(assessed_tier, observed_tier)) = tiers.get(graded.task_id.as_str()) {
            matrix[assessed_tier][observed_tier] += 1;
            if assessed_tier == observed_tier {
                tallies.entry("tier_calibration").or_default().add(
                    task,
                    &task.id,
                    1.0,
                    Some(Occurrence {
                        at: graded.at,
                        detail: format!("assessed and observed {}", TIERS[assessed_tier].as_str()),
                        run_id: graded.run_id(),
                    }),
                );
            }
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
    let placed: usize = matrix.iter().flatten().sum();
    denominators.insert(
        "tier_calibration",
        Denominator {
            units: placed,
            min_support,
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
    let tier_matrix = json!({
        "tiers": present.iter().map(|tier| TIERS[*tier].as_str()).collect::<Vec<_>>(),
        "rows": present.iter().map(|assessed_tier| json!({
            "assessed": TIERS[*assessed_tier].as_str(),
            "observed": present.iter().map(|observed_tier| matrix[*assessed_tier][*observed_tier]).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "placed": placed,
        "not_placed": units - placed,
        "on_tier": on_tier,
        "too_easy": too_easy,
        "too_hard": too_hard,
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
        escaped_regressions_fallback: None,
        expected: None,
        denominators,
        sample_units,
        exposure_units,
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
