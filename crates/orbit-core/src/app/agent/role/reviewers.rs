//! Reviewers: the crew and model of the review gate attempts, and of the
//! review jobs that file findings as tasks. Each settled review is one unit,
//! and so is each review job attempt that filed a finding. A reviewer earns
//! only for verdicts that turned out right: findings and fixes that held.
//! Its problems are the ones the one-owner rule gives reviewers. The accept
//! rate, the reject rate and the number of findings are shown, never scored.
//!
//! A gate review within the miss lookback is provisional: a `review_missed`
//! regression filed later still lowers the row that accepted the work.
//!
//! A filed finding is judged by finding verification's verdict, else by its
//! task's outcome: a landed task held, and a task dropped without landing is
//! neutral, since no typed record says why it was dropped. A row none of
//! whose units is judged (no gate settlement, and no filed finding with a
//! verdict or a terminal task) is unjudged: no score, no rank.

use chrono::{DateTime, Duration, Utc};
use orbit_types::task::{DefectSeverity, TaskComplexity};
use orbit_types::workflow::ReviewVerdict;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::RoleSpec;
use crate::app::agent::CREW_UNKNOWN;
use crate::app::agent::attribution::Owner;
use crate::app::agent::effort::{
    MainActivity, MainInvocationUnit, ModelEffortKey, main_effort_with_source,
    main_invocation_effort, model_effort_key,
};
use crate::app::agent::fact::{
    Finding, FindingState, RejectOutcome, Review, TaskFacts, filing_attempt,
};
use crate::app::agent::score::{Occurrence, RowInput, Stat, Tally, Term, number, sample_units};
use crate::app::agent::{
    AgentFacts, AgentRole, ExecutionScope, Problem, ReviewScope, WindowBounds,
};
use crate::app::task::FindingVerdict;
use crate::unit::statistics;

pub(super) const ROLE: RoleSpec = RoleSpec {
    unit: "settled reviews",
    terms: TERMS,
    term_units: &[],
    rows: Some(rows),
    header: None,
};

/// How long after a review a `review_missed` regression is still expected;
/// a gate review at or after the cutoff is provisional.
const MISS_LOOKBACK_DAYS: i64 = 14;

/// Accept-rate points above peers on the same tiers that tag a row
/// `accepts often`.
const ACCEPTS_OFTEN_POINTS: f64 = 10.0;

const TERMS: &[Term] = &[
    Term {
        key: "findings_held",
        label: "Findings that held",
        weight: 1.0,
        definition: "Findings repaired by the reviewer whose fixes passed owner revalidation, open findings on a reject whose next implementation run changed a path the finding cites, and findings a review job filed that finding verification CONFIRMED or, with no verification verdict, whose task landed; each weighted by severity: critical 8, high 4, medium 2, low 1, nit 0.25. A CONFIRMED finding scores at the severity verification rated; an unverified landed finding at the highest severity rated on its own regression_from links, else low; a review gate finding at the reviewer's own. A filed finding whose task is still open is not judged yet.",
        group: "credit",
    },
    Term {
        key: "fixes_held",
        label: "Fixes that held",
        weight: 1.0,
        definition: "accept_with_fixes verdicts whose fixes passed owner revalidation and whose task has no regression with escape review_missed.",
        group: "credit",
    },
    Term {
        key: "rejected_findings",
        label: "Rejected findings",
        weight: -1.0,
        definition: "Findings closed by an authorized decision (Disposed), and findings a review job filed as tasks that finding verification REJECTED. A filed finding whose task was rejected or archived without landing and without a verification verdict costs nothing: task records carry no typed reason that tells a wrong finding from a duplicate, won't-fix or superseded one, so every such drop is neutral.",
        group: "problem",
    },
    Term {
        key: "false_rejects",
        label: "False rejects",
        weight: -2.0,
        definition: "reject verdicts where the next implementation run changed none of the open findings' cited paths and the next review accepted. A false reject counts here instead of against the implementer.",
        group: "problem",
    },
    Term {
        key: "failed_fixes",
        label: "Failed fixes",
        weight: -1.0,
        definition: "Reviewer fixes that failed owner revalidation and were escalated.",
        group: "problem",
    },
    Term {
        key: "missed_regressions",
        label: "Missed regressions",
        weight: -2.0,
        definition: "Regressions with escape review_missed against tasks the row's review accepted, whenever filed, each weighted by the link's severity: critical 8, high 4, medium 2, low 1, nit 0.25, so one costs -16 to -0.5.",
        group: "problem",
    },
    Term {
        key: "incomplete_reviews",
        label: "Incomplete reviews",
        weight: -0.5,
        definition: "incomplete verdicts whose block the run failure classification does not name as infrastructure.",
        group: "problem",
    },
];

