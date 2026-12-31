use orbit_config::{TaskTypeDefinition, classify_task_type};
use orbit_types::workflow::ReviewVerdict;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::app::agent;
use crate::app::agent::CREW_UNKNOWN;
use crate::app::agent::attribution::{Charge, Credit, Owner};
use crate::app::agent::effort::{
    EffortSource, MainActivity, MainInvocationUnit, ModelEffortKey, RecordedEffort,
    main_effort_with_source, model_effort_key,
};
use crate::app::agent::fact::{Attempt, ExecutionMode, Problem, Review, TaskFacts};
use crate::app::agent::score::{
    Denominator, Occurrence, REVIEW_MIN_SUPPORT, RowInput, Stat, Tally, Term, number, sample_units,
};
use crate::app::agent::{AgentFacts, AgentRole, ExecutionScope, ReviewScope, WindowBounds};
use crate::unit::statistics;

pub(super) const TERMS: &[Term] = &[
    Term {
        key: "weighted_landed",
        label: "Landed",
        weight: 1.0,
        definition: "Landed tasks whose final implementation run is the row's, one point each, whatever their complexity. Tasks tagged no-diff-expected when an attempt was admitted are not implementer work and are left out of every implementer count.",
        group: "credit",
    },
    Term {
        key: "first_pass_accepts",
        label: "First-pass accepts",
        weight: 1.0,
        definition: "Reviewed tasks whose first review verdict on the row's candidate was accept.",
        group: "credit",
    },
    Term {
        key: "review_rejects",
        label: "Review rejects",
        weight: -1.0,
        definition: "reject verdicts on the row's candidates.",
        group: "problem",
    },
    Term {
        key: "reviewer_repairs",
        label: "Reviewer repairs",
        weight: -0.5,
        definition: "accept_with_fixes verdicts on the row's candidates.",
        group: "problem",
    },
    Term {
        key: "crew_rework",
        label: "Crew-caused rework",
        weight: -1.0,
        definition: "Repeat runs, [BLOCKED] or unmerged PRs, and operator requeues with cause crew, charged to the run that ended the attempt. Review verdicts are not counted again here.",
        group: "problem",
    },
    Term {
        key: ESCAPED_REGRESSIONS,
        label: "Escaped regressions",
        weight: -0.5,
        definition: "regression_from links with escape no_test against the row's landed tasks, \
            mostly delivery-review findings, each at its severity weight (critical 8, high 4, \
            medium 2, low 1, nit 0.25), so a medium one costs as much as a review reject. \
            Expected counts use other rows' rate for the same tier and expected change size; with \
            fewer than 30 such tasks, the shortfall is filled at other rows' rate for the tier, \
            itself filled from all tiers when that thin, or zero without peers; never the row's \
            own escapes or diff. A link whose defect site a pre-landing review finding on the \
            row's candidate already cited or fixed is that review's reject or repair and is not \
            counted again.",
        group: "problem",
    },
];

/// Terms whose counts and expectations are rated per reviewed delivery.
pub(super) const REVIEW_TERM_UNITS: &[(&str, &str)] = &[
    ("first_pass_accepts", "reviewed deliveries"),
    ("review_rejects", "reviewed deliveries"),
    ("reviewer_repairs", "reviewed deliveries"),
];

/// The scored escaped-regression term, also read by the diff context.
pub(super) const ESCAPED_REGRESSIONS: &str = "escaped_regressions";

/// Minimum fleet row-task observations before a tier supplies reference evidence.
pub(super) const MIN_TIER_TASKS: usize = 30;

/// Measured-attempt coverage at which the covered-cohort cost per landed
/// task is reported, matching Agents Rank's `min_cost_coverage`.
pub(super) const MIN_COST_COVERAGE: f64 = 0.80;

pub(super) type Key = ModelEffortKey;

/// One implemented task's expected count per scored term, as its row's
/// expectation sums them: tier rates for every term but escaped
/// regressions, which take the size-adjusted expectation. A review term's
/// expectation is zero for a task without a review of the row's candidate.
pub(super) struct TaskExpectation<'a> {
    pub(super) task: &'a TaskFacts,
    pub(super) reviewed: bool,
    pub(super) expected: BTreeMap<&'static str, f64>,
    pub(super) escape_bucket: usize,
}

