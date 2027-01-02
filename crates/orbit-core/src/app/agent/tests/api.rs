//! Regression fixtures exercise the public scorecard API. Facts are opaque to
//! external callers; constructing them here avoids a mutable workspace fixture.

use chrono::{DateTime, Utc};
use orbit_store::contract::{AgentExecutionRecord, InvocationAccountingFact};
use orbit_types::identity::ReasoningEffort;
use orbit_types::task::{
    DefectSeverity, RegressionClassification, RegressionEscape, RegressionNature, SeveritySource,
    TaskComplexity, TaskStatus,
};
use orbit_types::telemetry::AgentExecutionIdentity;
use orbit_types::workflow::ReviewVerdict;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::app::agent::fact::fact_run_key;
use crate::app::agent::fact::{
    Attempt, Finding, FindingState, RegressionLink, RejectOutcome, Review, TaskFacts,
};
use crate::app::agent::role::pilot::{Graded, grade_all};
use crate::app::agent::{
    AgentFacts, AgentQuery, AgentRole, CiFailureQuery, ExecutionMode, RankQuery, agent_attribution,
    agent_scorecard, attribution,
};
use crate::app::codebase::{PilotAssessment, PilotEvidence, PilotRun};

// (crew, tier, implemented tasks, landed tasks, reviewed tasks, first accepts).
type Cohort<'a> = (&'a str, Option<TaskComplexity>, usize, usize, usize, usize);

/// A labelled unit's run id and, when it completed an invocation, whether
/// that invocation recorded a dispatch identity and at which effort.
type LabelledRun = Option<(&'static str, Option<(bool, Option<ReasoningEffort>)>)>;

/// One implementer unit for the crew-label fixtures: task id, crew label,
/// its run ([`LabelledRun`]) and the effort a follower reported for it.
type LabelledUnit = (
    &'static str,
    &'static str,
    LabelledRun,
    Option<Option<String>>,
);

fn scorecard(cohorts: &[Cohort<'_>]) -> Value {
    // Fixed timestamps age out of the served rolling window; use its clock.
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let mut tasks = Vec::new();
    for (cohort, &(crew, complexity, units, landed, reviewed, accepted)) in
        cohorts.iter().enumerate()
    {
        for index in 0..units {
            let id = format!("{crew}-{cohort}-{index}");
            // A shared model would merge cohorts: rows group by model and effort.
            let attempt = implementer_attempt(start, now, crew, &format!("{crew}-model"), None);
            let verdict = if index < accepted {
                ReviewVerdict::Accept
            } else if index % 2 == 0 {
                ReviewVerdict::Reject
            } else {
                ReviewVerdict::AcceptWithFixes
            };
            let landed_here = index < landed;
            let reviews =
                (index < reviewed).then(|| review_of(&id, None, plus_minutes(start, 1), verdict));
            tasks.push(TaskFacts {
                status: if landed_here {
                    TaskStatus::Done
                } else {
                    TaskStatus::Review
                },
                complexity,
                landed: landed_here,
                attempts: vec![attempt],
                final_attempt: Some(0),
                landed_at: landed_here.then_some(now),
                reviews: reviews.into_iter().collect(),
                ..minimal_task(&id, start)
            });
        }
    }
    role_scorecard(&scan_tasks(now, tasks), AgentRole::Implementers)
}

fn matching_row<'a>(payload: &'a Value, field: &str, value: &str) -> &'a Value {
    payload["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[field] == value)
        .unwrap_or_else(|| panic!("no {field}={value} row: {payload}"))
}

fn row<'a>(payload: &'a Value, crew: &str) -> &'a Value {
    matching_row(payload, "crew", crew)
}

fn labelled_row<'a>(payload: &'a Value, label: &str) -> &'a Value {
    matching_row(payload, "label", label)
}

fn model_row<'a>(payload: &'a Value, model: &str) -> &'a Value {
    matching_row(payload, "model", model)
}

fn units_of(payload: &Value, label: &str) -> Value {
    labelled_row(payload, label)["units"].clone()
}