/// How one review turned out, as the role panel splits a row's reviews.
#[derive(Debug, Clone, Copy)]
enum Outcome {
    /// Accepted as implemented, with no `review_missed` regression.
    HeldUp,
    /// A finding or fix that held, or a review job finding CONFIRMED or,
    /// unverified, landed.
    Caught,
    /// A false reject, or a review job none of whose findings held and at
    /// least one of which verification REJECTED.
    FalseAlarm,
    /// Accepted work that a `review_missed` regression came back to.
    Missed,
    /// Not judged yet, incomplete, fixes that failed revalidation, or a
    /// review job whose findings were dropped without a verdict.
    Unresolved,
}

impl Outcome {
    const ALL: [Outcome; 5] = [
        Outcome::HeldUp,
        Outcome::Caught,
        Outcome::FalseAlarm,
        Outcome::Missed,
        Outcome::Unresolved,
    ];

    fn stat(self) -> (&'static str, &'static str) {
        match self {
            Outcome::HeldUp => ("outcome_held_up", "Accepted and held up"),
            Outcome::Caught => ("outcome_caught", "Caught a real problem"),
            Outcome::FalseAlarm => ("outcome_false_alarm", "False alarm"),
            Outcome::Missed => ("outcome_missed", "Missed a regression"),
            Outcome::Unresolved => (
                "outcome_unresolved",
                "Unresolved (not judged yet, incomplete, failed fixes or findings dropped unverified)",
            ),
        }
    }
}

/// One row's reviews in the window while they are read.
#[derive(Default)]
struct Row<'a> {
    units: usize,
    unit_ids: BTreeSet<String>,
    /// Whether any unit has been judged: a gate settlement, a filed finding
    /// with a verdict or a terminal task, or a charge.
    judged: bool,
    provisional: usize,
    without_model: usize,
    review_jobs: usize,
    tallies: BTreeMap<&'static str, Tally<'a>>,
    crews: BTreeSet<String>,
    /// The row's units by the source that decided their effort.
    effort_sources: BTreeMap<&'static str, usize>,
    outcomes: BTreeMap<&'static str, usize>,
    /// Each review gate settlement's tier and whether its verdict passed.
    verdicts: Vec<(&'static str, bool)>,
    seconds: Vec<u64>,
}

impl<'a> Row<'a> {
    fn unit(&mut self, id: String, model: Option<&str>, provisional: bool) {
        if !self.unit_ids.insert(id) {
            return;
        }
        self.units += 1;
        if provisional {
            self.provisional += 1;
        }
        if model.is_none() {
            self.without_model += 1;
        }
    }

    fn add(
        &mut self,
        key: &'static str,
        task: &'a TaskFacts,
        unit: &str,
        count: f64,
        occurrence: Occurrence,
    ) {
        self.tallies
            .entry(key)
            .or_default()
            .add(task, unit, count, Some(occurrence));
    }

    fn outcome(&mut self, outcome: Outcome) {
        *self.outcomes.entry(outcome.stat().0).or_default() += 1;
    }
}

/// Each row's passed and total review gate settlements on one tier.
type TierCounts<'k> = BTreeMap<&'k ModelEffortKey, (usize, usize)>;

/// Every row's review gate verdicts by tier, to compare a row's accept rate
/// with the other reviewers' on the same tiers.
struct PeerRates<'k> {
    tiers: BTreeMap<&'static str, TierCounts<'k>>,
}