/// The implementer rows and, per row in the same order, each task's
/// expectations: the scorecard reads the rows, the model ranking the tasks.
pub(super) struct Evaluated<'a> {
    pub(super) rows: Vec<RowInput<'a>>,
    pub(super) tasks: Vec<Vec<TaskExpectation<'a>>>,
}

/// The location evidence retained by a regression site or review citation.
struct DefectLocation<'a> {
    path: &'a str,
    scope: DefectScope<'a>,
}

impl<'a> DefectLocation<'a> {
    fn parse(value: &'a str) -> Option<Self> {
        let (path, scope) = if let Some(symbol) = value.strip_prefix("symbol:") {
            let (path, identity) = symbol.split_once('#')?;
            let (name, kind) = identity.rsplit_once(':')?;
            if name.is_empty() || kind.is_empty() {
                return None;
            }
            (path, DefectScope::Symbol(identity))
        } else if let Some(path) = value.strip_prefix("dir:") {
            (path.trim_end_matches('/'), DefectScope::Directory)
        } else {
            let path = orbit_common::fs::selector::selector_path(value).map(|(path, _)| path)?;
            if let Some((path, lines)) = path.rsplit_once(':') {
                let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
                let (start, end) = (start.parse::<u32>().ok()?, end.parse::<u32>().ok()?);
                if start == 0 || end < start {
                    return None;
                }
                (path, DefectScope::Lines(start, end))
            } else {
                (path, DefectScope::File)
            }
        };
        (!path.is_empty()).then_some(Self { path, scope })
    }

    /// A coarse site intentionally covers its file/directory. Precise sites
    /// require comparable evidence; file equality cannot map a symbol to lines.
    fn covers_citation(&self, cited: &Self) -> bool {
        if matches!(self.scope, DefectScope::Directory) {
            return self.path == cited.path
                || (self.path == "." && !cited.path.starts_with('/'))
                || cited
                    .path
                    .strip_prefix(self.path)
                    .is_some_and(|rest| rest.starts_with('/'));
        }
        self.path == cited.path
            && match (&self.scope, &cited.scope) {
                (DefectScope::File, _) => true,
                (DefectScope::Symbol(site), DefectScope::Symbol(cited)) => site == cited,
                (DefectScope::Lines(start, end), DefectScope::Lines(other_start, other_end)) => {
                    start <= other_end && other_start <= end
                }
                _ => false,
            }
    }
}

enum DefectScope<'a> {
    File,
    Directory,
    Symbol(&'a str),
    Lines(u32, u32),
}

#[derive(Default)]
pub(super) struct Fleet {
    pub(super) units: usize,
    pub(super) reviewed_units: usize,
    pub(super) counts: BTreeMap<&'static str, f64>,
}

pub(super) fn is_implementer_review_term(key: &str) -> bool {
    REVIEW_TERM_UNITS.iter().any(|(term, _)| *term == key)
}

/// An attempt's row: its model and the recorded effort of its run's main
/// implementing invocation for `task`.
pub(super) fn key(facts: &AgentFacts, task: &TaskFacts, attempt: &Attempt) -> Key {
    key_with_source(facts, task, attempt).0
}

/// [`key`] and the source that decided the attempt's effort.
fn key_with_source(facts: &AgentFacts, task: &TaskFacts, attempt: &Attempt) -> (Key, EffortSource) {
    implementer_key_with_source(
        facts,
        attempt.runner.accounting_run_id(),
        &task.id,
        attempt.runner.model.as_deref(),
        attempt.runner.reported_effort.as_ref(),
        attempt.runner.crew.as_deref(),
    )
}

/// The shared implementer effort key and its source, using the attempt,
/// charge, or credit's own recorded identity and fallback data.
fn implementer_key_with_source(
    facts: &AgentFacts,
    run_id: Option<&str>,
    task_id: &str,
    model: Option<&str>,
    reported: Option<&RecordedEffort>,
    crew: Option<&str>,
) -> (Key, EffortSource) {
    let (effort, source) = main_effort_with_source(
        facts,
        MainInvocationUnit {
            run_id,
            activity: MainActivity::Implement,
            task_id: Some(task_id),
            model,
            activity_id: None,
            after: None,
            until: None,
            reported,
            crew,
        },
    );
    (model_effort_key(model, effort), source)
}

