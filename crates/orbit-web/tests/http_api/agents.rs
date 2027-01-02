//! The agent scorecards (`/api/agents/*`) and the model ranking through the
//! runtime API and the HTTP API, over fixture tasks where two crews implemented one task, a
//! machine pulled another, a reviewer settled reviews and four regressions
//! name their escapes.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::agent::{AgentRole, Owner, Problem};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::TaskStatus;
use orbit_types::task::{
    DESCRIPTION_DOCUMENT, DefectSeverity, RegressionClassification, RegressionEscape,
    RegressionNature, SeveritySource, TASK_ARTIFACT_SCHEMA_VERSION, TASK_EVENTS_FILE_NAME,
    TaskComplexity, TaskEventRowV2, TaskOrigin, TaskRelation, TaskRelationType,
    task_fields_updated_note,
};
use orbit_types::workflow::{JobRun, JobRunState};
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use super::support::{Fixture, isolated, json_ok};

pub(super) const WS: &str = "workspace=ws_http_fixture";

pub(super) struct Owned<'a> {
    pub(super) title: &'a str,
    pub(super) orchestrator: Option<&'a str>,
    pub(super) origin: Option<TaskOrigin>,
    pub(super) complexity: TaskComplexity,
    pub(super) status: TaskStatus,
    pub(super) relations: Vec<TaskRelation>,
}

pub(super) fn add(fixture: &Fixture, task: Owned<'_>) -> String {
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: task.title.into(),
            description: "agent scorecard fixture".into(),
            orchestrator: task.orchestrator.map(str::to_string),
            origin: task.origin,
            complexity: task.complexity,
            status: Some(TaskStatus::Backlog),
            relations: task.relations,
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    if task.status != TaskStatus::Backlog {
        task::force_update_task_with_identity(
            &fixture.runtime,
            &id,
            TaskUpdateParams {
                status: Some(task.status),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
    }
    id
}

pub(super) fn regression(
    fixture: &Fixture,
    culprit: &str,
    nature: RegressionNature,
    escape: RegressionEscape,
) -> String {
    rated_regression(fixture, culprit, nature, escape, DefectSeverity::Low)
}

pub(super) fn rated_regression(
    fixture: &Fixture,
    culprit: &str,
    nature: RegressionNature,
    escape: RegressionEscape,
    severity: DefectSeverity,
) -> String {
    sited_regression(fixture, culprit, nature, escape, severity, &[])
}

/// A classified `regression_from` link whose defect lives at `sites`.
pub(super) fn sited_regression(
    fixture: &Fixture,
    culprit: &str,
    nature: RegressionNature,
    escape: RegressionEscape,
    severity: DefectSeverity,
    sites: &[&str],
) -> String {
    add(
        fixture,
        Owned {
            title: "regression",
            orchestrator: None,
            origin: None,
            complexity: TaskComplexity::Low,
            status: TaskStatus::Backlog,
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::RegressionFrom,
                target: culprit.parse().unwrap(),
                regression: Some(RegressionClassification {
                    nature,
                    escape,
                    severity,
                    severity_source: SeveritySource::Filer,
                    sites: sites.iter().map(|site| (*site).to_string()).collect(),
                }),
            }],
        },
    )
}

pub(super) fn bundle_dir(fixture: &Fixture, task_id: &str) -> PathBuf {
    let partition = fixture.runtime.base().workspace_id().unwrap();
    orbit_core::test_support::fixture_store::maintenance::task_registry::task_workspaces_dir(
        &fixture.global,
    )
    .join(partition)
    .join(task_id)
}

/// Append one history row to a disposable fixture task, as a lifecycle writer
/// would: runs, pulls, blocks and requeues have no public operator entry
/// point that a fixture can drive without a crew.
pub(super) fn append(
    fixture: &Fixture,
    task_id: &str,
    at: DateTime<Utc>,
    event: &str,
    note: Option<&str>,
    to_status: Option<TaskStatus>,
) {
    let path = bundle_dir(fixture, task_id).join(TASK_EVENTS_FILE_NAME);
    let rows = fs::read_to_string(&path).unwrap().lines().count();
    let row = TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id: format!("EV-{:04}", rows + 1),
        at,
        by: "system".into(),
        event_type: event.into(),
        note: note.map(str::to_string),
        from_status: None,
        to_status,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
}

/// A finished implementation run for `task_id`, started a second before the
/// history entry that starts its attempt, as the pipeline records it.
pub(super) fn implementation_run(
    fixture: &Fixture,
    run_id: &str,
    task_id: &str,
    crew: &str,
    model: Option<&str>,
    started: DateTime<Utc>,
    finished: DateTime<Utc>,
) {
    fixture.save_run(&JobRun {
        build: None,
        run_id: run_id.into(),
        job_id: "task_pr_pipeline".into(),
        attempt: 1,
        state: JobRunState::Success,
        scheduled_at: started,
        created_at: started,
        started_at: Some(started),
        finished_at: Some(finished),
        duration_ms: None,
        pid: None,
        pid_start_time: None,
        input: Some(json!({"task_ids": [task_id]})),
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: Some(crew.into()),
        // Rows group by model and recorded effort, so the shared fixture
        // model name records one model per crew; a single literal model
        // would merge every crew's row into one.
        crew_model: model.map(|model| {
            if model == "model" {
                format!("{crew}-model")
            } else {
                model.to_string()
            }
        }),
        steps: Vec::new(),
        executed_on: None,
    });
}

/// Replace a fixture task's tags through the public update path, as an
/// operator retagging it now — after any attempt the fixture started.
pub(super) fn retag(fixture: &Fixture, task_id: &str, tags: Vec<String>) {
    task::update_task_as_human(
        &fixture.runtime,
        task_id,
        TaskUpdateParams {
            tags: Some(tags),
            ..Default::default()
        },
        "fixture".into(),
    )
    .unwrap();
}

pub(super) fn comment(fixture: &Fixture, task_id: &str, message: &str) {
    task::update_task_as_human(
        &fixture.runtime,
        task_id,
        TaskUpdateParams {
            comment: Some(message.into()),
            ..Default::default()
        },
        "fixture".into(),
    )
    .unwrap();
}

fn operations(trace: &[Value], name: &str) -> usize {
    trace
        .iter()
        .filter(|event| event["span"]["name"] == name)
        .count()
}

pub(super) fn as_f64(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a number: {value}"))
}