impl<'k> PeerRates<'k> {
    fn new(rows: &'k BTreeMap<ModelEffortKey, Row<'_>>) -> Self {
        let mut tiers: BTreeMap<&'static str, TierCounts<'k>> = BTreeMap::new();
        for (key, row) in rows {
            for (tier, passed) in &row.verdicts {
                let entry = tiers.entry(tier).or_default().entry(key).or_default();
                entry.0 += usize::from(*passed);
                entry.1 += 1;
            }
        }
        Self { tiers }
    }

    fn compare(
        &self,
        key: &ModelEffortKey,
        verdicts: &[(&'static str, bool)],
    ) -> Option<PeerComparison> {
        let (mut compared, mut passed, mut expected) = (0.0, 0.0, 0.0);
        for (tier, accepted) in verdicts {
            let (peer_passed, peer_total) = self
                .tiers
                .get(tier)
                .into_iter()
                .flatten()
                .filter(|(other, _)| **other != key)
                .fold((0, 0), |(p, t), (_, (passed, total))| {
                    (p + passed, t + total)
                });
            if peer_total == 0 {
                continue;
            }
            compared += 1.0;
            passed += f64::from(u8::from(*accepted));
            expected += peer_passed as f64 / peer_total as f64;
        }
        (compared > 0.0).then(|| PeerComparison {
            expected: expected / compared,
            observed: passed / compared,
        })
    }
}

/// A row's accept rate against its peers': the rate the other reviewers
/// would have had on the row's own tier mix, over the reviews whose tier any
/// peer reviewed.
struct PeerComparison {
    expected: f64,
    observed: f64,
}

/// One row per reviewer crew and model with a review settled, or a review
/// job attempt started, in the window. `scope` keeps gate settlements, review
/// jobs or both, with the charges each can carry: a rejected finding belongs
/// to a review job, every other charge to a gate review.
fn rows(
    facts: &AgentFacts,
    window: WindowBounds,
    _min_support: usize,
    _execution: ExecutionScope,
    scope: ReviewScope,
) -> Vec<RowInput<'_>> {
    let lookback = facts.computed_at - Duration::days(MISS_LOOKBACK_DAYS);
    let by_id: HashMap<&str, &TaskFacts> = facts
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect();
    // Missed regressions by the review they are charged to: its task and
    // settlement time.
    let mut missed: HashMap<(&str, DateTime<Utc>), usize> = HashMap::new();
    for charge in &facts.charges {
        if charge.problem == Problem::Regression
            && charge.owner == Owner::Role(AgentRole::Reviewers)
        {
            *missed
                .entry((charge.task_id.as_str(), charge.anchor))
                .or_default() += 1;
        }
    }

    let mut rows: BTreeMap<ModelEffortKey, Row<'_>> = BTreeMap::new();
    for task in facts.tasks.iter().filter(|_| scope.gate()) {
        for review in task
            .reviews
            .iter()
            .filter(|review| window.admits(review.at))
        {
            let runner = &review.reviewer;
            let run_id = task
                .attempt_at(review.at)
                .and_then(|index| task.attempts[index].runner.run_id.clone());
            let accounting_run_id = task
                .attempt_at(review.at)
                .and_then(|index| task.attempts[index].runner.accounting_run_id.as_deref());
            let (effort, source) = main_effort_with_source(
                facts,
                MainInvocationUnit {
                    run_id: accounting_run_id.or(run_id.as_deref()),
                    activity: MainActivity::Review,
                    task_id: Some(&task.id),
                    model: runner.model.as_deref(),
                    activity_id: review.activity_id.as_deref(),
                    after: task
                        .reviews
                        .iter()
                        .filter(|earlier| earlier.at < review.at)
                        .map(|earlier| earlier.at)
                        .max(),
                    until: Some(review.at),
                    reported: None,
                    crew: runner.crew.as_deref(),
                },
            );
            let row = rows
                .entry(model_effort_key(runner.model.as_deref(), effort))
                .or_default();
            if let Some(crew) = &runner.crew {
                row.crews.insert(crew.clone());
            }
            *row.effort_sources.entry(source.as_str()).or_default() += 1;
            let unit_id = review_unit_id(&task.id, &review.attempt_id);
            row.unit(
                unit_id.clone(),
                runner.model.as_deref(),
                review.at >= lookback,
            );
            row.judged = true;
            row.verdicts
                .push((tier(task.complexity), review.verdict.passed()));
            row.seconds.extend(review.seconds);
            let occurrence = |detail: String| Occurrence {
                at: review.at,
                detail: format!("review attempt {}: {detail}", review.attempt_id),
                run_id: run_id.clone(),
            };
            let held = held_findings(review);
            for finding in &held {
                row.add(
                    "findings_held",
                    task,
                    &unit_id,
                    severity_weight(&finding.severity),
                    occurrence(finding.line.clone()),
                );
            }
            let missed = missed.contains_key(&(task.id.as_str(), review.at));
            let fixes_held =
                review.verdict == ReviewVerdict::AcceptWithFixes && !review.fix_failed && !missed;
            if fixes_held {
                row.add(
                    "fixes_held",
                    task,
                    &unit_id,
                    1.0,
                    occurrence("fixes passed owner revalidation".to_string()),
                );
            }
            row.outcome(if review.verdict.passed() && missed {
                Outcome::Missed
            } else if review.false_reject() {
                Outcome::FalseAlarm
            } else if !held.is_empty() || fixes_held {
                Outcome::Caught
            } else if review.verdict == ReviewVerdict::Accept {
                Outcome::HeldUp
            } else {
                Outcome::Unresolved
            });
        }
    }

    // Review jobs count through their filed findings: one unit per attempt
    // that filed any.
    let mut jobs: BTreeMap<(&str, usize), Vec<&TaskFacts>> = BTreeMap::new();
    for task in facts
        .tasks
        .iter()
        .filter(|task| scope.sweep() && task.filed.is_some())
    {
        if let Some((filer, index)) = filing_attempt(&by_id, task) {
            jobs.entry((filer.id.as_str(), index))
                .or_default()
                .push(task);
        }
    }
    for ((filer, index), findings) in jobs {
        let attempt = &by_id[filer].attempts[index];
        if !window.admits(attempt.start) {
            continue;
        }
        let runner = &attempt.runner;
        // The filing task itself ran as a task executor, so its filing
        // unit counts under that executor invocation; a gate review in
        // the same run is an independent reviewer's work.
        let (effort, source) = main_effort_with_source(
            facts,
            MainInvocationUnit {
                run_id: runner
                    .accounting_run_id
                    .as_deref()
                    .or(runner.run_id.as_deref()),
                activity: MainActivity::ReviewJob,
                task_id: Some(filer),
                model: runner.model.as_deref(),
                activity_id: None,
                after: None,
                until: None,
                reported: runner.reported_effort.as_ref(),
                crew: runner.crew.as_deref(),
            },
        );
        let row = rows
            .entry(model_effort_key(runner.model.as_deref(), effort))
            .or_default();
        if let Some(crew) = &runner.crew {
            row.crews.insert(crew.clone());
        }
        *row.effort_sources.entry(source.as_str()).or_default() += 1;
        let unit_id = review_job_unit_id(filer, index);
        row.unit(unit_id.clone(), runner.model.as_deref(), false);
        row.review_jobs += 1;
        let (mut held, mut rejected) = (0, 0);
        for task in findings {
            let Some(filed) = task.filed.as_ref() else {
                continue;
            };
            // A verdict wins; without one, the task's outcome judges it.
            let (weight, at, detail) = match filed.verdict {
                Some((FindingVerdict::Confirmed, at, severity)) => (
                    severity_or_low(severity),
                    at,
                    format!("finding verification CONFIRMED a finding {filer} filed"),
                ),
                Some((FindingVerdict::Rejected, _, _)) => {
                    // Charged as a rejected finding by attribution.
                    row.judged = true;
                    rejected += 1;
                    continue;
                }
                None if task.landed => (
                    severity_or_low(filed.severity),
                    task.landed_at.unwrap_or(task.created_at),
                    format!(
                        "a finding {filer} filed landed without a verification verdict, at {} severity",
                        filed.severity.unwrap_or(DefectSeverity::Low).as_str()
                    ),
                ),
                None => {
                    // Dropped is judged but neutral; open is not judged yet.
                    row.judged |= task.dropped;
                    continue;
                }
            };
            row.judged = true;
            held += 1;
            row.add(
                "findings_held",
                task,
                &unit_id,
                weight,
                Occurrence {
                    at,
                    detail,
                    run_id: runner.run_id.clone(),
                },
            );
        }
        row.outcome(match (held, rejected) {
            (1.., _) => Outcome::Caught,
            (0, 1..) => Outcome::FalseAlarm,
            _ => Outcome::Unresolved,
        });
    }

    for charge in facts.charges.iter().filter(|charge| {
        charge.owner == Owner::Role(AgentRole::Reviewers)
            && window.admits(charge.anchor)
            && if charge.problem == Problem::RejectedFinding {
                scope.sweep()
            } else {
                scope.gate()
            }
    }) {
        let key = match charge.problem {
            Problem::DisposedFinding | Problem::RejectedFinding => "rejected_findings",
            Problem::FalseReject => "false_rejects",
            Problem::FailedFix => "failed_fixes",
            Problem::Regression => "missed_regressions",
            Problem::IncompleteReview => "incomplete_reviews",
            _ => continue,
        };
        let Some(task) = by_id.get(charge.task_id.as_str()) else {
            continue;
        };
        // A rejected finding's penalty shares the filing unit's executor
        // population; every other charge is a gate reviewer's own work.
        let activity = match charge.problem {
            Problem::RejectedFinding => MainActivity::ReviewJob,
            _ => MainActivity::Review,
        };
        let effort = main_invocation_effort(
            facts,
            MainInvocationUnit {
                run_id: charge
                    .accounting_run_id
                    .as_deref()
                    .or(charge.run_id.as_deref()),
                activity,
                task_id: Some(&charge.task_id),
                model: charge.model.as_deref(),
                activity_id: charge.activity_id.as_deref(),
                after: charge.after,
                until: charge
                    .activity_id
                    .as_ref()
                    .filter(|_| matches!(activity, MainActivity::Review))
                    .map(|_| charge.anchor),
                reported: charge.reported_effort.as_ref(),
                crew: charge.crew.as_deref(),
            },
        );
        let row = rows
            .entry(model_effort_key(charge.model.as_deref(), effort))
            .or_default();
        if let Some(crew) = &charge.crew {
            row.crews.insert(crew.clone());
        }
        row.judged = true;
        let unit_id = if matches!(activity, MainActivity::ReviewJob) {
            filing_attempt(&by_id, task)
                .map(|(filer, index)| review_job_unit_id(&filer.id, index))
                .unwrap_or_else(|| review_job_unit_id(&charge.task_id, usize::MAX))
        } else {
            let review = task
                .reviews
                .iter()
                .find(|review| {
                    review.at == charge.anchor && review.activity_id == charge.activity_id
                })
                .or_else(|| {
                    task.reviews
                        .iter()
                        .find(|review| review.at == charge.anchor)
                });
            review.map_or_else(
                || review_unit_id(&charge.task_id, &charge.anchor.to_rfc3339()),
                |review| review_unit_id(&charge.task_id, &review.attempt_id),
            )
        };
        row.add(
            key,
            task,
            &unit_id,
            charge.severity_weight(),
            Occurrence {
                at: charge.at,
                detail: format!("{}: {}", charge.problem.as_str(), charge.detail),
                run_id: charge.run_id.clone(),
            },
        );
    }

    let peers = PeerRates::new(&rows);
    let comparisons: Vec<_> = rows
        .iter()
        .map(|(key, row)| peers.compare(key, &row.verdicts))
        .collect();
    rows.into_iter()
        .zip(comparisons)
        .map(|((key, row), peers)| {
            let stats = stats(&row, peers);
            let crews: Vec<String> = row.crews.iter().cloned().collect();
            let sample_units = sample_units(row.unit_ids.iter().cloned(), TERMS, &row.tallies);
            RowInput {
                crew: crews
                    .first()
                    .cloned()
                    .unwrap_or_else(|| CREW_UNKNOWN.to_string()),
                crews,
                model: key.0,
                effort: key.1,
                units: row.units,
                effort_sources: row.effort_sources,
                runs_without_model: row.without_model,
                provisional: Some(row.provisional),
                tallies: row.tallies,
                stats,
                escaped_regressions_support: None,
                expected: None,
                denominators: BTreeMap::new(),
                sample_units,
                exposure_units: Vec::new(),
                peer_resample: None,
                reviewed_units: None,
                unjudged: !row.judged,
            }
        })
        .collect()
}

fn review_unit_id(task_id: &str, attempt_id: &str) -> String {
    format!("review:{task_id}:{attempt_id}")
}

fn review_job_unit_id(filer_id: &str, attempt_index: usize) -> String {
    format!("review-job:{filer_id}:{attempt_index}")
}

/// The findings of `review` that held: fixes that passed owner revalidation,
/// and open findings on a `reject` whose next run changed a path they cite.
fn held_findings(review: &Review) -> Vec<&Finding> {
    match (review.verdict, &review.outcome) {
        (ReviewVerdict::AcceptWithFixes, _) if !review.fix_failed => review
            .findings
            .iter()
            .filter(|finding| finding.state == FindingState::Fixed)
            .collect(),
        (ReviewVerdict::Reject, RejectOutcome::Judged { changed, .. }) => review
            .open()
            .filter(|finding| finding.paths.iter().any(|path| changed.contains(path)))
            .collect(),
        _ => Vec::new(),
    }
}

/// The weight of a review gate finding's severity; a value off the scale
/// weighs 1.
fn severity_weight(severity: &str) -> f64 {
    DefectSeverity::parse(severity).map_or(1.0, DefectSeverity::weight)
}

/// The weight of a filed finding that held at its recorded severity: the one
/// verification rated, else the one rated on its own links; without one it
/// weighs as `low`.
fn severity_or_low(severity: Option<DefectSeverity>) -> f64 {
    severity.unwrap_or(DefectSeverity::Low).weight()
}

fn tier(complexity: Option<TaskComplexity>) -> &'static str {
    complexity.map_or("unassessed", TaskComplexity::as_str)
}