/// A charge's row, from the run it charges.
fn charge_key(facts: &AgentFacts, charge: &Charge) -> Key {
    implementer_key_with_source(
        facts,
        charge
            .accounting_run_id
            .as_deref()
            .or(charge.run_id.as_deref()),
        &charge.task_id,
        charge.model.as_deref(),
        charge.reported_effort.as_ref(),
        charge.crew.as_deref(),
    )
    .0
}

/// A credit's row, from the run it credits.
fn credit_key(facts: &AgentFacts, credit: &Credit) -> Key {
    implementer_key_with_source(
        facts,
        credit
            .accounting_run_id
            .as_deref()
            .or(credit.run_id.as_deref()),
        &credit.task_id,
        credit.model.as_deref(),
        credit.reported_effort.as_ref(),
        credit.crew.as_deref(),
    )
    .0
}

pub(super) fn tier(task: &TaskFacts) -> &'static str {
    task.complexity.map_or("unassessed", |tier| tier.as_str())
}

/// Whether an attempt counts as implementation in the window: it started
/// in the window, the task was not `no-diff-expected` work when the
/// attempt was admitted, and its run launched an implementer (or is not
/// proven not to have). The one filter the headline rows, the fleet
/// expectations and the by-type cells all share.
pub(super) fn counted(attempt: &Attempt, window: WindowBounds) -> bool {
    window.admits(attempt.start) && attempt.implements()
}

/// Each row's counted tasks whose execution `execution` admits: one task
/// per row, however many counted attempts that row started in the window.
pub(super) fn work_by_row(
    facts: &AgentFacts,
    window: WindowBounds,
    execution: ExecutionScope,
) -> BTreeMap<Key, Vec<&TaskFacts>> {
    let mut work: BTreeMap<Key, Vec<&TaskFacts>> = BTreeMap::new();
    for task in facts
        .tasks
        .iter()
        .filter(|task| execution.admits(task.execution))
    {
        let keys: BTreeSet<_> = task
            .attempts
            .iter()
            .filter(|a| counted(a, window))
            .map(|attempt| key(facts, task, attempt))
            .collect();
        for row in keys {
            work.entry(row).or_default().push(task);
        }
    }
    work
}

pub(super) fn implementer_rows(
    facts: &AgentFacts,
    window: WindowBounds,
    _min_support: usize,
    execution: ExecutionScope,
    _reviews: ReviewScope,
) -> Vec<RowInput<'_>> {
    evaluate_implementers(facts, window, execution).rows
}