/// Costs and durations describe work without changing its score;
/// the same crew's models remain separate through runtime and HTTP reads.
#[test]
fn implementers_report_cost_duration_tiers_and_first_reviews_without_scoring_cost() {
    isolated(
        "agents::implementers_report_cost_duration_tiers_and_first_reviews_without_scoring_cost",
        || {
            use orbit_core::app::agent::{AgentQuery, agent_detail, agent_scorecard};
            use orbit_core::test_support::fixture_store::InvocationInsertParams;
            use orbit_types::telemetry::InvocationTrace;
            let fixture = Fixture::new();
            let now = Utc::now();
            let mut ids = Vec::new();
            for (index, verdict) in ["accept", "accept_with_fixes"].iter().enumerate() {
                let id = add(
                    &fixture,
                    Owned {
                        title: verdict,
                        orchestrator: None,
                        origin: None,
                        complexity: TaskComplexity::Medium,
                        status: TaskStatus::Done,
                        relations: vec![],
                    },
                );
                let run = format!("jrun-model-{index}");
                let model = format!("model-{index}");
                let start = now - Duration::hours(3);
                implementation_run(
                    &fixture,
                    &run,
                    &id,
                    "crew",
                    Some(&model),
                    start,
                    now - Duration::hours(2),
                );
                append(
                    &fixture,
                    &id,
                    start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                append(
                    &fixture,
                    &id,
                    now - Duration::hours(2),
                    "status_changed",
                    None,
                    Some(TaskStatus::Done),
                );
                comment(
                    &fixture,
                    &id,
                    &format!(
                        "before-PR review settled attempt `rv-{index}`: verdict **{verdict}**\n- Reviewer: crew `reviewer` (codex / review-model)"
                    ),
                );
                fixture
                    .runtime
                    .stored()
                    .insert_invocation_trace_record(&InvocationInsertParams {
                        agent_execution_id: Some(
                            fixture
                                .runtime
                                .stored()
                                .sqlite_store()
                                .unwrap()
                                .write(|tx| {
                                    tx.invocation().insert_agent_execution(
                                        fixture.runtime.stored().stores().jobs().workspace_id(),
                                        &run,
                                        "implement_one",
                                        "codex",
                                        Some(&model),
                                        &orbit_types::telemetry::AgentExecutionIdentity {
                                            crew: Some("crew".into()),
                                            reasoning_effort: (index == 0).then_some(
                                                orbit_types::identity::ReasoningEffort::High,
                                            ),
                                        },
                                    )
                                })
                                .unwrap(),
                        ),
                        job_run_id: run,
                        account: None,
                        activity_id: "implement_one".into(),
                        agent: "codex".into(),
                        provider: None,
                        model: Some(model),
                        task_ids: vec![id.clone()],
                        trace: InvocationTrace {
                            provider_cost_usd: Some(6.0),
                            ..Default::default()
                        },
                    })
                    .unwrap();
                ids.push(id);
            }
            let query = AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let card = agent_scorecard(
                &facts,
                AgentRole::Implementers,
                &query,
                std::time::Duration::ZERO,
            );
            assert_eq!(card["status"], "ok");
            let rows = card["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "models are distinct even under one crew");
            let stat = |row: &Value, key: &str| {
                row["stats"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|stat| stat["key"] == key)
                    .unwrap()["value"]
                    .clone()
            };
            let accepted = rows.iter().find(|row| row["model"] == "model-0").unwrap();
            let repaired = rows.iter().find(|row| row["model"] == "model-1").unwrap();
            assert_eq!(accepted["counts"]["first_pass_accepts"], 1);
            assert_eq!(repaired["counts"]["reviewer_repairs"], 1);
            assert_eq!(repaired["counts"]["crew_rework"], 0);
            // One reviewed delivery each is below the review terms' minimum
            // support: the verdicts stay counted and rated, but score nothing.
            assert_eq!(card["review_min_support"], 30);
            for row in [accepted, repaired] {
                assert_eq!(
                    row["provisional_terms"],
                    json!(["first_pass_accepts", "review_rejects", "reviewer_repairs"])
                );
            }
            assert_eq!(accepted["per_100"]["first_pass_accepts"], 100);
            assert_eq!(repaired["per_100"]["reviewer_repairs"], 100);
            assert_eq!(
                accepted["score"], repaired["score"],
                "a single reviewed delivery does not separate two rows"
            );
            for row in rows {
                let weighted = as_f64(&row["counts"]["weighted_landed"]);
                assert_eq!(stat(row, "cost_per_weighted_landed"), json!(6.0 / weighted));
                assert_eq!(stat(row, "median_run_seconds"), 3600);
                assert_eq!(row["counts"]["weighted_landed"], 1);
                assert_eq!(row["expected"]["first_pass_accepts"], json!(0.5));
                assert_eq!(row["expected"]["reviewer_repairs"], json!(0.5));
            }
            fixture
                .runtime
                .stored()
                .insert_invocation_trace_record(&InvocationInsertParams {
                    agent_execution_id: Some(
                        fixture
                            .runtime
                            .stored()
                            .sqlite_store()
                            .unwrap()
                            .write(|tx| {
                                tx.invocation().insert_agent_execution(
                                    fixture.runtime.stored().stores().jobs().workspace_id(),
                                    "jrun-model-0",
                                    "implement_one",
                                    "codex",
                                    Some("model-0"),
                                    &orbit_types::telemetry::AgentExecutionIdentity {
                                        crew: Some("crew".into()),
                                        reasoning_effort: Some(
                                            orbit_types::identity::ReasoningEffort::Xhigh,
                                        ),
                                    },
                                )
                            })
                            .unwrap(),
                    ),
                    job_run_id: "jrun-model-0".into(),
                    account: None,
                    activity_id: "implement_one".into(),
                    agent: "codex".into(),
                    provider: None,
                    model: Some("model-0".into()),
                    task_ids: vec![ids[0].clone()],
                    trace: InvocationTrace {
                        provider_cost_usd: Some(12.0),
                        ..Default::default()
                    },
                })
                .unwrap();
            let next_facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let detail = agent_detail(
                &next_facts,
                AgentRole::Implementers,
                &query,
                "crew",
                Some("model-0"),
                std::time::Duration::ZERO,
            )
            .unwrap();
            assert_eq!(
                detail["row"]["score"], accepted["score"],
                "cost never enters the score"
            );
            assert_eq!(
                stat(&detail["row"], "cost_per_weighted_landed"),
                json!(18.0 / as_f64(&accepted["counts"]["weighted_landed"]))
            );
            let server = fixture.server(false);
            let http = json_ok(server.get(&format!(
                "/api/agents/implementers/detail?{WS}&crew=crew&model=model-0&min_support=1"
            )));
            assert_eq!(http["status"], "ok");
            assert_eq!(http["row"], detail["row"]);
            let efforts: std::collections::BTreeSet<_> = http["row"]["effort_breakdown"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["reasoning_effort"].to_string())
                .collect();
            assert_eq!(
                efforts,
                ["\"high\"".into(), "\"xhigh\"".into()]
                    .into_iter()
                    .collect()
            );
            assert_eq!(
                repaired["effort_breakdown"][0]["reasoning_effort"],
                Value::Null
            );
        },
    );
}

/// Partially priced work reports the covered-cohort cost per landed task
/// only at or above 80% measured-attempt coverage, while reporting
/// measured, unpriced and missing-run coverage over the counted attempts
/// behind it either way; below the threshold the cost stays unavailable,
/// a valid zero cost stays zero, and neither coverage nor pricing changes
/// scores or ranks.
#[test]
fn implementers_report_cost_coverage_and_covered_cohort_cost() {
    isolated(
        "agents::implementers_report_cost_coverage_and_covered_cohort_cost",
        || {
            use orbit_core::app::agent::{AgentQuery, agent_detail, agent_scorecard};
            use orbit_core::test_support::fixture_store::InvocationInsertParams;
            use orbit_types::telemetry::InvocationTrace;
            let fixture = Fixture::new();
            let now = Utc::now();
            let implementation_cost =
                |fixture: &Fixture, run: &str, cost: Option<f64>, task: &str| {
                    fixture
                        .runtime
                        .stored()
                        .insert_invocation_trace_record(&InvocationInsertParams {
                            agent_execution_id: None,
                            job_run_id: run.into(),
                            account: None,
                            activity_id: "implement_one".into(),
                            agent: "codex".into(),
                            provider: None,
                            model: None,
                            task_ids: vec![task.into()],
                            trace: InvocationTrace {
                                provider_cost_usd: cost,
                                ..Default::default()
                            },
                        })
                        .unwrap();
                };
            let landed_task = |fixture: &Fixture, title: &str| {
                add(
                    fixture,
                    Owned {
                        title,
                        orchestrator: None,
                        origin: None,
                        complexity: TaskComplexity::Medium,
                        status: TaskStatus::Done,
                        relations: vec![],
                    },
                )
            };
            // One priced local run for `coverage` and one with no local
            // implementation telemetry yet, both with no recorded model so
            // they share one row.
            let mut unpriced_task = None;
            for (run, priced) in [
                ("jrun-coverage-priced", true),
                ("jrun-coverage-unpriced", false),
            ] {
                let id = landed_task(&fixture, run);
                let start = now - Duration::hours(3);
                implementation_run(
                    &fixture,
                    run,
                    &id,
                    "coverage",
                    None,
                    start,
                    now - Duration::hours(2),
                );
                append(
                    &fixture,
                    &id,
                    start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                append(
                    &fixture,
                    &id,
                    now - Duration::hours(2),
                    "status_changed",
                    None,
                    Some(TaskStatus::Done),
                );
                if priced {
                    implementation_cost(&fixture, run, Some(6.0), &id);
                } else {
                    unpriced_task = Some(id);
                }
            }
            // One attempt pulled by another machine with no run recorded.
            let missing = landed_task(&fixture, "missing run");
            append(
                &fixture,
                &missing,
                now - Duration::hours(4),
                "crew_assigned",
                Some("assigned crew `coverage` from pool:medium"),
                None,
            );
            append(
                &fixture,
                &missing,
                now - Duration::hours(3),
                "pulled_by",
                Some(&json!({"machine_id": "hm_fixture"}).to_string()),
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &missing,
                now - Duration::hours(2),
                "status_changed",
                None,
                Some(TaskStatus::Done),
            );
            // A separate row whose only run cost a valid zero.
            let zero = landed_task(&fixture, "zero cost");
            let start = now - Duration::hours(3);
            implementation_run(
                &fixture,
                "jrun-zero",
                &zero,
                "zero",
                Some("zero-model"),
                start,
                now - Duration::hours(2),
            );
            append(
                &fixture,
                &zero,
                start,
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &zero,
                now - Duration::hours(2),
                "status_changed",
                None,
                Some(TaskStatus::Done),
            );
            implementation_cost(&fixture, "jrun-zero", Some(0.0), &zero);

            // Recovery and review rows share the delivery run but do not
            // describe the implementer's implementation cost. A provider may
            // report a dated name for the crew's model; the run's
            // implementation cost still belongs to the implementer.
            for (run, crew_model) in [
                ("jrun-attribution-priced", "priced-model"),
                ("jrun-attribution-missing", "missing-model"),
                ("jrun-attribution-variant", "variant-model"),
            ] {
                let task = landed_task(&fixture, run);
                implementation_run(
                    &fixture,
                    run,
                    &task,
                    crew_model,
                    Some(crew_model),
                    start,
                    now - Duration::hours(2),
                );
                append(
                    &fixture,
                    &task,
                    start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                append(
                    &fixture,
                    &task,
                    now - Duration::hours(2),
                    "status_changed",
                    None,
                    Some(TaskStatus::Done),
                );
            }
            for (run, model, activity, cost) in [
                (
                    "jrun-attribution-priced",
                    "priced-model",
                    "implement_one",
                    Some(4.0),
                ),
                (
                    "jrun-attribution-priced",
                    "review-model",
                    "landing_review",
                    None,
                ),
                (
                    "jrun-attribution-missing",
                    "recovery-model",
                    "final_recovery",
                    Some(9.0),
                ),
                (
                    "jrun-attribution-variant",
                    "variant-model-20261201",
                    "implement_one",
                    Some(3.0),
                ),
                (
                    "jrun-attribution-variant",
                    "recovery-model",
                    "step_failure_recovery",
                    Some(7.0),
                ),
            ] {
                fixture
                    .runtime
                    .stored()
                    .insert_invocation_trace_record(&InvocationInsertParams {
                        agent_execution_id: None,
                        job_run_id: run.into(),
                        account: None,
                        activity_id: activity.into(),
                        agent: "codex".into(),
                        provider: None,
                        model: Some(model.into()),
                        task_ids: vec![],
                        trace: InvocationTrace {
                            provider_cost_usd: cost,
                            ..Default::default()
                        },
                    })
                    .unwrap();
            }
            // A row at exactly 80% measured coverage: four priced landed
            // tasks at $2 each and one landed task whose run recorded no
            // implementation invocation. Its own recorded model keeps it
            // out of the model-unknown `coverage` row above. Its covered
            // cohort is the four priced tasks, so its cost per landed
            // task is $8 / 4 = $2 over the HTTP API too.
            for index in 0..4 {
                let run = format!("jrun-covered80-{index}");
                let id = landed_task(&fixture, &run);
                implementation_run(
                    &fixture,
                    &run,
                    &id,
                    "covered80",
                    Some("covered80-model"),
                    start,
                    now - Duration::hours(2),
                );
                append(
                    &fixture,
                    &id,
                    start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                append(
                    &fixture,
                    &id,
                    now - Duration::hours(2),
                    "status_changed",
                    None,
                    Some(TaskStatus::Done),
                );
                implementation_cost(&fixture, &run, Some(2.0), &id);
            }
            let covered80_missing = landed_task(&fixture, "covered80 missing run");
            implementation_run(
                &fixture,
                "jrun-covered80-missing",
                &covered80_missing,
                "covered80",
                Some("covered80-model"),
                start,
                now - Duration::hours(2),
            );
            append(
                &fixture,
                &covered80_missing,
                start,
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &covered80_missing,
                now - Duration::hours(2),
                "status_changed",
                None,
                Some(TaskStatus::Done),
            );
            let query = AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let card = agent_scorecard(
                &facts,
                AgentRole::Implementers,
                &query,
                std::time::Duration::ZERO,
            );
            let stat = |row: &Value, key: &str| {
                row["stats"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|stat| stat["key"] == key)
                    .unwrap()["value"]
                    .clone()
            };
            let by_model = |model: &str| {
                card["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["model"] == model)
                    .unwrap()
            };
            assert_eq!(
                stat(by_model("priced-model"), "cost_measured_attempts"),
                json!(1)
            );
            assert_eq!(
                stat(by_model("priced-model"), "cost_per_weighted_landed"),
                json!(4.0)
            );
            assert_eq!(
                stat(by_model("missing-model"), "cost_missing_run_attempts"),
                json!(1)
            );
            assert_eq!(
                stat(by_model("variant-model"), "cost_measured_attempts"),
                json!(1),
                "a provider-reported model variant still prices the run"
            );
            assert_eq!(
                stat(by_model("variant-model"), "cost_per_weighted_landed"),
                json!(3.0),
                "only the implementation invocation, never the recovery"
            );
            assert_eq!(
                stat(by_model("missing-model"), "cost_per_weighted_landed"),
                Value::Null
            );
            let coverage = card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["crew"] == "coverage")
                .unwrap()
                .clone();
            assert_eq!(
                stat(&coverage, "cost_per_weighted_landed"),
                Value::Null,
                "1 of 3 measured attempts is below the 80% coverage threshold, so no covered-cohort average is reported"
            );
            assert_eq!(
                stat(&coverage, "cost_coverage"),
                json!("1 measured · 0 unpriced · 2 missing telemetry of 3 counted attempts"),
                "a run with no local implementation invocation is missing, not unpriced"
            );
            assert_eq!(
                stat(&coverage, "cost_coverage_attempts"),
                json!(3),
                "the named denominator is the counted attempts behind the cost calculation"
            );
            assert_eq!(stat(&coverage, "cost_measured_attempts"), json!(1));
            assert_eq!(stat(&coverage, "cost_unpriced_attempts"), json!(0));
            assert_eq!(stat(&coverage, "cost_missing_run_attempts"), json!(2));
            let covered80 = card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["crew"] == "covered80")
                .unwrap()
                .clone();
            assert_eq!(
                stat(&covered80, "cost_per_weighted_landed"),
                json!(2.0),
                "at 80% coverage the covered cohort is the four priced landed tasks: $8 / 4, never $8 / 5"
            );
            assert_eq!(
                stat(&covered80, "cost_coverage"),
                json!("4 measured · 0 unpriced · 1 missing telemetry of 5 counted attempts")
            );
            assert_eq!(stat(&covered80, "cost_coverage_attempts"), json!(5));
            assert_eq!(stat(&covered80, "cost_measured_attempts"), json!(4));
            assert_eq!(stat(&covered80, "cost_unpriced_attempts"), json!(0));
            assert_eq!(stat(&covered80, "cost_missing_run_attempts"), json!(1));
            let zero_row = card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["crew"] == "zero")
                .unwrap();
            assert_eq!(
                stat(zero_row, "cost_per_weighted_landed"),
                json!(0.0),
                "valid zero spend stays zero"
            );
            assert_eq!(stat(zero_row, "cost_measured_attempts"), json!(1));
            let (score, rank) = (coverage["score"].clone(), coverage["rank"].clone());

            let server = fixture.server(false);
            let rank_payload = json_ok(server.get(&format!("/api/agents/rank?{WS}&live=true")));
            let missing_rank = rank_payload["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model"] == "missing-model")
                .unwrap();
            assert_eq!(missing_rank["cost"]["per_task"], Value::Null);
            assert_eq!(missing_rank["cost"]["coverage"], json!(0.0));
            let http_card = json_ok(server.get(&format!(
                "/api/agents/implementers/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(
                http_card["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["crew"] == "coverage")
                    .unwrap(),
                &coverage
            );
            assert_eq!(
                http_card["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["crew"] == "covered80")
                    .unwrap(),
                &covered80
            );
            let detail = agent_detail(
                &facts,
                AgentRole::Implementers,
                &query,
                "coverage",
                Some("model unknown"),
                std::time::Duration::ZERO,
            )
            .unwrap();
            assert_eq!(detail["row"], coverage);
            let http_detail = json_ok(server.get(&format!("/api/agents/implementers/detail?{WS}&crew=coverage&model=model%20unknown&min_support=1")));
            assert_eq!(http_detail["row"], coverage);

            // Recording the run's unpriced implementation invocation moves
            // it from missing to unpriced: coverage only, the cost stays
            // null below the 80% threshold and the score is unchanged.
            implementation_cost(
                &fixture,
                "jrun-coverage-unpriced",
                None,
                unpriced_task.as_deref().unwrap(),
            );
            let next = agent_scorecard(
                &orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap(),
                AgentRole::Implementers,
                &query,
                std::time::Duration::ZERO,
            );
            let next_coverage = next["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["crew"] == "coverage")
                .unwrap();
            assert_eq!(stat(next_coverage, "cost_per_weighted_landed"), Value::Null);
            assert_eq!(stat(next_coverage, "cost_measured_attempts"), json!(1));
            assert_eq!(stat(next_coverage, "cost_unpriced_attempts"), json!(1));
            assert_eq!(stat(next_coverage, "cost_missing_run_attempts"), json!(1));
            assert_eq!(
                (
                    next_coverage["score"].clone(),
                    next_coverage["rank"].clone()
                ),
                (score, rank),
                "cost coverage never changes score or rank"
            );
        },
    );
}

/// A task worked in an interactive session (moved by hand, no job run) has no
/// cost or run time. Before the execution split it joined its crew's row as a
/// missing run, suppressing that row's cost and inflating its units: the
/// implementer counts default to managed tasks, `execution` adds or isolates
/// interactive ones, cost always counts managed tasks only, and the header
/// shows each row's interactive and unclassified tasks whatever the scope.
#[test]
fn implementer_counts_default_to_managed_tasks_and_show_interactive_work_per_crew() {
    isolated(
        "agents::implementer_counts_default_to_managed_tasks_and_show_interactive_work_per_crew",
        || {
            use orbit_core::app::agent::{AgentQuery, agent_scorecard};
            use orbit_core::test_support::fixture_store::InvocationInsertParams;
            use orbit_types::telemetry::InvocationTrace;
            let fixture = Fixture::new();
            let now = Utc::now();
            let task = |fixture: &Fixture, title: &str, status: TaskStatus| {
                add(
                    fixture,
                    Owned {
                        title,
                        orchestrator: None,
                        origin: None,
                        complexity: TaskComplexity::Medium,
                        status,
                        relations: vec![],
                    },
                )
            };
            // Managed: a priced job run worked and landed it.
            let managed = task(&fixture, "managed", TaskStatus::Done);
            let start = now - Duration::hours(5);
            implementation_run(
                &fixture,
                "jrun-split-managed",
                &managed,
                "split",
                None,
                start,
                now - Duration::hours(4),
            );
            append(
                &fixture,
                &managed,
                start,
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &managed,
                now - Duration::hours(4),
                "status_changed",
                None,
                Some(TaskStatus::Done),
            );
            fixture
                .runtime
                .stored()
                .insert_invocation_trace_record(&InvocationInsertParams {
                    agent_execution_id: None,
                    job_run_id: "jrun-split-managed".into(),
                    account: None,
                    activity_id: "implement_one".into(),
                    agent: "codex".into(),
                    provider: None,
                    model: None,
                    task_ids: vec![managed.clone()],
                    trace: InvocationTrace {
                        provider_cost_usd: Some(4.0),
                        ..Default::default()
                    },
                })
                .unwrap();
            // Interactive: the same crew, moved through review to done by
            // hand with no job run; one regression names it.
            let interactive = task(&fixture, "interactive", TaskStatus::Done);
            append(
                &fixture,
                &interactive,
                now - Duration::hours(4),
                "crew_assigned",
                Some("assigned crew `split` by hand"),
                None,
            );
            for (hours, event, status) in [
                (3, "started", TaskStatus::InProgress),
                (2, "status_changed", TaskStatus::Review),
                (1, "status_changed", TaskStatus::Done),
            ] {
                append(
                    &fixture,
                    &interactive,
                    now - Duration::hours(hours),
                    event,
                    None,
                    Some(status),
                );
            }
            regression(
                &fixture,
                &interactive,
                RegressionNature::DefectInNew,
                RegressionEscape::NoTest,
            );
            // Unclassified: started by hand and not yet in review.
            let open = task(&fixture, "unclassified", TaskStatus::InProgress);
            append(
                &fixture,
                &open,
                now - Duration::hours(4),
                "crew_assigned",
                Some("assigned crew `split` by hand"),
                None,
            );
            append(
                &fixture,
                &open,
                now - Duration::hours(1),
                "started",
                None,
                Some(TaskStatus::InProgress),
            );

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let row = |execution: Option<&str>| {
                let query = AgentQuery::parse(Some("30d"), Some(1))
                    .unwrap()
                    .with_execution(execution)
                    .unwrap();
                let card = agent_scorecard(
                    &facts,
                    AgentRole::Implementers,
                    &query,
                    std::time::Duration::ZERO,
                );
                let row = card["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["crew"] == "split")
                    .cloned();
                (card, row)
            };
            let stat = |row: &Value, key: &str| {
                row["stats"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|stat| stat["key"] == key)
                    .unwrap()["value"]
                    .clone()
            };

            let (card, managed_row) = row(None);
            assert_eq!(card["execution"], "managed", "managed is the default");
            let managed_row = managed_row.expect("the managed task's row");
            assert_eq!(managed_row["units"], 1, "only the managed task counts");
            assert_eq!(stat(&managed_row, "cost_per_weighted_landed"), json!(4.0));
            assert_eq!(stat(&managed_row, "cost_missing_run_attempts"), json!(0));
            assert_eq!(
                card["execution_split"],
                json!([{
                    "crew": "split",
                    "crews": ["split"],
                    "model": "model unknown",
                    "reasoning_effort": "unknown",
                    "effort_label": "effort unknown",
                    "label": "model unknown @ effort unknown",
                    "managed_tasks": 1,
                    "interactive_tasks": 1,
                    "unclassified_tasks": 1,
                    "interactive_landed": 1,
                    "interactive_regressed": 1,
                }]),
                "interactive work stays visible per crew under the managed default"
            );

            let (_, all_row) = row(Some("all"));
            let all_row = all_row.expect("the combined row");
            assert_eq!(
                all_row["units"], 2,
                "managed and interactive, never unclassified"
            );
            assert_eq!(
                stat(&all_row, "cost_per_weighted_landed"),
                json!(4.0),
                "cost counts managed tasks only whatever the scope"
            );
            assert_eq!(stat(&all_row, "cost_coverage_attempts"), json!(1));

            let (_, interactive_row) = row(Some("interactive"));
            let interactive_row = interactive_row.expect("the interactive series");
            assert_eq!(interactive_row["units"], 1);
            assert_eq!(stat(&interactive_row, "cost_coverage_attempts"), json!(0));
            assert_eq!(stat(&interactive_row, "median_run_seconds"), Value::Null);

            let server = fixture.server(false);
            let http = json_ok(server.get(&format!(
                "/api/agents/implementers/scorecard?{WS}&window=30d&min_support=1&execution=all"
            )));
            assert_eq!(http["execution"], "all");
            assert_eq!(
                http["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["crew"] == "split")
                    .unwrap()["units"],
                2
            );
            let refused = server.get(&format!(
                "/api/agents/implementers/scorecard?{WS}&window=30d&execution=offline"
            ));
            assert_eq!(
                refused.status().as_u16(),
                400,
                "an unknown scope is refused"
            );
        },
    );
}

/// One fixture workspace, read through the runtime API and the routes: every
/// problem has exactly one owner or a Not scored reason and the attribution
/// totals are the problems behind the three roles; spec-caused problems
/// are Not scored; a task two crews worked charges each crew only for its
/// own attempt and credits the final run; a pulled attempt with no local run
/// charges the crew its history assigned; an incomplete, untested regression
/// stays off the implementer score while retaining its implementer
/// ownership; and every selection after the first scan is served from the cached scan.
#[test]
fn agent_scorecards_attribute_each_problem_once_and_serve_selections_from_one_scan() {
    isolated(
        "agents::agent_scorecards_attribute_each_problem_once_and_serve_selections_from_one_scan",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let hours = Duration::hours;
            let minutes = Duration::minutes;

            // opus: a landed initiative two crews implemented. luna's run
            // failed validation and was requeued by hand; sol's run landed.
            // The reviewer astra rejected sol's candidate, waiving one
            // finding, then accepted it.
            let shared = add(
                &fixture,
                Owned {
                    title: "two crews",
                    orchestrator: Some("opus"),
                    origin: Some(TaskOrigin::OrchestratorInitiative),
                    complexity: TaskComplexity::Medium,
                    status: TaskStatus::Done,
                    relations: vec![],
                },
            );
            let luna_start = now - hours(5);
            let sol_start = now - hours(3);
            implementation_run(
                &fixture,
                "jrun-luna",
                &shared,
                "luna",
                None,
                luna_start - Duration::seconds(1),
                now - hours(4),
            );
            implementation_run(
                &fixture,
                "jrun-sol",
                &shared,
                "sol",
                Some("gpt-sol"),
                sol_start - Duration::seconds(1),
                now - hours(2),
            );
            append(
                &fixture,
                &shared,
                luna_start,
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &shared,
                now - hours(4),
                "workflow_run_failed",
                Some("validation failed: 3 assertions"),
                Some(TaskStatus::Blocked),
            );
            append(
                &fixture,
                &shared,
                now - hours(4) + minutes(10),
                "operator_requeued",
                None,
                Some(TaskStatus::Backlog),
            );
            append(
                &fixture,
                &shared,
                sol_start,
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &shared,
                now - hours(2),
                "status_changed",
                Some("delivered by pull request #12 merged as abc1234"),
                Some(TaskStatus::Done),
            );
            comment(
                &fixture,
                &shared,
                "before-PR review settled attempt `rv-1`: verdict **reject** (2 findings)\n\
                 - Reviewer: crew `astra` (codex / gpt-astra)\n\
                 - `F1` [high, open] the handler drops errors\n\
                 - `F2` [low, disposed: accepted risk] a log line is noisy",
            );
            comment(
                &fixture,
                &shared,
                "before-landing review settled attempt `rv-2`: verdict **accept**\n\
                 - Reviewer: crew `astra` (codex / gpt-astra)",
            );

            // opus: a landed task whose description was edited mid-run.
            let edited = add(
                &fixture,
                Owned {
                    title: "edited mid-run",
                    orchestrator: Some("opus"),
                    origin: Some(TaskOrigin::OperatorRequest),
                    complexity: TaskComplexity::Low,
                    status: TaskStatus::Done,
                    relations: vec![],
                },
            );
            implementation_run(
                &fixture,
                "jrun-sol-2",
                &edited,
                "sol",
                Some("gpt-sol"),
                now - hours(2) - Duration::seconds(1),
                now - hours(1),
            );
            append(
                &fixture,
                &edited,
                now - hours(2),
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &edited,
                now - minutes(90),
                "updated",
                Some(&task_fields_updated_note(&[DESCRIPTION_DOCUMENT])),
                None,
            );
            append(
                &fixture,
                &edited,
                now - hours(1),
                "status_changed",
                Some("delivered by pull request #13 merged as def5678"),
                Some(TaskStatus::Done),
            );

            // opus: a run interrupted by the host, then requeued.
            let interrupted = add(
                &fixture,
                Owned {
                    title: "interrupted",
                    orchestrator: Some("opus"),
                    origin: Some(TaskOrigin::OperatorRequest),
                    complexity: TaskComplexity::Low,
                    status: TaskStatus::Backlog,
                    relations: vec![],
                },
            );
            append(
                &fixture,
                &interrupted,
                now - hours(6),
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &interrupted,
                now - hours(6) + minutes(10),
                "workflow_run_interrupted",
                None,
                Some(TaskStatus::Blocked),
            );
            append(
                &fixture,
                &interrupted,
                now - hours(6) + minutes(20),
                "operator_requeued",
                None,
                Some(TaskStatus::Backlog),
            );

            // opus: another machine pulled this task, so no local job run
            // records its attempt; history assigned it crew nova.
            let pulled = add(
                &fixture,
                Owned {
                    title: "pulled by another machine",
                    orchestrator: Some("opus"),
                    origin: None,
                    complexity: TaskComplexity::Low,
                    status: TaskStatus::Backlog,
                    relations: vec![],
                },
            );
            append(
                &fixture,
                &pulled,
                now - hours(8),
                "crew_assigned",
                Some("assigned crew `nova` from pool:low"),
                None,
            );
            append(
                &fixture,
                &pulled,
                now - hours(7),
                "pulled_by",
                Some(
                    &json!({
                        "machine_id": "hm_fixture",
                        "run_context": {
                            "run_id": "jrun-remote",
                            "job_name": "workspace_pull_pipeline",
                            "machine_name": "remote-mac",
                        },
                    })
                    .to_string(),
                ),
                Some(TaskStatus::InProgress),
            );
            append(
                &fixture,
                &pulled,
                now - hours(7) + minutes(30),
                "workflow_run_failed",
                Some("validation failed: build broke"),
                Some(TaskStatus::Blocked),
            );
            append(
                &fixture,
                &pulled,
                now - hours(7) + minutes(40),
                "operator_requeued",
                None,
                Some(TaskStatus::Backlog),
            );

            // sonnet: one rejected initiative, below the minimum support.
            add(
                &fixture,
                Owned {
                    title: "dropped initiative",
                    orchestrator: Some("sonnet"),
                    origin: Some(TaskOrigin::OrchestratorInitiative),
                    complexity: TaskComplexity::Hard,
                    status: TaskStatus::Rejected,
                    relations: vec![],
                },
            );

            // Regressions, each owned by the safeguard its escape names.
            regression(
                &fixture,
                &edited,
                RegressionNature::BrokeExisting,
                RegressionEscape::SpecAmbiguous,
            );
            regression(
                &fixture,
                &shared,
                RegressionNature::DefectInNew,
                RegressionEscape::ReviewMissed,
            );
            regression(
                &fixture,
                &edited,
                RegressionNature::BrokeExisting,
                RegressionEscape::Nondeterministic,
            );

            let query = orbit_core::app::agent::AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let before_no_test = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let implemented_before = orbit_core::app::agent::agent_scorecard(
                &before_no_test,
                AgentRole::Implementers,
                &query,
                std::time::Duration::ZERO,
            );
            let strip_before = orbit_core::app::agent::agent_attribution(
                &before_no_test,
                &query,
                std::time::Duration::ZERO,
            );
            rated_regression(
                &fixture,
                &shared,
                RegressionNature::Incomplete,
                RegressionEscape::NoTest,
                DefectSeverity::High,
            );

            // The runtime API: one owner per problem.
            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let owner_of = |task: &str, problem: Problem| -> Vec<(Owner, Option<String>)> {
                facts
                    .charges()
                    .iter()
                    .filter(|charge| charge.task_id == task && charge.problem == problem)
                    .map(|charge| (charge.owner, charge.crew.clone()))
                    .collect()
            };
            let implementer =
                |crew: &str| (Owner::Role(AgentRole::Implementers), Some(crew.into()));
            assert_eq!(
                owner_of(&shared, Problem::RepeatRun),
                vec![implementer("luna")],
                "the rerun followed luna's failed run"
            );
            assert_eq!(
                owner_of(&shared, Problem::OperatorRequeue),
                vec![implementer("luna")]
            );
            assert_eq!(
                owner_of(&shared, Problem::ReviewReject),
                vec![implementer("sol")],
                "the reject settled sol's candidate"
            );
            assert_eq!(
                owner_of(&shared, Problem::DisposedFinding),
                vec![(Owner::Role(AgentRole::Reviewers), Some("astra".into()))],
                "only the disposed finding counts against the reviewer"
            );
            assert_eq!(
                owner_of(&edited, Problem::SpecEdit),
                vec![(Owner::NotScored("spec"), None)],
                "no agent role scores task authorship"
            );
            assert_eq!(
                owner_of(&interrupted, Problem::OperatorRequeue),
                vec![(Owner::NotScored("infrastructure"), None)]
            );
            assert_eq!(
                owner_of(&pulled, Problem::OperatorRequeue),
                vec![implementer("nova")],
                "a pulled attempt charges the crew history assigned it"
            );
            let mut regressions: Vec<_> = facts
                .charges()
                .iter()
                .filter(|charge| charge.problem == Problem::Regression)
                .map(|charge| (charge.task_id.clone(), charge.owner, charge.crew.clone()))
                .collect();
            regressions.sort();
            let mut expected = vec![
                (
                    shared.clone(),
                    Owner::Role(AgentRole::Implementers),
                    Some("sol".into()),
                ),
                (
                    shared.clone(),
                    Owner::Role(AgentRole::Reviewers),
                    Some("astra".into()),
                ),
                (edited.clone(), Owner::NotScored("nondeterministic"), None),
                (edited.clone(), Owner::NotScored("spec"), None),
            ];
            expected.sort();
            assert_eq!(
                regressions, expected,
                "an incomplete, untested regression is the final implementer's; \
                 spec_ambiguous is Not scored"
            );

            // Each crew is charged only inside its own attempt, and the
            // landed credit goes to the final run.
            for charge in facts.charges().iter().filter(|charge| {
                charge.task_id == shared && charge.owner == Owner::Role(AgentRole::Implementers)
            }) {
                let (run, start) = match charge.crew.as_deref() {
                    Some("luna") => ("jrun-luna", luna_start),
                    Some("sol") => ("jrun-sol", sol_start),
                    other => panic!("only luna and sol worked the task: {other:?}"),
                };
                assert_eq!(charge.run_id.as_deref(), Some(run), "{charge:?}");
                assert_eq!(charge.anchor, start, "{charge:?}");
            }
            let pulled_charge = facts
                .charges()
                .iter()
                .find(|charge| charge.task_id == pulled)
                .unwrap();
            assert_eq!(pulled_charge.run_id.as_deref(), Some("jrun-remote"));
            assert_eq!(pulled_charge.model, None, "no run recorded the model");
            let credit = facts
                .credits()
                .iter()
                .find(|credit| credit.task_id == shared)
                .expect("the landed task is credited");
            assert_eq!(
                (
                    credit.crew.as_deref(),
                    credit.model.as_deref(),
                    credit.run_id.as_deref()
                ),
                (Some("sol"), Some("gpt-sol"), Some("jrun-sol"))
            );
            assert_eq!(
                facts
                    .credits()
                    .iter()
                    .filter(|credit| credit.task_id == shared)
                    .count(),
                1,
                "only the final run is credited"
            );

            let implemented = orbit_core::app::agent::agent_scorecard(
                &facts,
                AgentRole::Implementers,
                &query,
                std::time::Duration::ZERO,
            );
            assert_eq!(implemented["status"], "ok");
            assert!(
                implemented["terms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|term| term["key"] == "escaped_regressions"),
                "escaped regressions are a scored implementer term"
            );
            for row in implemented["rows"].as_array().unwrap() {
                let before = implemented_before["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|before| before["crew"] == row["crew"] && before["model"] == row["model"])
                    .unwrap();
                for term in [
                    "weighted_landed",
                    "first_pass_accepts",
                    "review_rejects",
                    "reviewer_repairs",
                    "crew_rework",
                ] {
                    assert_eq!(
                        row["counts"][term], before["counts"][term],
                        "a no_test regression enters escaped regressions only, not {term}: {row}"
                    );
                }
            }
            let sol = implemented["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["crew"] == "sol")
                .unwrap();
            assert_eq!(sol["units"], 2);
            assert_eq!(
                sol["counts"]["escaped_regressions"], 4.0,
                "only no_test reaches the implementer, weighted by its high severity; review_missed is the reviewer's"
            );
            assert_eq!(sol["counts"]["review_rejects"], 1);
            assert_eq!(
                sol["counts"]["first_pass_accepts"], 0,
                "a later accept does not erase the first reject"
            );
            assert_eq!(
                sol["counts"]["crew_rework"], 0,
                "the review reject is not also crew rework"
            );
            let luna = implemented["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model"] == "model unknown")
                .unwrap();
            assert_eq!(
                luna["crews"],
                json!(["luna", "nova"]),
                "units with no recorded model share the model-unknown row, crews as detail"
            );
            assert_eq!(
                luna["counts"]["weighted_landed"], 0,
                "landed credit goes only to the final implementer"
            );
            assert_eq!(
                luna["counts"]["crew_rework"], 3,
                "luna's rerun and requeue plus nova's pulled requeue, in one model-unknown row"
            );
            let cost = sol["stats"]
                .as_array()
                .unwrap()
                .iter()
                .find(|stat| stat["key"] == "cost_per_weighted_landed")
                .unwrap();
            assert!(
                cost["value"].is_null(),
                "missing telemetry is not free work"
            );

            // The routes: the first request scans, every later selection is
            // served from that scan.
            let server = fixture.counted_task_server();
            let before = server.task_query_trace().len();
            let implemented_http = json_ok(server.get(&format!(
                "/api/agents/implementers/scorecard?{WS}&window=30d&min_support=1"
            )));
            let cold = server.task_query_trace()[before..].to_vec();
            assert!(
                operations(&cold, "task_history_read") > 0,
                "the first request scans: {cold:?}"
            );
            let warm_from = server.task_query_trace().len();
            assert_eq!(implemented_http["rows"], implemented["rows"]);
            assert_eq!(implemented_http["terms"], implemented["terms"]);

            // Attribution retains unscored implementer context, independently of scores.
            let strip = json_ok(server.get(&format!("/api/agents/attribution?{WS}&window=30d")));
            let owners = &strip["owners"];
            assert_eq!(
                owners,
                &json!({
                    "implementers": 5,
                    "reviewers": 2,
                    "pilots": 0,
                    "not_scored": {
                        "count": 4,
                        "reasons": {"infrastructure": 1, "nondeterministic": 1, "spec": 2},
                    },
                }),
                "{strip}"
            );
            assert_eq!(strip["total"], 11);
            assert_eq!(strip_before["owners"]["implementers"], 4);
            assert_eq!(
                owners["implementers"],
                strip_before["owners"]["implementers"].as_u64().unwrap() + 1,
                "the no_test escape adds one Implementers-owned problem, regardless of severity"
            );
            for role in ["implementers", "reviewers", "pilots"] {
                let charged: u64 = strip["charged"][role]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["problems"].as_u64().unwrap())
                    .sum();
                assert_eq!(owners[role], charged, "{role} rows sum to its total");
            }
            assert!(
                strip["charged"]["implementers"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({"crew": "luna", "crews": ["luna", "nova"], "model": "model unknown", "reasoning_effort": "unknown", "effort_label": "effort unknown", "label": "model unknown @ effort unknown", "problems": 3})),
                "a run without a model is `model unknown`: {strip}"
            );

            let payload = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=all&min_support=1"
            )));
            assert_eq!(payload["status"], "ok", "{payload}");
            assert_eq!(payload["rows"], json!([]), "{payload}");
            assert!(
                !payload["terms"].as_array().unwrap().is_empty(),
                "{payload}"
            );
            assert_eq!(
                (&payload["window"], &payload["requested_window"]),
                (&json!("90d"), &json!("all"))
            );
            json_ok(server.get(&format!(
                "/api/agents/implementers/scorecard?{WS}&window=7d&min_support=1"
            )));
            // The model ranking slices the same scan. The fixture's work is
            // hours old, so only the live board sees it; a run without a
            // model is unattributed, and unrecorded measures are unmeasured.
            let rank = json_ok(server.get(&format!("/api/agents/rank?{WS}&live=true")));
            assert_eq!(
                (&rank["live"], &rank["provisional"]),
                (&json!(true), &json!(true))
            );
            assert!(
                rank["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["model"] == "gpt-sol" && row["eligible"] == false),
                "{rank}"
            );
            assert!(
                rank["unattributed"]["tasks"].as_u64().unwrap() >= 1,
                "{rank}"
            );
            assert_eq!(rank["qualified"], false, "{rank}");
            assert!(rank["measures"].as_array().unwrap().iter().any(|measure| {
                measure["key"] == "ci_failures" && measure["status"] == "unmeasured"
            }));
            let settled = json_ok(server.get(&format!("/api/agents/rank?{WS}")));
            assert_eq!(settled["rows"], json!([]), "{settled}");
            let warm = server.task_query_trace()[warm_from..].to_vec();
            assert_eq!(
                operations(&warm, "task_history_read"),
                0,
                "role, window, minimum support and detail changes reuse the scan: {warm:?}"
            );

            for refused in [
                format!("/api/agents/coders/scorecard?{WS}"),
                format!("/api/agents/orchestrators/scorecard?{WS}"),
                format!("/api/agents/implementers/scorecard?{WS}&window=1y"),
                format!("/api/agents/implementers/scorecard?{WS}&min_support=0"),
                format!("/api/agents/implementers/detail?{WS}"),
                format!("/api/agents/implementers/detail?{WS}&crew=nobody"),
                format!("/api/agents/attribution?{WS}&window=1y"),
                format!("/api/agents/rank?{WS}&settle_lag=soon"),
                format!("/api/agents/rank?{WS}&window=last50"),
            ] {
                let response = server.get(&refused);
                assert_eq!(response.status().as_u16(), 400, "{refused}");
                if refused.contains("crew=nobody") {
                    let body: Value = response.json().unwrap();
                    let message = body["error"].as_str().unwrap();
                    for part in [
                        "/api/agents/implementers/scorecard",
                        "window query parameter",
                        "no work in the window has no row",
                    ] {
                        assert!(message.contains(part), "{body}");
                    }
                    for part in ["--window", "orbit agent ", "orbit_agents_", "orbit.agents."] {
                        assert!(!message.contains(part), "{body}");
                    }
                }
            }
        },
    );
}

#[test]
fn count_windows_exclude_old_attempts_on_recently_commented_tasks() {
    isolated(
        "agents::count_windows_exclude_old_attempts_on_recently_commented_tasks",
        || {
            for with_recent in [false, true] {
                let fixture = Fixture::new();
                let now = Utc::now();
                let old_start = now - Duration::days(120);
                let old = add(
                    &fixture,
                    Owned {
                        title: "old work",
                        orchestrator: None,
                        origin: None,
                        complexity: TaskComplexity::Low,
                        status: TaskStatus::Done,
                        relations: vec![],
                    },
                );
                let path =
                    bundle_dir(&fixture, &old).join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
                let mut envelope: orbit_types::task::TaskEnvelopeV2 =
                    serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                envelope.created_at = old_start - Duration::days(1);
                envelope.updated_at = old_start;
                fs::write(&path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
                append(
                    &fixture,
                    &old,
                    old_start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                append(
                    &fixture,
                    &old,
                    old_start + Duration::hours(1),
                    "status_changed",
                    None,
                    Some(TaskStatus::Done),
                );
                comment(&fixture, &old, "recent comment");
                let recent_start = now - Duration::days(2);
                if with_recent {
                    let recent = add(
                        &fixture,
                        Owned {
                            title: "recent work",
                            orchestrator: None,
                            origin: None,
                            complexity: TaskComplexity::Low,
                            status: TaskStatus::Done,
                            relations: vec![],
                        },
                    );
                    implementation_run(
                        &fixture,
                        "jrun-recent",
                        &recent,
                        "recent",
                        Some("model"),
                        recent_start - Duration::seconds(1),
                        recent_start + Duration::hours(1),
                    );
                    append(
                        &fixture,
                        &recent,
                        recent_start,
                        "started",
                        None,
                        Some(TaskStatus::InProgress),
                    );
                    append(
                        &fixture,
                        &recent,
                        recent_start + Duration::hours(1),
                        "status_changed",
                        None,
                        Some(TaskStatus::Done),
                    );
                }
                let server = fixture.server(false);
                for (window, size) in [
                    ("last50", 50),
                    ("last200", 200),
                    ("last500", 500),
                    ("last1000", 1000),
                    ("90d", 0),
                ] {
                    let response = json_ok(server.get(&format!(
                        "/api/agents/implementers/scorecard?{WS}&window={window}&min_support=1"
                    )));
                    let since = DateTime::parse_from_rfc3339(response["since"].as_str().unwrap())
                        .unwrap()
                        .with_timezone(&Utc);
                    if size > 0 {
                        assert_eq!(response["window_attempts"], size);
                        let expected = if with_recent {
                            recent_start
                        } else {
                            DateTime::parse_from_rfc3339(response["computed_at"].as_str().unwrap())
                                .unwrap()
                                .with_timezone(&Utc)
                                - Duration::days(90)
                        };
                        assert_eq!(
                            since.timestamp(),
                            expected.timestamp(),
                            "{window}: {response}"
                        );
                    } else {
                        assert!(response["window_attempts"].is_null());
                    }
                    let rows = response["rows"].as_array().unwrap();
                    assert_eq!(rows.len(), usize::from(with_recent), "{window}: {response}");
                    if with_recent {
                        assert_eq!(rows[0]["crew"], "recent");
                        assert_eq!(rows[0]["units"], 1);
                    }
                }
            }
        },
    );
}

/// `window` on the CI-failures read is `all` or a duration: an RFC 3339
/// instant is refused with the documented window error, not served as the
/// window start.
#[test]
fn ci_failures_window_rejects_rfc3339_instants() {
    isolated(
        "agents::ci_failures_window_rejects_rfc3339_instants",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);
            for window in ["all", "30d"] {
                let served =
                    json_ok(server.get(&format!("/api/agents/ci-failures?{WS}&window={window}")));
                assert_eq!(served["window"], window, "{served}");
            }
            for window in ["2026-11-01T00:00:00Z", "1y"] {
                let response = server.get(&format!("/api/agents/ci-failures?{WS}&window={window}"));
                assert_eq!(response.status().as_u16(), 400, "{window}");
                let body: Value = response.json().unwrap();
                let message = body["error"].as_str().unwrap();
                assert!(
                    message.contains("window must be all or a duration"),
                    "{body}"
                );
            }
        },
    );
}

#[test]
fn landing_pr_and_spec_escalation_read_typed_records_not_prose() {
    use orbit_core::app::agent::agent_scan;
    use orbit_types::task::{
        ExternalRef, FINAL_RECOVERY_DECIDED_EVENT, RecordedEscalation, RecordedFinalRecovery,
        TaskDecision,
    };
    use orbit_types::workflow::RecoveryFault;
    use orbit_types::workflow::handoff::{
        EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence, LANDING_COMPLETED_EVENT,
    };

    isolated(
        "agents::landing_pr_and_spec_escalation_read_typed_records_not_prose",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let append_with_decision =
                |task_id: &str,
                 at: DateTime<Utc>,
                 event: &str,
                 note: Option<&str>,
                 to_status: Option<TaskStatus>,
                 decision: Option<TaskDecision>| {
                    let path = bundle_dir(&fixture, task_id).join(TASK_EVENTS_FILE_NAME);
                    let rows = fs::read_to_string(&path).unwrap().lines().count();
                    let row = TaskEventRowV2 {
                        actor: None,
                        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                        event_id: format!("EV-{:04}", rows + 1),
                        at,
                        by: "system".into(),
                        event_type: event.into(),
                        note: note.map(str::to_string),
                        from_status: None,
                        to_status,
                        operation_id: None,
                        decision,
                        surface: None,
                        caller: None,
                    };
                    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
                    writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
                };

            let add_done_with_prs = |title: &str| {
                let id = task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "agent scorecard fixture".into(),
                        orchestrator: Some("opus".into()),
                        origin: Some(TaskOrigin::OperatorRequest),
                        complexity: TaskComplexity::Low,
                        status: Some(TaskStatus::Backlog),
                        external_refs: vec![
                            ExternalRef::github_pr("99").unwrap(),
                            ExternalRef::github_pr("100").unwrap(),
                        ],
                        ..Default::default()
                    },
                )
                .unwrap()
                .id
                .to_string();
                task::force_update_task_with_identity(
                    &fixture.runtime,
                    &id,
                    TaskUpdateParams {
                        status: Some(TaskStatus::Done),
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .unwrap();
                id
            };

            // 1. Free-text note quoting "pull request #99" on Done has no effect:
            // landing_pr returns None, so neither PR is treated as the landing PR.
            let prose_done = add_done_with_prs("prose done note");
            append_with_decision(
                &prose_done,
                now - Duration::minutes(50),
                "status_changed",
                Some("Quoted prose: delivered by pull request #99 merged as abcdef1"),
                Some(TaskStatus::Done),
                None,
            );

            // 1b. The completion note written before the typed decision still
            // names its landing PR, so #99 is the one closed without merging.
            let old_note_done = add_done_with_prs("untyped completion note");
            append_with_decision(
                &old_note_done,
                now - Duration::minutes(45),
                "status_changed",
                Some(&format!(
                    "completion authorized by operator 'dana' for run jrun-old; delivered by \
                     pull request #100 merged as {}",
                    "d".repeat(40)
                )),
                Some(TaskStatus::Done),
                None,
            );

            // 1c. The same words quoted inside another note give no number.
            let quoted_note_done = add_done_with_prs("quoted completion note");
            append_with_decision(
                &quoted_note_done,
                now - Duration::minutes(42),
                "status_changed",
                Some(&format!(
                    "Reopened after the note read completion authorized by run jrun-old; \
                     delivered by pull request #99 merged as {}",
                    "e".repeat(40)
                )),
                Some(TaskStatus::Done),
                None,
            );

            // 2. Typed PullRequestDelivered identifies PR #100 even when the note
            // quotes "pull request #99".
            let typed_delivered = add_done_with_prs("typed pull_request_delivered");
            append_with_decision(
                &typed_delivered,
                now - Duration::minutes(40),
                "status_changed",
                Some("Superseded pull request #99"),
                Some(TaskStatus::Done),
                Some(TaskDecision::PullRequestDelivered(
                    orbit_types::task::PullRequestDeliveryEvidence {
                        pr_number: 100,
                        merge_commit: "a".repeat(40),
                    },
                )),
            );

            // 3. Typed ExternalMergeSettled identifies PR #100 over quoted prose.
            let typed_external = add_done_with_prs("typed external_merge_settled");
            append_with_decision(
                &typed_external,
                now - Duration::minutes(30),
                EXTERNAL_MERGE_SETTLED_EVENT,
                Some("Quoted pull request #99"),
                Some(TaskStatus::Done),
                Some(TaskDecision::ExternalMergeSettled(
                    ExternalMergeSettlementEvidence {
                        pr_number: 100,
                        base_branch: "agent-main".into(),
                        merge_commit: "b".repeat(40),
                    },
                )),
            );

            // 4. Structured landing_completed JSON identifies PR #100.
            let typed_landing = add_done_with_prs("typed landing_completed");
            append_with_decision(
                &typed_landing,
                now - Duration::minutes(20),
                LANDING_COMPLETED_EVENT,
                Some(
                    &json!({
                        "delivery": {
                            "pr_number": "100",
                            "merge_commit": "c".repeat(40),
                        }
                    })
                    .to_string(),
                ),
                Some(TaskStatus::Done),
                None,
            );

            // 5. Final-recovery escalation whose note mentions "criterion" and
            // "criteria" with Infrastructure fault MUST NOT emit CriteriaEscalation.
            let prose_escalation = add(
                &fixture,
                Owned {
                    title: "prose criteria escalation",
                    orchestrator: Some("opus"),
                    origin: Some(TaskOrigin::OperatorRequest),
                    complexity: TaskComplexity::Low,
                    status: TaskStatus::Blocked,
                    relations: vec![],
                },
            );
            append_with_decision(
                &prose_escalation,
                now - Duration::minutes(15),
                FINAL_RECOVERY_DECIDED_EVENT,
                Some("final_recovery (run_id=jrun-prose): outcome=escalated"),
                None,
                Some(TaskDecision::FinalRecovery {
                    run_id: "jrun-prose".into(),
                    decision: "escalate".into(),
                    outcome: RecordedFinalRecovery::Escalated {
                        reason: None,
                        escalation: None,
                    },
                    fault: RecoveryFault::Infrastructure,
                    fault_evidence: "network timed out".into(),
                    fault_judged_by: None,
                }),
            );
            append_with_decision(
                &prose_escalation,
                now - Duration::minutes(15),
                "final_recovery_escalated",
                Some(
                    "final recovery (run_id=jrun-prose) escalated: criterion 1 and criteria 2 \
                     were checked before the runner timed out",
                ),
                Some(TaskStatus::Blocked),
                Some(TaskDecision::RunTransition {
                    run_id: "jrun-prose".into(),
                    failure: None,
                }),
            );

            // 6. Final-recovery escalation paired with RecoveryFault::Specification
            // MUST emit CriteriaEscalation even without the words criterion/criteria.
            let typed_spec = add(
                &fixture,
                Owned {
                    title: "typed specification escalation",
                    orchestrator: Some("opus"),
                    origin: Some(TaskOrigin::OperatorRequest),
                    complexity: TaskComplexity::Low,
                    status: TaskStatus::Blocked,
                    relations: vec![],
                },
            );
            append_with_decision(
                &typed_spec,
                now - Duration::minutes(10),
                FINAL_RECOVERY_DECIDED_EVENT,
                Some("final_recovery (run_id=jrun-spec): outcome=escalated"),
                None,
                Some(TaskDecision::FinalRecovery {
                    run_id: "jrun-spec".into(),
                    decision: "escalate".into(),
                    outcome: RecordedFinalRecovery::Escalated {
                        reason: None,
                        escalation: None,
                    },
                    fault: RecoveryFault::Specification,
                    fault_evidence: "contradictory requirement".into(),
                    fault_judged_by: None,
                }),
            );
            append_with_decision(
                &typed_spec,
                now - Duration::minutes(10),
                "final_recovery_escalated",
                Some("final recovery (run_id=jrun-spec) escalated: conflicting requirement"),
                Some(TaskStatus::Blocked),
                Some(TaskDecision::RunTransition {
                    run_id: "jrun-spec".into(),
                    failure: None,
                }),
            );

            // 7. A recorded Implementer fault stays crew rework even when the
            // escalation diagnosis quotes an infrastructure phrase; an Unknown
            // fault with the same diagnosis stays infrastructure.
            let quoting_diagnosis = "The candidate's parser rejects valid input with \
                                     `invalid token`; its unit test fails.";
            let escalate_and_requeue = |title: &str, run_id: &str, fault: RecoveryFault| {
                let id = add(
                    &fixture,
                    Owned {
                        title,
                        orchestrator: Some("opus"),
                        origin: Some(TaskOrigin::OperatorRequest),
                        complexity: TaskComplexity::Low,
                        status: TaskStatus::Backlog,
                        relations: vec![],
                    },
                );
                let start = now - Duration::minutes(8);
                implementation_run(
                    &fixture,
                    run_id,
                    &id,
                    "sol",
                    Some("model"),
                    start - Duration::seconds(1),
                    start + Duration::minutes(1),
                );
                append_with_decision(
                    &id,
                    start,
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                    None,
                );
                append_with_decision(
                    &id,
                    start + Duration::minutes(1),
                    FINAL_RECOVERY_DECIDED_EVENT,
                    Some(&format!(
                        "final_recovery (run_id={run_id}): outcome=escalated"
                    )),
                    None,
                    Some(TaskDecision::FinalRecovery {
                        run_id: run_id.into(),
                        decision: "escalate".into(),
                        outcome: RecordedFinalRecovery::Escalated {
                            reason: None,
                            escalation: Some(Box::new(RecordedEscalation {
                                summary: "The parser test failed on valid input.".into(),
                                diagnosis: quoting_diagnosis.into(),
                                facts: None,
                                next_action: None,
                            })),
                        },
                        fault,
                        fault_evidence: "see diagnosis".into(),
                        fault_judged_by: None,
                    }),
                );
                append_with_decision(
                    &id,
                    start + Duration::minutes(1),
                    "final_recovery_escalated",
                    Some(&format!(
                        "final recovery (run_id={run_id}) escalated: The parser test failed on valid input."
                    )),
                    Some(TaskStatus::Blocked),
                    Some(TaskDecision::RunTransition {
                        run_id: run_id.into(),
                        failure: None,
                    }),
                );
                append_with_decision(
                    &id,
                    start + Duration::minutes(2),
                    "operator_requeued",
                    Some("requeued for retry"),
                    Some(TaskStatus::Backlog),
                    None,
                );
                id
            };
            let implementer_quoting = escalate_and_requeue(
                "implementer escalation quoting invalid token",
                "jrun-impl-quote",
                RecoveryFault::Implementer,
            );
            let unknown_quoting = escalate_and_requeue(
                "unknown escalation quoting invalid token",
                "jrun-unknown-quote",
                RecoveryFault::Unknown,
            );

            let facts = agent_scan(&fixture.runtime).unwrap();
            let unmerged_details = |id: &str| -> Vec<String> {
                facts
                    .charges()
                    .iter()
                    .filter(|charge| charge.task_id == id && charge.problem == Problem::UnmergedPr)
                    .map(|charge| charge.detail.clone())
                    .collect()
            };
            assert!(
                unmerged_details(&prose_done).is_empty(),
                "free-text 'pull request #99' must not identify a landing PR"
            );
            assert!(
                unmerged_details(&quoted_note_done).is_empty(),
                "a quoted completion note must not identify a landing PR"
            );
            for (label, id) in [
                ("untyped completion note", &old_note_done),
                ("PullRequestDelivered", &typed_delivered),
                ("ExternalMergeSettled", &typed_external),
                ("landing_completed", &typed_landing),
            ] {
                assert_eq!(
                    unmerged_details(id),
                    vec!["PR #99 closed without merging".to_string()],
                    "{label} must recognize PR #100 as the landing PR and leave only #99 unmerged"
                );
            }

            assert!(
                !facts.charges().iter().any(|charge| {
                    charge.task_id == prose_escalation
                        && charge.problem == Problem::CriteriaEscalation
                }),
                "quoted 'criterion'/'criteria' with Infrastructure fault must not emit CriteriaEscalation"
            );
            assert!(
                facts.charges().iter().any(|charge| {
                    charge.task_id == typed_spec && charge.problem == Problem::CriteriaEscalation
                }),
                "RecoveryFault::Specification must emit CriteriaEscalation without prose keywords"
            );
            let requeue_owner = |id: &str| {
                facts
                    .charges()
                    .iter()
                    .find(|charge| {
                        charge.task_id == id && charge.problem == Problem::OperatorRequeue
                    })
                    .map(|charge| charge.owner)
            };
            assert_eq!(
                requeue_owner(&implementer_quoting),
                Some(Owner::Role(AgentRole::Implementers)),
                "RecoveryFault::Implementer with quoted 'invalid token' must charge crew rework"
            );
            assert_eq!(
                requeue_owner(&unknown_quoting),
                Some(Owner::NotScored("infrastructure")),
                "RecoveryFault::Unknown with quoted 'invalid token' must stay infrastructure"
            );
        },
    );
}