/// The row's shown-not-scored context: its review counts, accept rate
/// against peers, verdict outcomes and median review time.
fn stats(row: &Row<'_>, peers: Option<PeerComparison>) -> Vec<Stat> {
    let gate = row.verdicts.len();
    let accepted = row.verdicts.iter().filter(|(_, passed)| *passed).count();
    let percent = |rate: f64| number(rate * 100.0);
    let mut stats = vec![
        stat("gate_reviews", "Review gate settlements", json!(gate)),
        stat(
            "review_jobs",
            "Review job runs that filed findings",
            json!(row.review_jobs),
        ),
        stat(
            "accept_rate",
            "Accept rate (%)",
            if gate > 0 {
                percent(accepted as f64 / gate as f64)
            } else {
                Value::Null
            },
        ),
        // The rate `accepts_often` compares: reviews on tiers any other
        // reviewer also judged. Tiers with no peer verdict are left out, so
        // this can differ from `accept_rate`.
        stat(
            "compared_accept_rate",
            "Accept rate on tiers peers also reviewed (%)",
            peers
                .as_ref()
                .map_or(Value::Null, |peers| percent(peers.observed)),
        ),
        stat(
            "peer_accept_rate",
            "Peers' accept rate on the same tiers (%)",
            peers
                .as_ref()
                .map_or(Value::Null, |peers| percent(peers.expected)),
        ),
        stat(
            "accepts_often",
            "Accepts often",
            json!(peers.as_ref().is_some_and(|peers| {
                (peers.observed - peers.expected) * 100.0 >= ACCEPTS_OFTEN_POINTS
            })),
        ),
    ];
    for outcome in Outcome::ALL {
        let (key, label) = outcome.stat();
        stats.push(stat(
            key,
            label,
            json!(row.outcomes.get(key).copied().unwrap_or(0)),
        ));
    }
    stats.push(stat("median_review_minutes", "Median review minutes", {
        // Fresh buffer: median sorts in place, and this row keeps its seconds.
        let mut seconds: Vec<f64> = row.seconds.iter().map(|seconds| *seconds as f64).collect();
        statistics::median(&mut seconds).map_or(Value::Null, |seconds| number(seconds / 60.0))
    }));
    stats
}

fn stat(key: &'static str, label: &'static str, value: Value) -> Stat {
    Stat { key, label, value }
}