pub(super) fn evaluate_implementers(
    facts: &AgentFacts,
    window: WindowBounds,
    execution: ExecutionScope,
) -> Evaluated<'_> {
    let work = work_by_row(facts, window, execution);
    let mut charges: BTreeMap<&str, Vec<&Charge>> = BTreeMap::new();
    let mut credits: BTreeMap<&str, Vec<&Credit>> = BTreeMap::new();
    for charge in &facts.charges {
        charges.entry(&charge.task_id).or_default().push(charge);
    }
    for credit in &facts.credits {
        credits.entry(&credit.task_id).or_default().push(credit);
    }
    let mut rows: Vec<_> = work
        .iter()
        .map(|(row, tasks)| row_input(facts, window, row.clone(), tasks, &charges, &credits))
        .collect();
    let expected_regressions = super::context::append_diff_context(facts, window, &work, &mut rows);
    let mut fleet: BTreeMap<&str, Fleet> = BTreeMap::new();
    for (row, tasks) in &work {
        for task in tasks {
            let stats = fleet.entry(tier(task)).or_default();
            stats.units += 1;
            stats.reviewed_units +=
                usize::from(first_implementer_review(facts, task, row, window).is_some());
        }
    }
    for row in &rows {
        for (term, tally) in &row.tallies {
            for (task, count) in tally.task_counts() {
                *fleet
                    .entry(tier(task))
                    .or_default()
                    .counts
                    .entry(term)
                    .or_default() += count;
            }
        }
    }
    let references = super::tier_reference::tier_references(&fleet);
    let mut per_task = Vec::with_capacity(rows.len());
    for ((row, (key, tasks)), regressions) in rows.iter_mut().zip(&work).zip(&expected_regressions)
    {
        let tiers: BTreeSet<_> = tasks.iter().map(|task| tier(task)).collect();
        row.stats.push(Stat {
            key: "tier_adjustments",
            label: "Sparse tier adjustments",
            value: json!(
                tiers
                    .iter()
                    .filter_map(|tier| references.adjustments.get(tier))
                    .collect::<Vec<_>>()
            ),
        });
        let expectations: Vec<TaskExpectation<'_>> = tasks
            .iter()
            .zip(regressions)
            .map(|(&task, escape)| {
                let reviewed = first_implementer_review(facts, task, key, window).is_some();
                let expected = TERMS
                    .iter()
                    .map(|term| {
                        // Regression risk follows change size, so escaped
                        // regressions take the size-adjusted expectation.
                        if term.key == ESCAPED_REGRESSIONS {
                            return (term.key, escape.expected);
                        }
                        if is_implementer_review_term(term.key) && !reviewed {
                            return (term.key, 0.0);
                        }
                        (term.key, references.rates[tier(task)][term.key])
                    })
                    .collect();
                TaskExpectation {
                    task,
                    reviewed,
                    expected,
                    escape_bucket: escape.bucket,
                }
            })
            .collect();
        row.expected = Some(
            TERMS
                .iter()
                .map(|term| {
                    let review_term = is_implementer_review_term(term.key);
                    let expected = compensated_sum(
                        expectations
                            .iter()
                            .filter(|task| !review_term || task.reviewed)
                            .map(|task| task.expected[term.key]),
                    );
                    (term.key, expected)
                })
                .collect(),
        );
        row.sample_units = sample_units(
            tasks.iter().map(|task| task.id.clone()),
            TERMS,
            &row.tallies,
        );
        let expectations_by_task: BTreeMap<&str, &TaskExpectation<'_>> = expectations
            .iter()
            .map(|task| (task.task.id.as_str(), task))
            .collect();
        for unit in &mut row.sample_units {
            if let Some(task) = expectations_by_task.get(unit.id.as_str()) {
                unit.expected.clone_from(&task.expected);
                unit.escape_bucket = Some(task.escape_bucket);
                if task.reviewed {
                    unit.denominator_terms
                        .extend(REVIEW_TERM_UNITS.iter().map(|(term, _)| (*term, 1)));
                }
            }
        }
        per_task.push(expectations);
    }
    Evaluated {
        rows,
        tasks: per_task,
    }
}

/// Compensated (Neumaier) sum so per-task expectations retain full `f64`
/// precision across large task counts when comparing with integer counts.
fn compensated_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut sum = 0.0;
    let mut compensation = 0.0;
    for value in values {
        let next = sum + value;
        compensation += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    sum + compensation
}