fn adjustments(row: &Value) -> &Value {
    &row["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["key"] == "tier_adjustments")
        .unwrap()["value"]
}

fn assert_conserved(payload: &Value) {
    for term in payload["terms"].as_array().unwrap() {
        let key = term["key"].as_str().unwrap();
        // Escapes have a separate leave-one-row-out size reference.
        if key == "escaped_regressions" {
            continue;
        }
        let sum = |field: &str| {
            payload["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[field][key].as_f64().unwrap())
                .sum::<f64>()
        };
        assert!(
            (sum("expected") - sum("counts")).abs() < 0.03,
            "{key}: fleet expected counts must be conserved (JSON rounds each row)"
        );
        for row in payload["rows"].as_array().unwrap() {
            let units = row
                .get("term_units")
                .and_then(|units| units.get(key))
                .unwrap_or(&row["units"])
                .as_f64()
                .unwrap();
            assert!(row["expected"][key].as_f64().unwrap() >= 0.0);
            if key != "crew_rework" {
                assert!(row["expected"][key].as_f64().unwrap() <= units + 0.01);
            }
        }
    }
}

/// The `AgentFacts` a scan of `tasks` reads, with attribution derived from
/// the tasks and `pilots` as the service derives it.
fn scan_facts(
    now: DateTime<Utc>,
    tasks: Vec<TaskFacts>,
    invocations: Vec<InvocationAccountingFact>,
    launches: Vec<AgentExecutionRecord>,
    pilots: Vec<Graded>,
) -> AgentFacts {
    let (charges, credits) = attribution::attribute(&tasks, &[], &pilots);
    AgentFacts {
        invocations: invocations.into(),
        launches: launches.into(),
        computed_at: now,
        tasks_scanned: tasks.len(),
        tasks,
        charges,
        run_costs: BTreeMap::new(),
        pilot_run_costs: BTreeMap::new(),
        credits,
        regressions: Vec::new(),
        landed_lines: BTreeMap::new(),
        performance_types: Vec::new(),
        pilots,
    }
}

fn scan_tasks(now: DateTime<Utc>, tasks: Vec<TaskFacts>) -> AgentFacts {
    scan_facts(now, tasks, Vec::new(), Vec::new(), Vec::new())
}

fn week_query(min_support: usize) -> AgentQuery {
    AgentQuery::parse(Some("7d"), Some(min_support)).unwrap()
}

fn role_scorecard(facts: &AgentFacts, role: AgentRole) -> Value {
    agent_scorecard(facts, role, &week_query(1), Duration::ZERO)
}

fn implementer_attempt(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    crew: &str,
    model: &str,
    run_id: Option<&str>,
) -> Attempt {
    let mut attempt = Attempt {
        start,
        end: Some(end),
        runner: Default::default(),
        job: true,
        local: true,
        implementer: true,
        tags: Vec::new(),
    };
    attempt.runner.crew = Some(crew.into());
    attempt.runner.model = Some(model.into());
    attempt.runner.run_id = run_id.map(Into::into);
    attempt
}

fn review_of(
    attempt_id: &str,
    activity_id: Option<&str>,
    at: DateTime<Utc>,
    verdict: ReviewVerdict,
) -> Review {
    Review {
        attempt_id: attempt_id.into(),
        activity_id: activity_id.map(Into::into),
        at,
        verdict,
        reviewer: Default::default(),
        findings: Vec::new(),
        reviewed: None,
        final_candidate: None,
        seconds: None,
        fix_failed: false,
        infrastructure: false,
        outcome: RejectOutcome::Pending,
    }
}

fn settlement(activity_id: &str, at: DateTime<Utc>) -> Review {
    let mut review = review_of(activity_id, Some(activity_id), at, ReviewVerdict::Accept);
    review.reviewer.crew = Some("crew".into());
    review.reviewer.model = Some("rev-model".into());
    review
}

fn invocation(
    id: i64,
    (run_id, task_id): (&str, &str),
    (activity_id, model): (&str, &str),
    execution: Option<AgentExecutionIdentity>,
    duration_ms: u64,
    at: DateTime<Utc>,
) -> InvocationAccountingFact {
    InvocationAccountingFact {
        execution,
        id,
        job_run_id: run_id.into(),
        ts: at,
        model: Some(model.into()),
        provider: None,
        input_tokens: 0,
        cache_read_tokens: 0,
        cache_create_tokens: 0,
        cache_create_1h_tokens: 0,
        output_tokens: 0,
        task_ids: vec![task_id.into()],
        provider_cost_usd: None,
        derived_cost_usd: None,
        activity_id: Some(activity_id.into()),
        duration_ms,
        follower_reported: false,
        follower_machine_id: None,
    }
}

fn identity(crew: &str, effort: Option<ReasoningEffort>) -> AgentExecutionIdentity {
    AgentExecutionIdentity {
        crew: Some(crew.into()),
        reasoning_effort: effort,
    }
}

fn plus_minutes(base: DateTime<Utc>, minutes: i64) -> DateTime<Utc> {
    base + chrono::Duration::minutes(minutes)
}

fn minimal_task(id: &str, at: DateTime<Utc>) -> TaskFacts {
    TaskFacts {
        id: id.into(),
        title: "multi-round effort observation".into(),
        status: TaskStatus::Done,
        tags: Vec::new(),
        context_files: Vec::new(),
        complexity: None,
        created_at: at,
        landed: true,
        dropped: false,
        attempts: Vec::new(),
        final_attempt: None,
        execution: ExecutionMode::Managed,
        landed_at: Some(at),
        records: Vec::new(),
        reviews: Vec::new(),
        filed: None,
        warnings: Default::default(),
    }
}

fn in_review(id: &str, at: DateTime<Utc>, attempts: Vec<Attempt>) -> TaskFacts {
    TaskFacts {
        status: TaskStatus::Review,
        landed: false,
        attempts,
        final_attempt: Some(0),
        landed_at: None,
        ..minimal_task(id, at)
    }
}

#[test]
fn sparse_tier_scorecard_retains_own_evidence_and_conserves_fleet() {
    use TaskComplexity::{Hard, Low, Medium, XHard};
    // The old implementation gave the rare crew 9.09 expected landings.
    // Changing only its own outcomes must change that expectation, rather
    // than replacing it wholesale with the adjacent tier's rate.
    for (landed, accepted, expected) in [(0, 0, 3.75), (10, 10, 6.25)] {
        let payload = scorecard(&[
            ("common", Some(Medium), 100, 100, 60, 60),
            ("adjacent", Some(Hard), 30, 15, 10, 5),
            ("rare", Some(XHard), 10, landed, 10, accepted),
        ]);
        let rare = row(&payload, "rare");
        for term in ["weighted_landed", "first_pass_accepts"] {
            assert_eq!(
                rare["expected"][term],
                json!(expected),
                "{landed}/{accepted}: {term}"
            );
        }
        if landed == 0 {
            assert_eq!(
                row(&payload, "common")["expected"]["weighted_landed"],
                json!(100)
            );
            let adjustment = &adjustments(rare)[0];
            assert_eq!(adjustment["tier"], "xhard");
            assert_eq!(adjustment["adjusted"], true);
            assert_eq!(adjustment["reference"], "hard");
            assert_eq!(adjustment["reference_tiers"], json!(["hard"]));
            assert_eq!(
                adjustment["terms"]["weighted_landed"]["own_weight"],
                json!(0.25)
            );
        }
        assert_conserved(&payload);
    }

    // Ties prefer the lower supported tier; pooling remains defined with no
    // supported tier, an unassessed tier, or a reference with no reviews.
    for (cohorts, crew, reference) in [
        (
            vec![
                ("low", Some(Low), 30, 30, 0, 0),
                ("hard", Some(Hard), 100, 20, 70, 20),
                ("rare", Some(Medium), 10, 0, 10, 0),
            ],
            "rare",
            "low",
        ),
        (
            vec![
                ("one", Some(Low), 10, 10, 5, 5),
                ("two", Some(XHard), 10, 0, 10, 0),
            ],
            "two",
            "fleet_pool",
        ),
        (
            vec![
                ("one", Some(Hard), 30, 30, 10, 10),
                ("unknown", None, 10, 0, 10, 0),
            ],
            "unknown",
            "supported_pool",
        ),
        // Several sparse tiers can exhaust the reference's reviewed exposure:
        // simultaneous exchanges must scale down without negative expectations.
        (
            vec![
                ("ref", Some(Medium), 30, 30, 1, 1),
                ("low", Some(Low), 29, 0, 29, 0),
                ("hard", Some(Hard), 29, 0, 29, 0),
                ("rare", Some(XHard), 29, 0, 29, 0),
            ],
            "rare",
            "medium",
        ),
    ] {
        let payload = scorecard(&cohorts);
        assert_eq!(adjustments(row(&payload, crew))[0]["reference"], reference);
        assert_conserved(&payload);
    }
}

#[test]
fn supported_tier_scorecard_keeps_existing_scores() {
    use TaskComplexity::{Hard, Low, Medium, XHard};
    let mut cohorts = Vec::new();
    for tier in [Some(Low), Some(Medium), Some(Hard), Some(XHard), None] {
        // Two rows share every tier: the all-supported reference is exactly
        // 0.5 landed and 1.0 first accepts, giving raw 150/50 and shrunk 135.71/50.
        cohorts.push(("a", tier, 15, 15, 15, 15));
        cohorts.push(("b", tier, 15, 0, 15, 15));
    }
    let payload = scorecard(&cohorts);
    assert_eq!(row(&payload, "a")["raw"], json!(150));
    assert_eq!(row(&payload, "a")["score"], json!(135.71));
    assert_eq!(row(&payload, "b")["raw"], json!(50));
    assert_eq!(row(&payload, "b")["score"], json!(50));
    assert_conserved(&payload);
}

#[test]
fn implementer_rows_group_by_model_and_recorded_effort() {
    use orbit_types::identity::ReasoningEffort::{High, Medium};
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    // (crew, run, invocation effort): three medium tasks (one also carrying a
    // shorter high invocation in the same run), two high, one provider
    // default, one with no invocation at all, and one medium task from a
    // second crew on the same model.
    let units = [
        ("opus", Some(("run-m1", Some(Medium)))),
        ("opus", Some(("run-m2", Some(Medium)))),
        ("opus", Some(("run-m3", Some(Medium)))),
        ("opus", Some(("run-h1", Some(High)))),
        ("opus", Some(("run-h2", Some(High)))),
        ("opus", Some(("run-p1", None))),
        ("opus", None),
        ("other", Some(("run-o1", Some(Medium)))),
    ];
    let mut tasks = Vec::new();
    let mut invocations = Vec::new();
    for (index, (crew, run)) in units.iter().enumerate() {
        let task_id = format!("effort-{index}");
        let run_id = run.map(|(run_id, _)| run_id);
        let attempt = implementer_attempt(start, now, crew, "m1", run_id);
        if let Some((run_id, effort)) = run {
            invocations.push(invocation(
                index as i64 * 2 + 1,
                (run_id, &task_id),
                ("implement_one", "m1"),
                Some(identity(crew, *effort)),
                60_000,
                now,
            ));
            if *run_id == "run-m3" {
                // A shorter high-effort invocation in the same run does not
                // move the unit: the longest (main) invocation decides.
                invocations.push(invocation(
                    999,
                    (run_id, &task_id),
                    ("implement_one", "m1"),
                    Some(identity(crew, Some(High))),
                    1_000,
                    now,
                ));
            }
        }
        tasks.push(in_review(&task_id, start, vec![attempt]));
    }
    let facts = scan_facts(now, tasks, invocations, Vec::new(), Vec::new());
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let rows = payload["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "one row per (model, recorded effort)");
    let medium = labelled_row(&payload, "m1 @ medium");
    assert_eq!(medium["units"], json!(4));
    assert_eq!(medium["reasoning_effort"], json!("medium"));
    assert_eq!(medium["crews"], json!(["opus", "other"]));
    assert_eq!(labelled_row(&payload, "m1 @ high")["units"], json!(2));
    let provider = labelled_row(&payload, "m1 @ provider default");
    assert_eq!(provider["units"], json!(1));
    assert!(provider["reasoning_effort"].is_null());
    let unknown = labelled_row(&payload, "m1 @ effort unknown");
    assert_eq!(unknown["units"], json!(1));
    assert_eq!(unknown["reasoning_effort"], json!("unknown"));
}

fn launch(
    id: i64,
    run_id: &str,
    activity_id: &str,
    model: &str,
    effort: Option<ReasoningEffort>,
    at: DateTime<Utc>,
) -> AgentExecutionRecord {
    AgentExecutionRecord {
        id,
        run_id: run_id.into(),
        activity_id: activity_id.into(),
        provider: "fixture".into(),
        model: Some(model.into()),
        identity: identity("opus", effort),
        started_at: at,
        backfill: None,
    }
}

#[test]
fn implementer_rows_use_launch_effort_when_invocation_never_completed() {
    use orbit_types::identity::ReasoningEffort::{High, Low, Medium};
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    // launch-only: launched but never completed; completed: a completed
    // medium invocation wins over a later high launch; neither: launches
    // only for another model or another activity stay unknown.
    let mut tasks = Vec::new();
    for (task_id, run_id) in [
        ("launch-only", "run-launch"),
        ("completed", "run-completed"),
        ("neither", "run-neither"),
    ] {
        let attempt = implementer_attempt(start, now, "opus", "m1", Some(run_id));
        tasks.push(in_review(task_id, start, vec![attempt]));
    }
    let invocations = vec![invocation(
        1,
        ("run-completed", "completed"),
        ("implement_one", "m1"),
        Some(identity("opus", Some(Medium))),
        60_000,
        now,
    )];
    // (id, run, activity, model, effort, minutes after start). The latest
    // matching launch decides for the unfinished attempt. Later launches for
    // another model or another activity are not this unit's evidence.
    let launches = [
        (1, "run-launch", "implement_one", "m1", Some(Low), 0),
        (2, "run-launch", "implement_one", "m1", Some(High), 1),
        (3, "run-launch", "implement_one", "m2", Some(Medium), 2),
        (4, "run-launch", "review", "m1", Some(Medium), 3),
        (5, "run-completed", "implement_one", "m1", Some(High), 1),
        (6, "run-neither", "implement_one", "m2", Some(High), 0),
        (7, "run-neither", "review", "m1", Some(High), 0),
    ]
    .map(|(id, run_id, activity_id, model, effort, minutes)| {
        launch(
            id,
            run_id,
            activity_id,
            model,
            effort,
            plus_minutes(start, minutes),
        )
    });
    let facts = scan_facts(now, tasks, invocations, launches.into(), Vec::new());
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let rows = payload["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "one row per attributed effort: {payload}");
    assert_eq!(units_of(&payload, "m1 @ high"), json!(1));
    assert_eq!(units_of(&payload, "m1 @ medium"), json!(1));
    assert_eq!(units_of(&payload, "m1 @ effort unknown"), json!(1));
}

#[test]
fn reviewer_ranks_are_dense_over_ranked_rows() {
    let now = Utc::now();
    let at = now - chrono::Duration::hours(1);
    // Three supported reviewer rows and one below-support row: the ranked
    // rows must take ranks 1, 2, 3 with no gap, and the unranked row must
    // not consume a rank (the reported 3 -> 5 skip).
    let cohorts: &[(&str, usize, ReviewVerdict)] = &[
        ("r-accept", 5, ReviewVerdict::Accept),
        ("r-mixed", 5, ReviewVerdict::AcceptWithFixes),
        ("r-incomplete", 5, ReviewVerdict::Incomplete),
        ("r-small", 1, ReviewVerdict::Accept),
    ];
    let mut tasks = Vec::new();
    for (model, count, verdict) in cohorts {
        for index in 0..*count {
            let id = format!("{model}-{index}");
            let mut review = review_of(&id, None, at, *verdict);
            review.reviewer.crew = Some("review-crew".into());
            review.reviewer.model = Some((*model).into());
            tasks.push(TaskFacts {
                status: TaskStatus::Review,
                landed: false,
                landed_at: None,
                reviews: vec![review],
                ..minimal_task(&id, at)
            });
        }
    }
    let facts = scan_tasks(now, tasks);
    let payload = agent_scorecard(&facts, AgentRole::Reviewers, &week_query(5), Duration::ZERO);
    let rows = payload["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .all(|row| row["label"].as_str().unwrap().ends_with("@ effort unknown")),
        "no recorded invocations means the effort-unknown row per model"
    );
    let mut ranks: Vec<i64> = rows.iter().filter_map(|row| row["rank"].as_i64()).collect();
    ranks.sort_unstable();
    assert_eq!(ranks, [1, 2, 3], "ranks are dense over the ranked rows");
    let small = model_row(&payload, "r-small");
    assert!(small["rank"].is_null(), "below-support rows stay unranked");
    assert_eq!(small["below_support"], json!(true));
}

#[test]
fn reviewer_miss_lookback_leaves_settled_reviews_in_a_30d_window() {
    let now = Utc::now();
    let settled_at = now - chrono::Duration::days(20);
    let recent_at = now - chrono::Duration::days(2);
    let mut settled = minimal_task("settled-review", settled_at);
    let mut settled_review = review_of("settled-review", None, settled_at, ReviewVerdict::Accept);
    settled_review.reviewer.crew = Some("review-crew".into());
    settled_review.reviewer.model = Some("review-model".into());
    settled.reviews.push(settled_review);

    let mut recent = minimal_task("recent-review", recent_at);
    let mut recent_review = review_of("recent-review", None, recent_at, ReviewVerdict::Accept);
    recent_review.reviewer.crew = Some("review-crew".into());
    recent_review.reviewer.model = Some("review-model".into());
    recent.reviews.push(recent_review);

    let cutoff = now - chrono::Duration::days(14);
    let boundary_tasks: Vec<_> = [
        ("at-cutoff", cutoff),
        ("before-cutoff", cutoff - chrono::Duration::seconds(1)),
    ]
    .into_iter()
    .map(|(id, at)| {
        let mut task = minimal_task(id, at);
        let mut review = review_of(id, None, at, ReviewVerdict::Accept);
        review.reviewer.crew = Some("review-crew".into());
        review.reviewer.model = Some("review-model".into());
        task.reviews.push(review);
        task
    })
    .collect();

    let regression = RegressionLink {
        culprit: "recent-review".into(),
        regressing: "reviewer-lookback-regression".into(),
        at: now - chrono::Duration::hours(12),
        classification: RegressionClassification {
            nature: RegressionNature::BrokeExisting,
            escape: RegressionEscape::ReviewMissed,
            severity: DefectSeverity::Medium,
            severity_source: SeveritySource::Filer,
            sites: Vec::new(),
        },
    };
    let mut tasks = vec![settled, recent];
    tasks.extend(boundary_tasks);
    let mut facts = scan_tasks(now, tasks);
    let (charges, _) = attribution::attribute(&facts.tasks, std::slice::from_ref(&regression), &[]);
    facts.charges = charges;
    facts.regressions.push(regression);

    let scorecard_30d = agent_scorecard(
        &facts,
        AgentRole::Reviewers,
        &AgentQuery::parse(Some("30d"), Some(1)).unwrap(),
        Duration::ZERO,
    );
    let mixed = model_row(&scorecard_30d, "review-model");
    assert_eq!(mixed["units"], json!(4), "{scorecard_30d}");
    assert_eq!(mixed["provisional"], json!(2), "{scorecard_30d}");
    let gate = agent_scorecard(
        &facts,
        AgentRole::Reviewers,
        &AgentQuery::parse(Some("30d"), Some(1))
            .unwrap()
            .with_reviews(Some("gate"))
            .unwrap(),
        Duration::ZERO,
    );
    assert_eq!(
        model_row(&gate, "review-model")["provisional"],
        json!(2),
        "{gate}"
    );
    assert!(mixed["counts"]["missed_regressions"].as_f64().unwrap() > 0.0);
    assert!(mixed["per_100"]["missed_regressions"].is_number());

    let scorecard_7d = agent_scorecard(
        &facts,
        AgentRole::Reviewers,
        &AgentQuery::parse(Some("7d"), Some(1)).unwrap(),
        Duration::ZERO,
    );
    let all_provisional = model_row(&scorecard_7d, "review-model");
    assert_eq!(all_provisional["units"], json!(1), "{scorecard_7d}");
    assert_eq!(all_provisional["provisional"], json!(1), "{scorecard_7d}");
    assert!(
        all_provisional["counts"]["missed_regressions"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    assert!(all_provisional["per_100"]["missed_regressions"].is_number());
}

fn pilot_run(run_id: &str, model: &str, activity_id: &str) -> PilotRun {
    PilotRun {
        run_id: run_id.into(),
        crew: Some("crew".into()),
        model: Some(model.into()),
        activity_id: Some(activity_id.into()),
        seconds: None,
        tokens: None,
    }
}

fn pilot_assessment(
    task_id: &str,
    at: DateTime<Utc>,
    run: PilotRun,
    file: &str,
) -> PilotAssessment {
    PilotAssessment {
        task_id: task_id.into(),
        at,
        run: Some(run),
        after: vec![format!("file:{file}")],
        author: Vec::new(),
        landed: BTreeSet::from([file.to_string()]),
        contested: Vec::new(),
    }
}

fn grade(assessments: Vec<PilotAssessment>) -> Vec<Graded> {
    grade_all(PilotEvidence {
        assessments,
        waits: Vec::new(),
    })
}

#[test]
fn pilot_warning_only_row_below_support_is_unjudged() {
    use crate::app::agent::role::pilot_warnings::{Assessment, Outcome, Warnings};

    let now = Utc::now();
    let at = plus_minutes(now, -30);
    let mut tasks: Vec<TaskFacts> = (0..3)
        .map(|index| minimal_task(&format!("warning-only-{index}"), at))
        .collect();
    for task in &mut tasks {
        task.warnings = Warnings {
            assessments: vec![Assessment {
                at,
                operation_id: format!("op-{}", task.id),
                run_id: None,
                held: Vec::new(),
                outcome: Outcome::Confirmed,
                settled: Some((at, "settled".into())),
                run: Some(pilot_run(
                    &format!("run-{}", task.id),
                    "pilot-model",
                    "pilot",
                )),
                mode: "full".into(),
                escalated: false,
            }],
            triaged: Vec::new(),
        };
    }

    let facts = scan_tasks(now, tasks);
    let payload = agent_scorecard(&facts, AgentRole::Pilots, &week_query(10), Duration::ZERO);
    let pilot = model_row(&payload, "pilot-model");

    assert_eq!(pilot["units"], json!(0));
    assert_eq!(pilot["term_units"]["confirmed_warnings"], json!(3));
    assert!(
        pilot["term_units"]["confirmed_warnings"].as_u64().unwrap()
            < payload["warning_min_support"].as_u64().unwrap()
    );
    assert_eq!(pilot["unjudged"], json!(true));
    assert!(pilot["raw"].is_null());
    assert!(pilot["score"].is_null());
    assert!(payload["fleet_average"].is_null());
}

#[test]
fn pilot_rows_keep_each_rounds_own_effort() {
    use orbit_types::identity::ReasoningEffort::{High, Medium};
    let now = Utc::now();
    let at = plus_minutes(now, -30);
    // The initial round's 10s/high must not borrow the repair's 60s/medium.
    // The orphan's worker has no matching invocation, so stays unknown.
    // (name, run, receipt activity, invocation activity, effort, duration).
    let pilot = "pilot";
    let repair = "repair_pilot";
    let rounds = [
        ("initial", "run-pilot", pilot, pilot, High, 10_000),
        ("repair", "run-pilot", repair, repair, Medium, 60_000),
        ("orphan", "run-orphan", repair, pilot, High, 60_000),
    ];
    let mut tasks = Vec::new();
    let mut assessments = Vec::new();
    let mut invocations = Vec::new();
    for (index, (name, run, receipt, activity, effort, duration)) in rounds.into_iter().enumerate()
    {
        let task = format!("pilot-{name}");
        let model = format!("{name}-model");
        let file = ["src/a.rs", "src/b.rs", "src/c.rs"][index];
        tasks.push(minimal_task(&task, at));
        assessments.push(pilot_assessment(
            &task,
            at,
            pilot_run(run, &model, receipt),
            file,
        ));
        invocations.push(invocation(
            index as i64 + 1,
            (run, &task),
            (activity, &model),
            Some(identity("crew", Some(effort))),
            duration,
            at,
        ));
    }
    let graded = grade(assessments);
    let facts = scan_facts(now, tasks, invocations, Vec::new(), graded);
    let payload = role_scorecard(&facts, AgentRole::Pilots);
    assert_eq!(units_of(&payload, "initial-model @ high"), json!(1));
    assert_eq!(units_of(&payload, "repair-model @ medium"), json!(1));
    assert_eq!(
        units_of(&payload, "orphan-model @ effort unknown"),
        json!(1)
    );
}

#[test]
fn pilot_selectors_cover_the_generated_feature_board_from_design_docs() {
    let now = Utc::now();
    let at = plus_minutes(now, -30);
    let task_id = "pilot-feature-board";
    let mut assessment = pilot_assessment(
        task_id,
        at,
        pilot_run("run-feature-board", "pilot-model", "pilot"),
        "docs/design/FEATURES.md",
    );
    assessment.after = vec!["file:docs/design/example/1_overview.md".into()];

    let facts = scan_facts(
        now,
        vec![minimal_task(task_id, at)],
        Vec::new(),
        Vec::new(),
        grade(vec![assessment]),
    );
    let payload = role_scorecard(&facts, AgentRole::Pilots);
    let pilot = row(&payload, "crew");
    let missed_files = pilot["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["key"] == "missed_files")
        .unwrap();

    assert_eq!(missed_files["value"], json!(0));
}

/// Warning intervals must resample settled warnings, including tasks outside
/// the assessed cohort.
#[test]
fn pilot_interval_resamples_settled_warnings_on_unassessed_tasks() {
    use crate::app::agent::role::pilot_warnings::{Assessment, Outcome, Warnings};
    let now = Utc::now();
    let at = plus_minutes(now, -30);
    // Ten landed tasks the pilot assessed with no lift over the filer.
    let mut tasks: Vec<TaskFacts> = (0..10)
        .map(|index| minimal_task(&format!("assessed-{index}"), at))
        .collect();
    let graded = grade(
        tasks
            .iter()
            .map(|task| PilotAssessment {
                author: vec!["file:src/a.rs".into()],
                ..pilot_assessment(
                    &task.id,
                    at,
                    pilot_run(&format!("run-{}", task.id), "pilot-model", "pilot"),
                    "src/a.rs",
                )
            })
            .collect(),
    );
    // Warnings that settled in the window on other tasks: some dropped, one
    // never landed, none in the assessed cohort.
    let settled = |outcomes: &[Outcome]| -> Vec<TaskFacts> {
        outcomes
            .iter()
            .enumerate()
            .map(|(index, outcome)| {
                let mut task = minimal_task(&format!("other-{index}"), at);
                task.landed = index % 2 == 0;
                task.landed_at = task.landed.then_some(at);
                task.dropped = index % 2 == 1;
                task.status = if task.dropped {
                    TaskStatus::Rejected
                } else {
                    TaskStatus::Done
                };
                task.warnings = Warnings {
                    assessments: vec![Assessment {
                        at: at - chrono::Duration::days(2),
                        operation_id: format!("op-{index}"),
                        run_id: None,
                        held: Vec::new(),
                        outcome: outcome.clone(),
                        settled: Some((at, "settled".into())),
                        run: Some(pilot_run(
                            &format!("run-other-{index}"),
                            "pilot-model",
                            "pilot",
                        )),
                        mode: "full".into(),
                        escalated: false,
                    }],
                    triaged: Vec::new(),
                };
                task
            })
            .collect()
    };
    let scored = |tasks: Vec<TaskFacts>| {
        let facts = scan_facts(now, tasks, Vec::new(), Vec::new(), graded.clone());
        let payload = role_scorecard(&facts, AgentRole::Pilots);
        let rows = payload["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{payload}");
        rows[0].clone()
    };
    let band = |row: &Value| {
        (
            row["interval"]["p10"].as_f64().unwrap(),
            row["interval"]["p90"].as_f64().unwrap(),
        )
    };

    // Ten confirmed warnings on other tasks: the score is 3 x 100 and every
    // draw of the settled cohort is all-confirmed, so the interval is that
    // score, not the zero the assessed-only draws produced.
    let mut confirmed_tasks = tasks.clone();
    confirmed_tasks.extend(settled(&vec![Outcome::Confirmed; 10]));
    let confirmed = scored(confirmed_tasks);
    assert_eq!(confirmed["units"], json!(10));
    assert_eq!(confirmed["rank"], json!(1));
    assert_eq!(confirmed["raw"].as_f64(), Some(300.0));
    assert_eq!(confirmed["score"].as_f64(), Some(300.0));
    assert_eq!(confirmed["term_units"]["confirmed_warnings"], json!(10));
    assert_eq!(band(&confirmed), (300.0, 300.0), "{confirmed}");

    // Seven confirmed and three dismissed: 3 x 70 - 30 = 180. The settled
    // cohort's own denominator is resampled, so the band is real, brackets
    // the score and repeats exactly.
    let mut mixed_tasks = tasks.clone();
    let mut outcomes = vec![Outcome::Confirmed; 7];
    outcomes.extend(vec![Outcome::Dismissed; 3]);
    mixed_tasks.extend(settled(&outcomes));
    let mixed = scored(mixed_tasks.clone());
    assert_eq!(mixed["raw"].as_f64(), Some(180.0));
    assert_eq!(mixed["score"].as_f64(), Some(180.0));
    let (low, high) = band(&mixed);
    assert!(
        low > 0.0 && low < 180.0 && high > 180.0,
        "the band must bracket the score: {mixed}"
    );
    assert_eq!(band(&scored(mixed_tasks)), (low, high));

    // Fewer than the minimum settled: the warning terms stay unscored, the
    // score is the lift's own (0) and the interval does not invent warnings.
    let mut thin_tasks = std::mem::take(&mut tasks);
    thin_tasks.extend(settled(&vec![Outcome::Confirmed; 9]));
    let thin = scored(thin_tasks);
    assert_eq!(thin["raw"].as_f64(), Some(0.0));
    assert_eq!(band(&thin), (0.0, 0.0), "{thin}");
}

/// Each settlement keeps its invocation's effort, including re-reviews whose
/// comments repeat the first lead and bind to the gate's `review` step.
#[test]
fn reviewer_rows_keep_each_settlements_own_effort() {
    use orbit_types::identity::ReasoningEffort::{High, Low, Medium};
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    // Each case: settlements (activity, minute), invocations (activity,
    // effort, duration_ms, minute), labels that need one unit, and labels
    // that must not appear. Minutes are after `start`.
    let cases = [
        (
            "before-pr/landing",
            vec![("review", 20), ("landing_review", 50)],
            vec![
                ("review", High, 10_000, 19),
                ("landing_review", Medium, 60_000, 49),
            ],
            vec!["rev-model @ high", "rev-model @ medium"],
            vec![],
        ),
        (
            "re-review",
            vec![("review", 20), ("review", 35), ("review", 50)],
            vec![
                ("review", High, 10_000, 19),
                ("re_review", Medium, 60_000, 34),
                ("re_review_2", Low, 30_000, 49),
            ],
            vec!["rev-model @ high", "rev-model @ medium", "rev-model @ low"],
            vec!["rev-model @ effort unknown"],
        ),
    ];
    for (case, settled, invoked, expected, absent) in cases {
        let task = TaskFacts {
            attempts: vec![implementer_attempt(
                start,
                now,
                "impl",
                "impl-model",
                Some("run-pr"),
            )],
            final_attempt: Some(0),
            reviews: settled
                .iter()
                .map(|&(activity, minute)| settlement(activity, plus_minutes(start, minute)))
                .collect(),
            ..minimal_task("reviewed-task", start)
        };
        let invocations = invoked
            .iter()
            .enumerate()
            .map(|(index, &(activity, effort, duration_ms, minute))| {
                invocation(
                    index as i64 + 1,
                    ("run-pr", "reviewed-task"),
                    (activity, "rev-model"),
                    Some(identity("crew", Some(effort))),
                    duration_ms,
                    plus_minutes(start, minute),
                )
            })
            .collect();
        let facts = scan_facts(now, vec![task], invocations, Vec::new(), Vec::new());
        let payload = role_scorecard(&facts, AgentRole::Reviewers);
        for label in expected {
            assert_eq!(
                units_of(&payload, label),
                json!(1),
                "{case}: {label}: {payload}"
            );
        }
        let rows = payload["rows"].as_array().unwrap();
        for label in absent {
            assert!(
                rows.iter().all(|row| row["label"] != label),
                "{case}: {label}: {payload}"
            );
        }
    }
}

#[test]
fn follower_review_effort_is_used_for_scorecard_and_attribution() {
    use orbit_types::identity::ReasoningEffort::{High, Low};

    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    for collision in [false, true] {
        let mut reported = invocation(
            1,
            ("leaf-run", "reviewed-task"),
            ("review", "rev-model"),
            Some(identity("crew", Some(High))),
            10_000,
            plus_minutes(start, 19),
        );
        reported.follower_reported = true;
        reported.follower_machine_id = Some("follower-machine".into());
        let mut attempt = implementer_attempt(start, now, "impl", "impl-model", Some("leaf-run"));
        attempt.runner.accounting_run_id = Some(fact_run_key(&reported));
        let mut review = settlement("review", plus_minutes(start, 20));
        review.verdict = ReviewVerdict::Incomplete;
        let task = TaskFacts {
            attempts: vec![attempt],
            final_attempt: Some(0),
            reviews: vec![review],
            ..minimal_task("reviewed-task", start)
        };
        let mut invocations = vec![reported];
        if collision {
            invocations.push(invocation(
                2,
                ("leaf-run", "reviewed-task"),
                ("review", "rev-model"),
                Some(identity("crew", Some(Low))),
                20_000,
                plus_minutes(start, 19),
            ));
        }
        let facts = scan_facts(now, vec![task], invocations, Vec::new(), Vec::new());
        assert_eq!(facts.charges[0].run_id.as_deref(), Some("leaf-run"));
        let card = role_scorecard(&facts, AgentRole::Reviewers);
        let row = labelled_row(&card, "rev-model @ high");
        assert_eq!(row["units"], 1, "{card}");
        assert_eq!(row["counts"]["incomplete_reviews"], 1, "{card}");
        let strip = agent_attribution(&facts, &week_query(1), Duration::ZERO);
        assert_eq!(
            strip["charged"]["reviewers"][0]["label"], "rev-model @ high",
            "{strip}"
        );
        assert_eq!(strip["charged"]["reviewers"][0]["problems"], 1, "{strip}");
    }
}

#[test]
fn reviewer_interval_resamples_review_units_not_task_groups() {
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let changed = BTreeSet::from(["src/lib.rs".to_string()]);
    let review = |id: &str, at| {
        let mut review = Review {
            findings: vec![Finding {
                severity: "low".into(),
                state: FindingState::Open,
                paths: changed.clone(),
                line: format!("finding {id}"),
            }],
            outcome: RejectOutcome::Judged {
                changed: changed.clone(),
                accepted: false,
            },
            ..review_of(id, None, at, ReviewVerdict::Reject)
        };
        review.reviewer.crew = Some("review-crew".into());
        review.reviewer.model = Some("review-model".into());
        review
    };
    let shared = {
        let mut task = minimal_task("shared-task", start);
        task.reviews = vec![
            review("review-one", plus_minutes(start, 10)),
            review("review-two", plus_minutes(start, 10)),
        ];
        scan_tasks(now, vec![task])
    };
    let split = {
        let mut first = minimal_task("first-task", start);
        first.reviews = vec![review("review-one", plus_minutes(start, 10))];
        let mut second = minimal_task("second-task", start);
        second.reviews = vec![review("review-two", plus_minutes(start, 20))];
        scan_tasks(now, vec![first, second])
    };
    let interval = |payload: &Value| model_row(payload, "review-model")["interval"].clone();
    let shared_payload = role_scorecard(&shared, AgentRole::Reviewers);
    assert!(interval(&shared_payload).is_object(), "{shared_payload}");
    assert_eq!(
        model_row(&shared_payload, "review-model")["units"],
        json!(2)
    );
    let repeated = role_scorecard(&shared, AgentRole::Reviewers);
    assert_eq!(interval(&shared_payload), interval(&repeated));
    assert_eq!(
        interval(&shared_payload),
        interval(&role_scorecard(&split, AgentRole::Reviewers)),
        "the same two review units must have the same interval whether they belong to one or two tasks"
    );
}

#[test]
fn attempt_without_a_run_cannot_borrow_a_later_runs_effort() {
    use orbit_types::identity::ReasoningEffort::High;
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    // The same task first ran with no recorded run, then in a managed
    // run at high. The unrecorded attempt stays effort-unknown; only the
    // managed attempt counts at high.
    let attempt_at = |run_id: Option<&str>, at: DateTime<Utc>| {
        implementer_attempt(at, plus_minutes(at, 5), "opus", "m1", run_id)
    };
    let mut task = minimal_task("borrowed-effort", start);
    task.status = TaskStatus::Review;
    task.attempts = vec![
        attempt_at(None, start),
        attempt_at(Some("run-later"), plus_minutes(start, 30)),
    ];
    task.final_attempt = Some(1);
    let invocations = vec![invocation(
        1,
        ("run-later", "borrowed-effort"),
        ("implement_one", "m1"),
        Some(identity("crew", Some(High))),
        60_000,
        now,
    )];
    let facts = scan_facts(now, vec![task], invocations, Vec::new(), Vec::new());
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let rows = payload["rows"].as_array().unwrap();
    let mut labels: Vec<&str> = rows
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect();
    labels.sort_unstable();
    assert_eq!(
        labels,
        ["m1 @ effort unknown", "m1 @ high"],
        "one row per attempt population: {payload}"
    );
    assert!(rows.iter().all(|row| row["units"] == json!(1)));
}

fn labelled_facts(units: Vec<LabelledUnit>) -> AgentFacts {
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let mut tasks = Vec::new();
    let mut invocations = Vec::new();
    for (index, (task_id, crew, run, reported)) in units.into_iter().enumerate() {
        let run_id = run.map(|(run_id, _)| run_id);
        let mut attempt = implementer_attempt(start, now, crew, "m1", run_id);
        attempt.runner.reported_effort = reported;
        if let Some((run_id, Some((identified, effort)))) = run {
            invocations.push(invocation(
                index as i64 + 1,
                (run_id, task_id),
                ("implement_one", "m1"),
                identified.then(|| identity(crew, effort)),
                60_000,
                now,
            ));
        }
        tasks.push(TaskFacts {
            complexity: Some(TaskComplexity::Low),
            attempts: vec![attempt],
            final_attempt: Some(0),
            landed_at: Some(now),
            ..minimal_task(task_id, start)
        });
    }
    scan_facts(now, tasks, invocations, Vec::new(), Vec::new())
}

/// [ORB-24150] Without recorded effort, `<crew>@<effort>` supplies the scorecard,
/// detail and ranking effort; a bare crew stays unknown. Previously both units
/// were unknown.
#[test]
fn crew_label_effort_counts_when_no_effort_is_recorded() {
    use crate::app::agent::{RankQuery, RankSeasons, agent_detail_with_effort, agent_rank};
    let facts = labelled_facts(vec![
        // No run at all: no invocation, launch record or report.
        ("label-no-run", "opus@medium", None, None),
        // A completed invocation with no dispatch identity.
        (
            "label-old-invocation",
            "opus@medium",
            Some(("run-old", Some((false, None)))),
            None,
        ),
        ("bare", "opus", None, None),
    ]);
    let query = week_query(1);
    let payload = agent_scorecard(&facts, AgentRole::Implementers, &query, Duration::ZERO);
    let medium = labelled_row(&payload, "m1 @ medium");
    assert_eq!(medium["units"], json!(2), "{payload}");
    assert_eq!(medium["effort_sources"], json!({"crew_label": 2}));
    assert_eq!(medium["crews"], json!(["opus@medium"]));
    let unknown = labelled_row(&payload, "m1 @ effort unknown");
    assert_eq!(
        unknown["units"],
        json!(1),
        "a bare crew label names no effort"
    );
    assert_eq!(unknown["effort_sources"], json!({"unrecorded": 1}));

    let detail = agent_detail_with_effort(
        &facts,
        AgentRole::Implementers,
        &query,
        "opus@medium",
        Some("m1"),
        Some("medium"),
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(detail["row"]["effort_sources"], json!({"crew_label": 2}));

    let live = RankQuery::parse(None, None, None, None, true).unwrap();
    let rank = agent_rank(&facts, &live, &RankSeasons::default(), Duration::ZERO);
    let split = model_row(&rank, "m1")["effort_split"].clone();
    assert_eq!(
        split,
        json!([{
            "crew": "opus@medium",
            "model": "m1",
            "reasoning_effort": "medium",
            "invocations": 1,
            "tasks": 1,
            "duration_ms": 60_000,
            "input_tokens": 0,
            "output_tokens": 0,
            "provider_cost_usd": 0.0,
            "provider_cost_count": 0,
        }]),
        "the identity-less invocation counts under its run's crew-label effort"
    );
}

/// [ORB-24150] A recorded effort — invocation, launch record or follower
/// report — wins over a crew label that names a different one.
#[test]
fn recorded_effort_wins_over_a_crew_label_effort() {
    use orbit_types::identity::ReasoningEffort::Medium;
    let facts = labelled_facts(vec![
        (
            "invocation-medium",
            "opus@high",
            Some(("run-recorded", Some((true, Some(Medium))))),
            None,
        ),
        ("reported-low", "opus@high", None, Some(Some("low".into()))),
    ]);
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let rows = payload["rows"].as_array().unwrap();
    let labels: BTreeSet<&str> = rows
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        BTreeSet::from(["m1 @ low", "m1 @ medium"]),
        "{payload}"
    );
    assert_eq!(
        labelled_row(&payload, "m1 @ medium")["effort_sources"],
        json!({"invocation": 1})
    );
    assert_eq!(
        labelled_row(&payload, "m1 @ low")["effort_sources"],
        json!({"follower_report": 1})
    );
}

/// [ORB-24640] Cache reuse preserves a pulled task's provider-default report,
/// overriding a conflicting crew suffix and staying distinct from missing and
/// named efforts. Previously a cached null lost the report and used the crew.
#[test]
fn provider_default_report_survives_stored_facts_reuse() {
    let cold = labelled_facts(vec![
        // Conflicting crew suffix: the reported default must still win warm.
        ("pulled-default", "opus@high", None, Some(None)),
        ("pulled-missing", "opus", None, None),
        ("pulled-named", "opus", None, Some(Some("low".into()))),
    ]);
    // The stored-facts cache round trip `StoredFacts::keep`/`entry` perform.
    let warm_tasks: Vec<TaskFacts> = cold
        .tasks
        .iter()
        .map(|task| serde_json::from_str(&serde_json::to_string(task).unwrap()).unwrap())
        .collect();
    let warm = scan_tasks(cold.computed_at, warm_tasks);
    let cold_payload = role_scorecard(&cold, AgentRole::Implementers);
    let warm_payload = role_scorecard(&warm, AgentRole::Implementers);
    assert_eq!(
        warm_payload["rows"], cold_payload["rows"],
        "an unchanged warm scan must preserve the cold scan's grouping"
    );
    assert_eq!(
        labelled_row(&warm_payload, "m1 @ provider default")["effort_sources"],
        json!({"follower_report": 1}),
        "the provider-default report survives cache reuse: {warm_payload}"
    );
    assert_eq!(
        labelled_row(&warm_payload, "m1 @ effort unknown")["effort_sources"],
        json!({"unrecorded": 1}),
        "a missing report stays distinct: {warm_payload}"
    );
    assert_eq!(
        labelled_row(&warm_payload, "m1 @ low")["effort_sources"],
        json!({"follower_report": 1}),
        "a named effort stays distinct: {warm_payload}"
    );
}

#[test]
fn implementer_cost_coverage_distinguishes_missing_and_unpriced_telemetry() {
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let tasks = ["priced", "unpriced", "missing"]
        .into_iter()
        .map(|id| TaskFacts {
            attempts: vec![implementer_attempt(start, now, "crew", "model", Some(id))],
            final_attempt: Some(0),
            ..minimal_task(id, start)
        })
        .collect();
    let mut facts = scan_tasks(now, tasks);
    facts.run_costs.insert("priced".into(), Some(2.0));
    facts.run_costs.insert("unpriced".into(), None);
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let stats = model_row(&payload, "model")["stats"].as_array().unwrap();
    let value = |key: &str| &stats.iter().find(|stat| stat["key"] == key).unwrap()["value"];
    assert_eq!(value("cost_measured_attempts"), 1);
    assert_eq!(value("cost_unpriced_attempts"), 1);
    assert_eq!(value("cost_missing_run_attempts"), 1);
    assert!(value("cost_per_weighted_landed").is_null());
}

/// At or above 80% measured-attempt coverage the cost is the covered
/// cohort's spend per covered landed task; below 80%, or with no covered
/// landed task, it stays null while the coverage counts stay accurate.
#[test]
fn implementer_cost_per_weighted_landed_uses_covered_cohort_above_eighty_percent() {
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let mut tasks = Vec::new();
    let mut costs: BTreeMap<String, Option<f64>> = BTreeMap::new();
    // `covered-model`: five landed tasks, four priced at $2 and one with
    // its run missing from `run_costs` — exactly 80% measured coverage.
    // The covered cohort is the four priced landed tasks, so the cost is
    // $8 / 4 = $2, never $8 / 5 (which would understate it).
    for index in 0..4 {
        let id = format!("covered-{index}");
        tasks.push(TaskFacts {
            attempts: vec![implementer_attempt(
                start,
                now,
                "crew",
                "covered-model",
                Some(&id),
            )],
            final_attempt: Some(0),
            ..minimal_task(&id, start)
        });
        costs.insert(id, Some(2.0));
    }
    tasks.push(TaskFacts {
        attempts: vec![implementer_attempt(
            start,
            now,
            "crew",
            "covered-model",
            Some("covered-missing"),
        )],
        final_attempt: Some(0),
        ..minimal_task("covered-missing", start)
    });
    // `thin-model`: five landed tasks, three priced at $3, one unpriced
    // and one missing — 60% coverage stays below the threshold.
    for index in 0..3 {
        let id = format!("thin-{index}");
        tasks.push(TaskFacts {
            attempts: vec![implementer_attempt(
                start,
                now,
                "crew",
                "thin-model",
                Some(&id),
            )],
            final_attempt: Some(0),
            ..minimal_task(&id, start)
        });
        costs.insert(id, Some(3.0));
    }
    tasks.push(TaskFacts {
        attempts: vec![implementer_attempt(
            start,
            now,
            "crew",
            "thin-model",
            Some("thin-unpriced"),
        )],
        final_attempt: Some(0),
        ..minimal_task("thin-unpriced", start)
    });
    costs.insert("thin-unpriced".into(), None);
    tasks.push(TaskFacts {
        attempts: vec![implementer_attempt(
            start,
            now,
            "crew",
            "thin-model",
            Some("thin-missing"),
        )],
        final_attempt: Some(0),
        ..minimal_task("thin-missing", start)
    });
    // `uncovered-model`: four priced non-landed tasks and one landed task
    // whose run is missing — 80% coverage, but no covered landed task, so
    // there is nothing to divide the covered spend by.
    for index in 0..4 {
        let id = format!("uncovered-open-{index}");
        tasks.push(TaskFacts {
            status: TaskStatus::Review,
            landed: false,
            attempts: vec![implementer_attempt(
                start,
                now,
                "crew",
                "uncovered-model",
                Some(&id),
            )],
            final_attempt: Some(0),
            landed_at: None,
            ..minimal_task(&id, start)
        });
        costs.insert(id, Some(5.0));
    }
    tasks.push(TaskFacts {
        attempts: vec![implementer_attempt(
            start,
            now,
            "crew",
            "uncovered-model",
            Some("uncovered-missing"),
        )],
        final_attempt: Some(0),
        ..minimal_task("uncovered-missing", start)
    });
    let mut facts = scan_tasks(now, tasks);
    facts.run_costs = costs;
    let payload = role_scorecard(&facts, AgentRole::Implementers);
    let stats = |model: &str| {
        model_row(&payload, model)["stats"]
            .as_array()
            .unwrap()
            .clone()
    };
    let value = |model: &str, key: &str| {
        stats(model).iter().find(|stat| stat["key"] == key).unwrap()["value"].clone()
    };

    assert_eq!(
        value("covered-model", "cost_per_weighted_landed"),
        json!(2.0)
    );
    assert_eq!(value("covered-model", "cost_coverage_attempts"), json!(5));
    assert_eq!(value("covered-model", "cost_measured_attempts"), json!(4));
    assert_eq!(value("covered-model", "cost_unpriced_attempts"), json!(0));
    assert_eq!(
        value("covered-model", "cost_missing_run_attempts"),
        json!(1)
    );
    assert_eq!(
        value("covered-model", "cost_coverage"),
        json!("4 measured · 0 unpriced · 1 missing telemetry of 5 counted attempts")
    );

    assert!(value("thin-model", "cost_per_weighted_landed").is_null());
    assert_eq!(value("thin-model", "cost_measured_attempts"), json!(3));
    assert_eq!(value("thin-model", "cost_unpriced_attempts"), json!(1));
    assert_eq!(value("thin-model", "cost_missing_run_attempts"), json!(1));

    assert!(value("uncovered-model", "cost_per_weighted_landed").is_null());
    assert_eq!(value("uncovered-model", "cost_measured_attempts"), json!(4));
    assert_eq!(
        value("uncovered-model", "cost_missing_run_attempts"),
        json!(1)
    );
}

fn escape_scorecard(cohorts: &[(&str, TaskComplexity, usize, usize)]) -> (AgentFacts, Value) {
    let now = Utc::now();
    let start = now - chrono::Duration::hours(1);
    let mut tasks = Vec::new();
    let mut regressions = Vec::new();
    for &(crew, complexity, units, escapes) in cohorts {
        let model = format!("{crew}-model");
        for index in 0..units {
            let id = format!("{crew}-{index}");
            let attempt = implementer_attempt(start, now, crew, &model, None);
            tasks.push(TaskFacts {
                status: TaskStatus::Done,
                complexity: Some(complexity),
                landed: true,
                attempts: vec![attempt],
                final_attempt: Some(0),
                landed_at: Some(now),
                ..minimal_task(&id, start)
            });
        }
        for escape_idx in 0..escapes {
            let culprit = format!("{crew}-{}", escape_idx % units);
            regressions.push(RegressionLink {
                culprit,
                regressing: format!("reg-{crew}-{escape_idx}"),
                at: now - chrono::Duration::minutes(5),
                classification: RegressionClassification {
                    nature: RegressionNature::DefectInNew,
                    escape: RegressionEscape::NoTest,
                    severity: DefectSeverity::Low,
                    severity_source: SeveritySource::Filer,
                    sites: Vec::new(),
                },
            });
        }
    }
    let (charges, credits) = attribution::attribute(&tasks, &regressions, &[]);
    let facts = AgentFacts {
        invocations: Vec::new().into(),
        launches: Vec::new().into(),
        computed_at: now,
        tasks_scanned: tasks.len(),
        tasks,
        charges,
        run_costs: BTreeMap::new(),
        pilot_run_costs: BTreeMap::new(),
        credits,
        regressions,
        landed_lines: BTreeMap::new(),
        performance_types: Vec::new(),
        pilots: Vec::new(),
    };
    let payload = agent_scorecard(
        &facts,
        AgentRole::Implementers,
        &week_query(10),
        Duration::ZERO,
    );
    (facts, payload)
}

fn interval_width(row: &Value) -> f64 {
    let p10 = row["interval"]["p10"].as_f64().unwrap();
    let p90 = row["interval"]["p90"].as_f64().unwrap();
    ((p90 - p10) * 100.0).round() / 100.0
}

#[test]
fn implementer_zero_escape_row_interval_reflects_peer_rate_spread() {
    use TaskComplexity::XHard;

    // A ranked row with zero escaped regressions against 40 peer tasks (overall
    // peer rate 0.20, expected 2.0): narrow peer spread [3, 2, 2, 1] produces a
    // positive width, and wider spread [8, 0, 0, 0] with the same overall rate
    // widens the interval further while keeping score, rank and expected count
    // identical.
    let (narrow_facts, narrow_payload) = escape_scorecard(&[
        ("clean", XHard, 10, 0),
        ("peer-a", XHard, 10, 3),
        ("peer-b", XHard, 10, 2),
        ("peer-c", XHard, 10, 2),
        ("peer-d", XHard, 10, 1),
    ]);
    let (wide_facts, wide_payload) = escape_scorecard(&[
        ("clean", XHard, 10, 0),
        ("peer-a", XHard, 10, 8),
        ("peer-b", XHard, 10, 0),
        ("peer-c", XHard, 10, 0),
        ("peer-d", XHard, 10, 0),
    ]);

    let narrow = row(&narrow_payload, "clean");
    let wide = row(&wide_payload, "clean");

    assert_eq!(narrow["counts"]["escaped_regressions"], json!(0));
    assert_eq!(narrow["expected"]["escaped_regressions"], json!(2));
    assert_eq!(wide["expected"]["escaped_regressions"], json!(2));
    assert_eq!(narrow["raw"], json!(110));
    assert_eq!(wide["raw"], json!(110));
    assert_eq!(narrow["score"], wide["score"]);
    assert_eq!(narrow["rank"], json!(1));
    assert_eq!(wide["rank"], json!(1));

    let narrow_width = interval_width(narrow);
    let wide_width = interval_width(wide);
    assert!(
        narrow_width > 0.0,
        "zero-escape row must have positive interval width when peer rates vary: {narrow}"
    );
    assert!(
        wide_width > narrow_width,
        "wider peer-rate spread must widen interval: narrow={narrow_width}, wide={wide_width}"
    );
    assert_eq!(narrow_width, 1.25, "narrow peer spread width: {narrow}");
    assert_eq!(wide_width, 5.0, "wide peer spread width: {wide}");

    // Repeated requests over the same facts return the exact same interval.
    let repeated_narrow = agent_scorecard(
        &narrow_facts,
        AgentRole::Implementers,
        &week_query(10),
        Duration::ZERO,
    );
    let repeated_wide = agent_scorecard(
        &wide_facts,
        AgentRole::Implementers,
        &week_query(10),
        Duration::ZERO,
    );
    assert_eq!(
        row(&repeated_narrow, "clean")["interval"],
        narrow["interval"]
    );
    assert_eq!(row(&repeated_wide, "clean")["interval"], wide["interval"]);
}

#[test]
fn implementer_interval_is_wider_when_one_peer_row_supplies_most_escapes() {
    use TaskComplexity::XHard;

    // Same subject row (12 xhard tasks, 1 escape) and same overall peer rate
    // (12 escapes across 40 peer tasks = 0.30/task, expected 3.6):
    // - even: escapes spread evenly [3, 3, 3, 3] across the four peer rows.
    // - concentrated: one peer row supplies 9 of the 12 escapes [9, 1, 1, 1].
    let (_, even_payload) = escape_scorecard(&[
        ("subject", XHard, 12, 1),
        ("peer-a", XHard, 10, 3),
        ("peer-b", XHard, 10, 3),
        ("peer-c", XHard, 10, 3),
        ("peer-d", XHard, 10, 3),
    ]);
    let (_, concentrated_payload) = escape_scorecard(&[
        ("subject", XHard, 12, 1),
        ("peer-a", XHard, 10, 9),
        ("peer-b", XHard, 10, 1),
        ("peer-c", XHard, 10, 1),
        ("peer-d", XHard, 10, 1),
    ]);

    let even = row(&even_payload, "subject");
    let concentrated = row(&concentrated_payload, "subject");

    assert_eq!(even["expected"]["escaped_regressions"], json!(3.6));
    assert_eq!(concentrated["expected"]["escaped_regressions"], json!(3.6));
    assert_eq!(even["raw"], concentrated["raw"]);
    assert_eq!(even["score"], concentrated["score"]);
    assert_eq!(even["rank"], json!(1));
    assert_eq!(concentrated["rank"], json!(1));

    // Evenly spread peer escapes give width 2.38 (101.99 to 104.37, from the
    // subject row's own tasks); concentrating 9 of 12 escapes in one peer row
    // widens the interval to 6.91 (100.32 to 107.23).
    let even_width = interval_width(even);
    let concentrated_width = interval_width(concentrated);
    assert_eq!(even_width, 2.38, "even peer escapes width: {even}");
    assert_eq!(
        concentrated_width, 6.91,
        "concentrated peer escapes width: {concentrated}"
    );
    assert!(
        concentrated_width > even_width,
        "concentrated peer escapes must widen interval (even width {even_width}, concentrated width {concentrated_width})"
    );
}

#[test]
fn agent_duration_spans_reject_non_plural_s_suffixes_and_accept_valid_units() {
    use orbit_common::OrbitError;

    for raw in ["5ms", "2hs", "3dss", "10wss"] {
        for (surface, result) in [
            (
                "scorecard until",
                AgentQuery::parse(Some("7d"), None)
                    .unwrap()
                    .with_until(Some(raw))
                    .map(|_| ()),
            ),
            (
                "ci-failures window",
                CiFailureQuery::parse(Some(raw), None, None, None).map(|_| ()),
            ),
            (
                "rank until",
                RankQuery::parse(Some("30d"), Some(raw), None, None, false).map(|_| ()),
            ),
            (
                "rank settle_lag",
                RankQuery::parse(Some("30d"), None, Some(raw), None, false).map(|_| ()),
            ),
        ] {
            let error = result.expect_err(&format!("{surface} must reject '{raw}'"));
            assert!(
                matches!(&error, OrbitError::InvalidInput(msg) if msg.contains(raw)),
                "{surface} must return InvalidInput naming '{raw}', got {error:?}"
            );
        }
    }

    for (raw, expected_secs) in [
        ("15m", 15 * 60),
        ("2hours", 2 * 3_600),
        ("7days", 7 * 86_400),
    ] {
        let before = Utc::now();
        let query = AgentQuery::parse(Some("7d"), None)
            .unwrap()
            .with_until(Some(raw))
            .unwrap_or_else(|error| panic!("scorecard until must accept '{raw}': {error:?}"));
        let after = Utc::now();
        let payload = agent_scorecard(
            &scan_tasks(after, Vec::new()),
            AgentRole::Implementers,
            &query,
            Duration::ZERO,
        );
        let until = DateTime::parse_from_rfc3339(
            payload["until"]
                .as_str()
                .expect("scorecard header must report until"),
        )
        .expect("scorecard until must be RFC 3339")
        .with_timezone(&Utc);
        let expected = chrono::Duration::seconds(expected_secs);
        // The scorecard header formats `until` to whole seconds (`SecondsFormat::Secs`).
        let min_sec = (before - expected).timestamp();
        let max_sec = (after - expected).timestamp();
        assert!(
            until.timestamp() >= min_sec && until.timestamp() <= max_sec,
            "scorecard until '{raw}' resolved to {until}, expected seconds in [{min_sec}, {max_sec}]"
        );
        CiFailureQuery::parse(Some(raw), None, None, None)
            .unwrap_or_else(|error| panic!("ci-failures window must accept '{raw}': {error:?}"));
        RankQuery::parse(Some("30d"), Some(raw), Some(raw), None, false)
            .unwrap_or_else(|error| panic!("rank must accept '{raw}': {error:?}"));
    }
}