/// The implementer header's `execution_split`: per row (crew and model) with
/// a counted attempt in the window, whatever the selection's scope, its
/// tasks by derived execution mode, and the interactive tasks' outcomes
/// (landed, and regressed by any `regression_from` link), so interactive
/// work stays visible while the default counts leave it out.
pub(super) fn execution_header(
    facts: &AgentFacts,
    window: WindowBounds,
) -> serde_json::Map<String, Value> {
    #[derive(Default)]
    struct Split {
        crews: BTreeSet<String>,
        managed: usize,
        interactive: usize,
        unclassified: usize,
        interactive_landed: usize,
        interactive_regressed: usize,
    }
    let regressed: BTreeSet<&str> = facts
        .regressions
        .iter()
        .map(|link| link.culprit.as_str())
        .collect();
    let mut splits: BTreeMap<Key, Split> = BTreeMap::new();
    for task in &facts.tasks {
        let attempts: Vec<_> = task
            .attempts
            .iter()
            .filter(|a| counted(a, window))
            .collect();
        let keys: BTreeSet<_> = attempts
            .iter()
            .map(|attempt| key(facts, task, attempt))
            .collect();
        for row in keys {
            let split = splits.entry(row.clone()).or_default();
            for attempt in &attempts {
                if key(facts, task, attempt) == row
                    && let Some(crew) = &attempt.runner.crew
                {
                    split.crews.insert(crew.clone());
                }
            }
            match task.execution {
                ExecutionMode::Managed => split.managed += 1,
                ExecutionMode::Unclassified => split.unclassified += 1,
                ExecutionMode::Interactive => {
                    split.interactive += 1;
                    split.interactive_landed += usize::from(task.landed);
                    split.interactive_regressed +=
                        usize::from(regressed.contains(task.id.as_str()));
                }
            }
        }
    }
    let rows: Vec<Value> = splits
        .into_iter()
        .map(|((model, effort), split)| {
            json!({
                "crew": split.crews.first(),
                "crews": split.crews,
                "model": model,
                "reasoning_effort": effort,
                "effort_label": agent::effort::effort_label(&effort),
                "label": agent::effort::row_label(&model, &effort),
                "managed_tasks": split.managed,
                "interactive_tasks": split.interactive,
                "unclassified_tasks": split.unclassified,
                "interactive_landed": split.interactive_landed,
                "interactive_regressed": split.interactive_regressed,
            })
        })
        .collect();
    let mut header = serde_json::Map::new();
    header.insert("execution_split".into(), Value::Array(rows));
    header.insert("review_min_support".into(), json!(REVIEW_MIN_SUPPORT));
    header
}

/// A later accept cannot erase an earlier reject of this row's candidate.
pub(super) fn first_implementer_review<'a>(
    facts: &AgentFacts,
    task: &'a TaskFacts,
    row: &Key,
    window: WindowBounds,
) -> Option<&'a Review> {
    task.reviews.iter().find(|review| {
        task.attempt_at(review.at).is_some_and(|index| {
            let attempt = &task.attempts[index];
            counted(attempt, window) && key(facts, task, attempt) == *row
        })
    })
}

/// Whether a pre-landing review already charged the row for the defect a
/// regression link names: a `reject` or `accept_with_fixes` on the row's
/// candidate with a finding that cites or changed one of the link's sites.
/// That defect counts once, as the review's verdict. A link without sites
/// names no defect to match and always counts.
fn charged_by_pre_landing_review(
    facts: &AgentFacts,
    task: &TaskFacts,
    row: &Key,
    window: WindowBounds,
    sites: &[String],
) -> bool {
    let sites: Vec<_> = sites
        .iter()
        .filter_map(|site| DefectLocation::parse(site))
        .collect();
    if sites.is_empty() {
        return false;
    }
    task.reviews
        .iter()
        .filter(|review| match review.verdict {
            ReviewVerdict::Reject => !review.false_reject(),
            ReviewVerdict::AcceptWithFixes => true,
            ReviewVerdict::Accept | ReviewVerdict::Incomplete => false,
        })
        .filter(|review| {
            task.attempt_at(review.at).is_some_and(|index| {
                let attempt = &task.attempts[index];
                counted(attempt, window) && key(facts, task, attempt) == *row
            })
        })
        .flat_map(|review| &review.findings)
        .flat_map(|finding| &finding.paths)
        .filter_map(|cited| DefectLocation::parse(cited))
        .any(|cited| sites.iter().any(|site| site.covers_citation(&cited)))
}

/// The scored term tallies of one row (or one cell's task subset).
pub(super) fn compute_tallies<'a>(
    facts: &AgentFacts,
    row: &Key,
    tasks: &[&'a TaskFacts],
    charges: &BTreeMap<&str, Vec<&Charge>>,
    credits: &BTreeMap<&str, Vec<&Credit>>,
    window: WindowBounds,
) -> BTreeMap<&'static str, Tally<'a>> {
    let mut tallies: BTreeMap<&'static str, Tally<'a>> = BTreeMap::new();
    for &task in tasks {
        if let Some(review) = first_implementer_review(facts, task, row, window)
            && review.verdict == ReviewVerdict::Accept
        {
            tallies.entry("first_pass_accepts").or_default().add(
                task,
                &task.id,
                1.0,
                Some(Occurrence {
                    at: review.at,
                    detail: "first review accepted the candidate".into(),
                    run_id: task
                        .attempt_at(review.at)
                        .and_then(|index| task.attempts[index].runner.run_id.clone()),
                }),
            );
        }
        if credits
            .get(task.id.as_str())
            .into_iter()
            .flatten()
            .any(|credit| window.admits(credit.anchor) && credit_key(facts, credit) == *row)
        {
            tallies
                .entry("weighted_landed")
                .or_default()
                .add(task, &task.id, 1.0, None);
        }
        for charge in charges
            .get(task.id.as_str())
            .into_iter()
            .flatten()
            .filter(|charge| {
                window.admits(charge.anchor)
                    && charge.owner == Owner::Role(AgentRole::Implementers)
                    && charge_key(facts, charge) == *row
            })
        {
            let term = match charge.problem {
                Problem::ReviewReject => "review_rejects",
                Problem::ReviewFixes => "reviewer_repairs",
                Problem::Regression
                    if charged_by_pre_landing_review(facts, task, row, window, &charge.sites) =>
                {
                    continue;
                }
                Problem::Regression => ESCAPED_REGRESSIONS,
                problem if problem.is_rework() => "crew_rework",
                _ => continue,
            };
            tallies.entry(term).or_default().add(
                task,
                &task.id,
                charge.severity_weight(),
                Some(Occurrence {
                    at: charge.at,
                    detail: charge.detail.clone(),
                    run_id: charge.run_id.clone(),
                }),
            );
        }
    }
    tallies
}

fn row_input<'a>(
    facts: &AgentFacts,
    window: WindowBounds,
    row: Key,
    tasks: &[&'a TaskFacts],
    charges: &BTreeMap<&str, Vec<&Charge>>,
    credits: &BTreeMap<&str, Vec<&Credit>>,
) -> RowInput<'a> {
    let tallies = compute_tallies(facts, &row, tasks, charges, credits, window);
    // Review coverage determines the review terms' population, including
    // the tier mix of their expectations, rather than credit or penalty.
    let reviewed_units = tasks
        .iter()
        .filter(|task| first_implementer_review(facts, task, &row, window).is_some())
        .count();
    let mut tiers: BTreeMap<&str, usize> = BTreeMap::new();
    let mut durations = Vec::new();
    let mut covered_run_ids = BTreeSet::new();
    let mut runs_without_model = 0;
    // Cost coverage over the same counted attempts the cost calculation
    // walks, attempt by attempt rather than by distinct run: a run shared
    // by two attempts covers both. Display only; it never enters tallies,
    // denominators or scores. Cost and run time count managed tasks only,
    // whatever the scope: an interactive session records neither, so its
    // tasks would only read as missing runs.
    //
    // `cost_per_weighted_landed` is reported over the covered cohort when
    // measured attempts reach `MIN_COST_COVERAGE` (0.80, matching Agents
    // Rank's `min_cost_coverage`): the spend of fully covered tasks
    // (landed or not, so rework by this row still counts) divided by the
    // covered landed tasks among them. A task is covered when it has at
    // least one counted attempt in this row and every such attempt has a
    // priced run. Dividing covered spend by covered landed tasks keeps
    // unmeasured landed tasks out of the denominator, so their missing
    // spend cannot understate the average; below the threshold, or with
    // no covered landed task, the cost stays null while `cost_coverage`
    // still reports the attempt counts.
    let mut cost_attempts = 0usize;
    let mut cost_measured_attempts = 0usize;
    let mut cost_unpriced_attempts = 0usize;
    let mut cost_missing_run_attempts = 0usize;
    let mut covered_landed = 0usize;
    for &task in tasks {
        *tiers.entry(tier(task)).or_default() += 1;
        if task.execution != ExecutionMode::Managed {
            continue;
        }
        let landed = tallies
            .get("weighted_landed")
            .is_some_and(|tally| tally.task_counts().any(|(landed, _)| landed.id == task.id));
        let mut task_attempts = 0usize;
        let mut task_measured = true;
        let mut task_run_ids = BTreeSet::new();
        for attempt in task
            .attempts
            .iter()
            .filter(|a| counted(a, window) && key(facts, task, a) == row)
        {
            runs_without_model += usize::from(attempt.runner.model.is_none());
            if let Some(end) = attempt.end {
                durations.push((end - attempt.start).num_milliseconds().max(0) as f64 / 1000.0);
            }
            task_attempts += 1;
            cost_attempts += 1;
            match attempt.runner.accounting_run_id() {
                Some(id) => {
                    task_run_ids.insert(id);
                    match facts.run_costs.get(id) {
                        Some(Some(_)) => cost_measured_attempts += 1,
                        Some(None) => {
                            cost_unpriced_attempts += 1;
                            task_measured = false;
                        }
                        None => {
                            cost_missing_run_attempts += 1;
                            task_measured = false;
                        }
                    }
                }
                None => {
                    cost_missing_run_attempts += 1;
                    task_measured = false;
                }
            }
        }
        if task_attempts > 0 && task_measured {
            covered_run_ids.extend(task_run_ids);
            covered_landed += usize::from(landed);
        }
    }
    let coverage_meets_threshold = cost_attempts > 0
        && cost_measured_attempts as f64 / cost_attempts as f64 >= MIN_COST_COVERAGE;
    let cost = (coverage_meets_threshold && covered_landed > 0).then(|| {
        // Every covered run is priced by construction; a missing entry
        // contributes nothing rather than suppressing the cohort average.
        let covered_spend: f64 = covered_run_ids
            .iter()
            .filter_map(|id| facts.run_costs.get(*id).copied().flatten())
            .sum();
        covered_spend / covered_landed as f64
    });
    let median = statistics::median(&mut durations);
    let denominators = REVIEW_TERM_UNITS
        .iter()
        .map(|(key, _)| {
            (
                *key,
                Denominator {
                    units: reviewed_units,
                    // Zero reviews is unmeasured, not a provisional estimate or
                    // a measured zero. Fewer than the minimum support is
                    // provisional: rated and shown, left out of the raw score.
                    min_support: if reviewed_units > 0 {
                        REVIEW_MIN_SUPPORT
                    } else {
                        0
                    },
                    withheld: None,
                },
            )
        })
        .collect();
    let crew = crews_of(facts, window, &row, tasks)
        .first()
        .cloned()
        .unwrap_or_else(|| CREW_UNKNOWN.to_string());
    let crews = crews_of(facts, window, &row, tasks);
    let effort_sources = effort_sources_of(facts, window, &row, tasks);

    RowInput {
        crew,
        crews,
        model: row.0,
        effort: row.1,
        units: tasks.len(),
        effort_sources,
        runs_without_model,
        provisional: None,
        tallies,
        stats: vec![
            stat(
                "cost_per_weighted_landed",
                "Cost per landed task (USD)",
                cost.map(|cost| json!(cost)).unwrap_or(Value::Null),
            ),
            stat(
                "cost_coverage",
                "Cost coverage (counted attempts)",
                json!(format!(
                    "{cost_measured_attempts} measured · {cost_unpriced_attempts} unpriced · {cost_missing_run_attempts} missing telemetry of {cost_attempts} counted attempts"
                )),
            ),
            stat(
                "cost_coverage_attempts",
                "Cost coverage denominator (counted attempts)",
                json!(cost_attempts),
            ),
            stat(
                "cost_measured_attempts",
                "Cost measured attempts",
                json!(cost_measured_attempts),
            ),
            stat(
                "cost_unpriced_attempts",
                "Cost unpriced attempts",
                json!(cost_unpriced_attempts),
            ),
            stat(
                "cost_missing_run_attempts",
                "Cost missing-telemetry attempts",
                json!(cost_missing_run_attempts),
            ),
            stat(
                "median_run_seconds",
                "Median completed run (seconds)",
                median.map(number).unwrap_or(Value::Null),
            ),
            stat(
                "tasks_by_tier",
                "Tasks by tier",
                json!(
                    tiers
                        .iter()
                        .map(|(tier, counts)| format!("{tier}: {counts}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        ],
        escaped_regressions_support: None,
        expected: None,
        denominators,
        sample_units: Vec::new(),
        exposure_units: Vec::new(),
        peer_resample: None,
        reviewed_units: Some(reviewed_units),
        unjudged: false,
    }
}

/// The crews whose counted attempts on `tasks` fall in `row`, sorted.
pub(super) fn crews_of(
    facts: &AgentFacts,
    window: WindowBounds,
    row: &Key,
    tasks: &[&TaskFacts],
) -> Vec<String> {
    let mut crews = BTreeSet::new();
    for task in tasks {
        for attempt in task
            .attempts
            .iter()
            .filter(|attempt| counted(attempt, window) && &key(facts, task, attempt) == row)
        {
            if let Some(crew) = &attempt.runner.crew {
                crews.insert(crew.clone());
            }
        }
    }
    crews.into_iter().collect()
}

/// The dispatch identity the crew-label fallback gives each implementation
/// run whose attempt has no recorded effort but whose recorded crew label is
/// a `<crew>@<effort>` reference, by run id [ORB-24150]. The model ranking's
/// effort split counts that run's identity-less invocations under it, so the
/// split and the scorecard rows agree.
pub(in crate::app::agent) fn crew_label_run_identities(
    facts: &AgentFacts,
) -> std::collections::HashMap<String, orbit_types::telemetry::AgentExecutionIdentity> {
    let mut identities = std::collections::HashMap::new();
    for task in &facts.tasks {
        for attempt in &task.attempts {
            let (Some(run_id), Some(crew)) =
                (attempt.runner.accounting_run_id(), &attempt.runner.crew)
            else {
                continue;
            };
            let ((_, effort), source) = key_with_source(facts, task, attempt);
            if source != EffortSource::CrewLabel {
                continue;
            }
            let Some(effort) = effort.and_then(|effort| effort.parse().ok()) else {
                continue;
            };
            identities.insert(
                run_id.to_string(),
                orbit_types::telemetry::AgentExecutionIdentity {
                    crew: Some(crew.clone()),
                    reasoning_effort: Some(effort),
                },
            );
        }
    }
    identities
}

/// The row's tasks by the source that decided the effort of their latest
/// counted attempt in the row.
fn effort_sources_of(
    facts: &AgentFacts,
    window: WindowBounds,
    row: &Key,
    tasks: &[&TaskFacts],
) -> BTreeMap<&'static str, usize> {
    let mut sources = BTreeMap::new();
    for task in tasks {
        let source = task
            .attempts
            .iter()
            .rev()
            .filter(|attempt| counted(attempt, window))
            .map(|attempt| key_with_source(facts, task, attempt))
            .find(|(key, _)| key == row)
            .map(|(_, source)| source);
        if let Some(source) = source {
            *sources.entry(source.as_str()).or_default() += 1;
        }
    }
    sources
}

pub(super) fn stat(key: &'static str, label: &'static str, value: Value) -> Stat {
    Stat { key, label, value }
}

/// The tags in force when a task's counted work was admitted (its earliest
/// counted attempt in the window), so a tag added after an attempt started
/// cannot reclassify work already scored.
pub(super) fn admitted_tags(task: &TaskFacts, window: WindowBounds) -> &[String] {
    task.attempts
        .iter()
        .filter(|a| counted(a, window))
        .min_by_key(|a| a.start)
        .map_or(&task.tags, |a| &a.tags)
}

/// The currently configured type of a task, classified as the by-type
/// cells classify it.
pub(super) fn configured_type(
    task: &TaskFacts,
    window: WindowBounds,
    types: &[TaskTypeDefinition],
) -> String {
    classify_task_type(types, admitted_tags(task, window), &task.context_files).to_string()
}

/// The top-level path prefixes of a task's context-file selectors: the
/// first path component of each named path, deduplicated and sorted.
pub(super) fn path_prefixes(task: &TaskFacts) -> Vec<String> {
    let mut prefixes = BTreeSet::new();
    for selector in &task.context_files {
        if let Some(path) =
            orbit_common::fs::selector::selector_path(selector).map(|(path, _)| path)
            && let Some(first) = path.split('/').find(|part| !part.is_empty())
        {
            prefixes.insert(first.to_string());
        }
    }
    prefixes.into_iter().collect()
}
