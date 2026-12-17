//! Analytics › Metrics trends [ORB-15746]: implement_one durations, terminal
//! task transitions and filed defects, bucketed on the clock and scoped to the
//! workspace.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::gc::test_support as gc;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_store;
use orbit_core::test_support::fixture_store::contract::InvocationInsertParams;
use orbit_types::task::{
    TaskComplexity, TaskEventRowV2, TaskRelation, TaskRelationType, TaskStatus, TaskType,
};
use orbit_types::telemetry::{InvocationTrace, TokenUsage, ToolCallTrace};
use orbit_types::workflow::PipelineState;
use orbit_types::workflow::{JobRunState, JobRunStep, JobTargetType};
use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

const WS: &str = "workspace=ws_http_fixture";

const MINUTE_MS: u64 = 60_000;

#[test]
fn diff_stats_keeps_named_crews_distinct_from_attribution_buckets() {
    isolated(
        "metrics_trends::diff_stats_keeps_named_crews_distinct_from_attribution_buckets",
        || {
            use orbit_core::test_support::fixture_store::contract::{
                DiffClassCounts, LandedDiffSource, LandedDiffStats,
            };

            let fixture = Fixture::new();
            let store = fixture.runtime.stored().sqlite_store().unwrap();
            let now = Utc::now();
            let deliveries = [
                (Some("other"), 2),
                (Some("other"), 3),
                (Some("unknown"), 5),
                (Some("unknown"), 7),
                (None, 11),
                (Some("peer-a"), 13),
                (Some("peer-b"), 17),
                (Some("peer-c"), 19),
                (Some("peer-d"), 23),
                (Some("peer-e"), 29),
                (Some("peer-f"), 31),
            ];
            for (index, (crew, added)) in deliveries.into_iter().enumerate() {
                let task_id = add_task(&fixture, TaskComplexity::Medium, TaskStatus::Done);
                assert!(
                    store
                        .write(|tx| {
                            tx.landed_diff().put(&LandedDiffStats {
                                workspace_id: "ws_http_fixture".into(),
                                task_id,
                                base_commit: format!("{:040x}", 2 * index),
                                landed_commit: format!("{:040x}", 2 * index + 1),
                                landed_at: now,
                                recorded_at: now,
                                job_run_id: None,
                                source: LandedDiffSource::Landing,
                                crew: crew.map(str::to_string),
                                model: None,
                                complexity: Some("medium".into()),
                                task_type: None,
                                code: DiffClassCounts {
                                    added,
                                    deleted: 0,
                                    files: 1,
                                },
                                tests: DiffClassCounts::default(),
                                other: DiffClassCounts::default(),
                                reviewable: None,
                            })
                        })
                        .unwrap()
                );
            }
            let server = fixture.server(false);
            let body = json_ok(server.get(&format!(
                "/api/diagnostics/diff_stats?{WS}&since=7d&complexity=medium"
            )));
            let crews = body["crews"].as_array().unwrap();
            let named_unknown = crews
                .iter()
                .find(|row| row["crews"] == json!(["unknown"]))
                .unwrap();
            assert_eq!(
                named_unknown["total"]["n"], 2,
                "unassigned work has its own series"
            );
            let ids = crews
                .iter()
                .map(|row| row["series_id"].as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(ids.len(), crews.len());
            for (id, n, added, names) in [
                ("crew:other", 2, 5, json!(["other"])),
                ("crew:unknown", 2, 12, json!(["unknown"])),
                ("unassigned", 1, 11, json!([])),
                ("folded", 2, 60, json!(["peer-e", "peer-f"])),
            ] {
                let row = crews.iter().find(|row| row["series_id"] == id).unwrap();
                assert_eq!(row["crews"], names);
                assert_eq!(row["total"]["n"], n);
                assert_eq!(row["total"]["sum"]["code_added"], added);
                assert!(
                    row["points"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|point| point["sum"]["code_added"] == added)
                );
            }
            let sum = |measure: fn(&Value) -> &Value| {
                crews
                    .iter()
                    .map(|row| measure(row).as_u64().unwrap())
                    .sum::<u64>()
            };
            assert_eq!(sum(|row| &row["total"]["n"]), body["overall"]["total"]["n"]);
            assert_eq!(
                sum(|row| &row["total"]["sum"]["code_added"]),
                body["overall"]["total"]["sum"]["code_added"]
            );
        },
    );
}

pub(super) fn add_task(
    fixture: &Fixture,
    complexity: TaskComplexity,
    status: TaskStatus,
) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: format!("{complexity:?} {status:?} metrics fixture"),
            description: "metrics trend fixture".into(),
            complexity,
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

/// One finished implement_one run, then moved to `at` (and, for `partition`,
/// to another workspace's rows) the way only the store can.
fn record_run(
    fixture: &Fixture,
    run: &str,
    task: Option<&str>,
    minutes: u64,
    at: DateTime<Utc>,
    partition: Option<&str>,
) {
    outcome(fixture, run, at, JobRunState::Success, "performed");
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
            model: Some("gpt-6.1-sol".into()),
            task_ids: task.map(str::to_string).into_iter().collect(),
            trace: InvocationTrace {
                duration_ms: minutes * MINUTE_MS,
                ..Default::default()
            },
        })
        .unwrap();
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE invocations SET ts = ?1, workspace_id = COALESCE(?2, workspace_id)
                     WHERE id = (SELECT MAX(id) FROM invocations WHERE job_run_id = ?3)",
                    (at.to_rfc3339(), partition, run),
                )
                .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}

fn outcome(fixture: &Fixture, name: &str, at: DateTime<Utc>, state: JobRunState, decision: &str) {
    let run = fixture.seed_run(name, "task_pr_pipeline", state);
    let mut pipeline = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
    pipeline.pipeline["commit"] = json!({
        "phase": "commit", "decision": decision, "committed": decision == "performed",
    });
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    let workspace = fixture.runtime.base().workspace_id().unwrap();
    store
        .write(|tx| tx.job_run().put(&workspace, &run, Some(&pipeline)))
        .unwrap();
    store
        .write(|tx| {
            tx.job_run().put_step(
                &workspace,
                &run.run_id,
                &JobRunStep {
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "implement_one".into(),
                    started_at: Some(at - Duration::hours(1)),
                    finished_at: Some(at + Duration::seconds(1)),
                    duration_ms: None,
                    exit_code: Some(0),
                    agent_response_json: None,
                    state,
                    error_code: None,
                    failure_code: None,
                    error_message: None,
                    lock_wait_ms: None,
                },
            )
        })
        .unwrap();
}

#[test]
fn implement_one_outcome_filters_every_aggregation_and_retry_attempt() {
    isolated(
        "metrics_trends::implement_one_outcome_filters_every_aggregation_and_retry_attempt",
        || {
            let fixture = Fixture::new();
            let task = add_task(&fixture, TaskComplexity::Hard, TaskStatus::Backlog);
            let at = Utc::now() - Duration::hours(2);
            record_run(&fixture, "candidate", Some(&task), 20, at, None);
            for (name, state, decision) in [
                ("failed", JobRunState::Failed, "performed"),
                ("cancelled", JobRunState::Cancelled, "performed"),
                ("interrupted", JobRunState::Interrupted, "performed"),
                ("timeout", JobRunState::Timeout, "performed"),
                ("skipped", JobRunState::Skipped, "performed"),
                ("running", JobRunState::Running, "performed"),
                ("review", JobRunState::Success, "skipped_no_diff_expected"),
                ("no-op", JobRunState::Success, "verified_no_diff"),
                ("landed", JobRunState::Success, "verified_already_landed"),
            ] {
                record_run(&fixture, name, Some(&task), 100, at, None);
                outcome(&fixture, name, at, state, decision);
            }
            // A retry can preserve the step's original start time: an earlier
            // invocation inside that same interval must not inherit its success.
            record_run(
                &fixture,
                "candidate",
                Some(&task),
                90,
                at - Duration::minutes(5),
                None,
            );
            outcome(&fixture, "candidate", at, JobRunState::Success, "performed");
            record_run(
                &fixture,
                "previous-ok",
                Some(&task),
                30,
                at - Duration::hours(30),
                None,
            );
            record_run(
                &fixture,
                "previous-review",
                Some(&task),
                100,
                at - Duration::hours(30),
                None,
            );
            outcome(
                &fixture,
                "previous-review",
                at - Duration::hours(30),
                JobRunState::Success,
                "skipped_no_diff_expected",
            );
            // Invocation-only history is unknown; a foreign successful run with the
            // same id cannot supply outcome evidence for this workspace.
            record_run(&fixture, "unknown", Some(&task), 100, at, None);
            let foreign = fixture.seed_run("unknown", "task_pr_pipeline", JobRunState::Success);
            let mut foreign_pipeline =
                PipelineState::new(foreign.run_id.clone(), foreign.job_id.clone(), json!({}));
            foreign_pipeline.pipeline["commit"] = json!({"decision":"performed", "committed":true});
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run()
                        .put("foreign", &foreign, Some(&foreign_pipeline))
                })
                .unwrap();
            fixture.runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
            tx.connection().execute("DELETE FROM job_run_states WHERE workspace_id = 'ws_http_fixture' AND run_id = 'unknown'", [])
                .map_err(|e| orbit_common::OrbitError::Store(e.to_string()))?;
            Ok(())
        }).unwrap();

            fixture.runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
                tx.connection().execute("UPDATE job_runs SET commit_decision = NULL, commit_committed = NULL WHERE workspace_id = 'ws_http_fixture' AND run_id = 'unknown'", [])
                    .map_err(|e| orbit_common::OrbitError::Store(e.to_string()))?;
                Ok(())
            }).unwrap();
            let server = fixture.server(false);
            let path = format!("/api/diagnostics/implement_one?since=24h&{WS}");
            let default = json_ok(server.get(&path));
            let succeeded = json_ok(server.get(&format!("{path}&outcome=succeeded")));
            for filtered in [&default, &succeeded] {
                assert_eq!(filtered["outcome"], "succeeded");
                assert_eq!(filtered["current"]["all"], stats(1, 20, 20, 20));
                assert_eq!(filtered["current"]["hard"], stats(1, 20, 20, 20));
                assert_eq!(filtered["previous"]["all"], stats(1, 30, 30, 30));
                assert_eq!(bucket_of(filtered, at)["all"]["n"], 1);
                assert_eq!(filtered["actors"][0]["n"], 1);
                assert_eq!(
                    filtered["actors"][0]["previous_avg"],
                    json!((30 * MINUTE_MS) as f64)
                );
                assert_eq!(filtered["slowest"].as_array().unwrap().len(), 1);
                assert_eq!(filtered["slowest"][0]["duration_ms"], 20 * MINUTE_MS);
                assert_eq!(filtered["implement_one_by_complexity"][0]["n"], 2);
            }
            let all = json_ok(server.get(&format!("{path}&outcome=all")));
            assert_eq!(all["outcome"], "all");
            assert_eq!(all["current"]["all"]["n"], 12);
            assert_eq!(all["previous"]["all"]["n"], 2);
            assert_eq!(
                all["buckets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|bucket| bucket["all"]["n"].as_u64().unwrap_or(0))
                    .sum::<u64>(),
                12
            );
            assert_eq!(all["actors"][0]["n"], 12);
            assert_eq!(all["slowest"][0]["duration_ms"], 100 * MINUTE_MS);
            assert_eq!(all["implement_one_by_complexity"][0]["n"], 14);
            assert_eq!(
                server
                    .get(&format!("{path}&outcome=bogus"))
                    .status()
                    .as_u16(),
                400
            );
        },
    );
}

/// Rewrites `task`'s recorded events. The bundle's clock is not settable from
/// outside, so a fixture dates history directly.
pub(super) fn rewrite_task_events(
    fixture: &Fixture,
    task: &str,
    edit: impl FnOnce(&mut Vec<TaskEventRowV2>),
) {
    let path = task_events_path(fixture, task);
    let mut events: Vec<TaskEventRowV2> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    edit(&mut events);
    let text: String = events
        .iter()
        .map(|event| serde_json::to_string(event).unwrap() + "\n")
        .collect();
    std::fs::write(path, text).unwrap();
}

pub(super) fn task_events_path(fixture: &Fixture, task: &str) -> std::path::PathBuf {
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    registry
        .find_task_binding(task)
        .unwrap()
        .unwrap()
        .canonical_path
        .join("events.jsonl")
}

/// Points the index row of `task` at `status` and `last_write`.
pub(super) fn index_terminal_row(
    fixture: &Fixture,
    task: &str,
    status: TaskStatus,
    last_write: DateTime<Utc>,
) {
    let index =
        rusqlite::Connection::open(fixture.global.join("tasks").join("index.sqlite")).unwrap();
    let changed = index
        .execute(
            "UPDATE task_bundle_index SET status = ?1, updated_at = ?2, terminal_month = ?3
             WHERE task_id = ?4",
            (
                status.to_string(),
                last_write.to_rfc3339(),
                last_write.format("%Y-%m").to_string(),
                task,
            ),
        )
        .unwrap();
    assert_eq!(changed, 1, "index row for {task}");
}

/// Closes `task` at `at`: its latest status event enters `status` then, and the
/// index row, which only bounds that time, matches it. Archiving is not a
/// creation status, so the event and the row are written directly.
pub(super) fn close_at(fixture: &Fixture, task: &str, status: TaskStatus, at: DateTime<Utc>) {
    rewrite_task_events(fixture, task, |events| {
        let entry = events
            .iter_mut()
            .rev()
            .find(|event| event.to_status.is_some())
            .expect("a task records its creation status");
        entry.to_status = Some(status);
        entry.at = at;
    });
    index_terminal_row(fixture, task, status, at);
}

fn since(window: &Value) -> DateTime<Utc> {
    window["since"].as_str().unwrap().parse().unwrap()
}

pub(super) fn bucket_of(response: &Value, at: DateTime<Utc>) -> &Value {
    let width = response["window"]["bucket_seconds"].as_i64().unwrap();
    let index = (at - since(&response["window"])).num_seconds() / width;
    &response["buckets"][usize::try_from(index).unwrap()]
}

fn stats(n: u64, avg: u64, p50: u64, p95: u64) -> Value {
    json!({ "n": n, "avg": (avg * MINUTE_MS) as f64, "p50": p50 * MINUTE_MS, "p95": p95 * MINUTE_MS })
}

#[test]
fn implement_one_trend_buckets_this_workspaces_runs_by_complexity() {
    isolated(
        "metrics_trends::implement_one_trend_buckets_this_workspaces_runs_by_complexity",
        || {
            let fixture = Fixture::new();
            let low = add_task(&fixture, TaskComplexity::Low, TaskStatus::Backlog);
            let medium = add_task(&fixture, TaskComplexity::Medium, TaskStatus::Backlog);
            let hard = add_task(&fixture, TaskComplexity::Hard, TaskStatus::Backlog);
            let now = Utc::now();
            let recent = now - Duration::hours(2);
            // Well inside the last hour, so a 5-minute floor never drops it.
            let unlabeled = now - Duration::minutes(50);
            record_run(&fixture, "low-a", Some(&low), 10, recent, None);
            record_run(&fixture, "low-b", Some(&low), 20, recent, None);
            record_run(
                &fixture,
                "hard",
                Some(&hard),
                60,
                now - Duration::hours(5),
                None,
            );
            record_run(&fixture, "untasked", None, 5, unlabeled, None);
            record_run(
                &fixture,
                "previous",
                Some(&medium),
                30,
                now - Duration::hours(30),
                None,
            );
            // Another workspace on the same host: never counted here.
            record_run(
                &fixture,
                "foreign",
                Some(&low),
                999,
                recent,
                Some("other-partition"),
            );

            let server = fixture.server(false);
            let day =
                json_ok(server.get(&format!("/api/diagnostics/implement_one?since=24h&{WS}")));
            assert_eq!(day["window"]["key"], "24h");
            assert_eq!(day["window"]["bucket_seconds"], 3600);
            assert_eq!(
                day["buckets"].as_array().unwrap().len(),
                25,
                "the floored start adds the partial hour"
            );
            let start = since(&day["window"]);
            let until: DateTime<Utc> = day["window"]["until"].as_str().unwrap().parse().unwrap();
            assert!(start <= until - Duration::hours(24) && start > until - Duration::hours(25));
            assert_eq!(start.timestamp() % 3600, 0, "buckets start on the hour");
            assert_eq!(day["truncated"], false);

            let current = &day["current"];
            assert_eq!(current["all"]["n"], 4);
            assert_eq!(current["low"], stats(2, 15, 10, 20));
            assert_eq!(current["medium"], Value::Null);
            assert_eq!(current["hard"]["n"], 1);
            assert_eq!(current["unset"]["n"], 1);
            assert_eq!(day["previous"]["medium"], stats(1, 30, 30, 30));
            assert_eq!(day["previous"]["all"]["n"], 1);

            let two_runs = bucket_of(&day, recent);
            assert_eq!(two_runs["low"]["n"], 2);
            assert_eq!(
                two_runs["all"]["n"], 2,
                "the foreign run is not in its bucket"
            );
            assert_eq!(two_runs["other_runs"], 0);
            let untasked = bucket_of(&day, unlabeled);
            assert_eq!(
                untasked["other_runs"], 1,
                "an unset run counts toward all only"
            );
            assert_eq!(untasked["low"], Value::Null);
            let empty = &day["buckets"][0];
            assert_eq!(empty["all"], Value::Null);

            let actors = day["actors"].as_array().unwrap();
            assert_eq!(actors.len(), 1);
            assert_eq!(actors[0]["actor"], "codex / gpt-6.1-sol");
            assert_eq!(actors[0]["n"], 4);
            assert_eq!(actors[0]["previous_avg"], json!((30 * MINUTE_MS) as f64));
            assert_eq!(actors[0]["trend"].as_array().unwrap().len(), 25);
            assert_eq!(day["slowest"][0]["duration_ms"], 60 * MINUTE_MS);
            assert_eq!(day["slowest"][0]["task_id"], hard.as_str());
            assert_eq!(day["slowest"][0]["complexity"], "hard");

            let bands: Vec<(&str, u64)> = day["implement_one_by_complexity"]
                .as_array()
                .unwrap()
                .iter()
                .map(|band| {
                    (
                        band["complexity"].as_str().unwrap(),
                        band["n"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                bands,
                [("unset", 1), ("low", 2), ("medium", 1), ("hard", 1)]
            );

            let all =
                json_ok(server.get(&format!("/api/diagnostics/implement_one?since=all&{WS}")));
            assert_eq!(
                all["previous"],
                Value::Null,
                "an all window has nothing before it"
            );
            assert_eq!(all["current"]["all"]["n"], 5);
            assert!(since(&all["window"]) <= now - Duration::hours(30));

            let hour =
                json_ok(server.get(&format!("/api/diagnostics/implement_one?since=1h&{WS}")));
            assert_eq!(hour["window"]["bucket_seconds"], 300);
            assert_eq!(hour["current"]["all"]["n"], 1);

            for query in ["since=bogus", "since=24h&month=2026-04"] {
                let response = server.get(&format!("/api/diagnostics/implement_one?{query}&{WS}"));
                assert_eq!(response.status().as_u16(), 400, "{query}");
            }
        },
    );
}

#[test]
fn completion_trend_counts_terminal_tasks_where_they_closed() {
    isolated(
        "metrics_trends::completion_trend_counts_terminal_tasks_where_they_closed",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let closed = [
                (
                    TaskComplexity::Low,
                    TaskStatus::Done,
                    now - Duration::hours(1),
                ),
                (
                    TaskComplexity::Hard,
                    TaskStatus::Done,
                    now - Duration::hours(3),
                ),
                (
                    TaskComplexity::XHard,
                    TaskStatus::Done,
                    now - Duration::hours(3),
                ),
                (
                    TaskComplexity::Medium,
                    TaskStatus::Rejected,
                    now - Duration::hours(2),
                ),
                (
                    TaskComplexity::Medium,
                    TaskStatus::Archived,
                    now - Duration::hours(30),
                ),
                (
                    TaskComplexity::Medium,
                    TaskStatus::Done,
                    now - Duration::days(40),
                ),
            ];
            for (complexity, status, at) in closed {
                let task = add_task(&fixture, complexity, TaskStatus::Done);
                close_at(&fixture, &task, status, at);
            }
            add_task(&fixture, TaskComplexity::Low, TaskStatus::Backlog);

            let server = fixture.server(false);
            let day = json_ok(server.get(&format!("/api/diagnostics/completions?since=24h&{WS}")));
            assert_eq!(day["window"]["bucket_seconds"], 3600);
            assert_eq!(
                day["current"],
                json!({
                    "done": { "total": 3, "low": 1, "medium": 0, "hard": 1, "other": 1 },
                    "rejected": 1,
                    "archived": 0,
                })
            );
            assert_eq!(day["previous"]["archived"], 1);
            assert_eq!(day["previous"]["done"]["total"], 0);
            let buckets = day["buckets"].as_array().unwrap();
            assert_eq!(buckets.len(), 25);
            let summed: u64 = buckets
                .iter()
                .map(|bucket| bucket["done"]["total"].as_u64().unwrap())
                .sum();
            assert_eq!(summed, 3, "buckets add up to the window total");
            let hard_bucket = bucket_of(&day, now - Duration::hours(3));
            assert_eq!(hard_bucket["done"]["hard"], 1);
            assert_eq!(hard_bucket["done"]["other"], 1);
            assert_eq!(bucket_of(&day, now - Duration::hours(2))["rejected"], 1);

            let all = json_ok(server.get(&format!("/api/diagnostics/completions?since=all&{WS}")));
            assert_eq!(
                all["window"]["bucket_seconds"], 86_400,
                "40 days of history in day buckets"
            );
            assert_eq!(all["previous"], Value::Null);
            assert_eq!(all["current"]["done"]["total"], 4);
            assert_eq!(all["current"]["done"]["medium"], 1);
            assert_eq!(all["current"]["archived"], 1);

            let response = server.get(&format!("/api/diagnostics/completions?since=bogus&{WS}"));
            assert_eq!(response.status().as_u16(), 400);
        },
    );
}

fn add_typed(
    fixture: &Fixture,
    task_type: TaskType,
    tags: &[&str],
    regression_from: Option<&str>,
) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: format!("{task_type:?} defect fixture"),
            description: "defect trend fixture".into(),
            task_type: Some(task_type),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            relations: regression_from
                .map(|target| TaskRelation {
                    relation_type: TaskRelationType::RegressionFrom,
                    target: target.into(),
                    regression: None,
                })
                .into_iter()
                .collect(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

#[test]
fn defect_trend_refreshes_types_preserved_by_older_writers() {
    isolated(
        "metrics_trends::defect_trend_refreshes_types_preserved_by_older_writers",
        || {
            let mut observed = Vec::new();
            let mut expected = Vec::new();
            for (name, from, to, cause, total, fix_for_fix, regression) in [
                (
                    "feature to bug",
                    TaskType::Feature,
                    TaskType::Bug,
                    false,
                    1,
                    0,
                    0,
                ),
                (
                    "bug to feature",
                    TaskType::Bug,
                    TaskType::Feature,
                    false,
                    0,
                    0,
                    0,
                ),
                (
                    "cause becomes bug",
                    TaskType::Feature,
                    TaskType::Bug,
                    true,
                    2,
                    1,
                    0,
                ),
                (
                    "cause becomes feature",
                    TaskType::Bug,
                    TaskType::Feature,
                    true,
                    1,
                    0,
                    1,
                ),
            ] {
                let fixture = Fixture::new();
                let task = add_typed(&fixture, from, &[], None);
                if cause {
                    add_typed(&fixture, TaskType::Bug, &[], Some(&task));
                }
                task::update_task_as_human(
                    &fixture.runtime,
                    &task,
                    TaskUpdateParams {
                        task_type: Some(to),
                        ..Default::default()
                    },
                    "fixture".into(),
                )
                .unwrap();

                // Warm persisted freshness proofs with the canonical type,
                // then restart the reader so its first comparison must check
                // the row fingerprint rather than an in-process envelope.
                let server = fixture.server(false);
                json_ok(server.get(&format!("/api/tasks?{WS}")));
                drop(server);

                // The pre-registry-v2 upsert updates every known column,
                // including updated_at, but preserves the existing task_type.
                // Restore exactly that mismatch without introducing NULLs.
                let index =
                    rusqlite::Connection::open(fixture.global.join("tasks").join("index.sqlite"))
                        .unwrap();
                assert_eq!(
                    index
                        .execute(
                            "UPDATE task_bundle_index SET task_type = ?1 WHERE task_id = ?2",
                            (from.to_string(), &task),
                        )
                        .unwrap(),
                    1
                );
                drop(index);

                let server = fixture.server(false);
                for _ in 0..2 {
                    let day =
                        json_ok(server.get(&format!("/api/diagnostics/defects?since=24h&{WS}")));
                    observed.push((
                        name,
                        day["current"]["total"].clone(),
                        day["current"]["lineage"]["fix_for_fix"].clone(),
                        day["current"]["lineage"]["regression"].clone(),
                    ));
                    expected.push((name, json!(total), json!(fix_for_fix), json!(regression)));
                }
            }
            assert_eq!(
                observed, expected,
                "each read uses canonical task and cause types"
            );
        },
    );
}

#[test]
fn defect_trend_classifies_bugs_by_lineage_and_origin_after_backfill() {
    isolated(
        "metrics_trends::defect_trend_classifies_bugs_by_lineage_and_origin_after_backfill",
        || {
            let fixture = Fixture::new();
            let feature = add_typed(&fixture, TaskType::Feature, &[], None);
            // A full code review's findings also carry `code-review`.
            let regression = add_typed(
                &fixture,
                TaskType::Bug,
                &["code-review", "full-code-review"],
                Some(&feature),
            );
            add_typed(
                &fixture,
                TaskType::Bug,
                &["qa-sweep-2026-09-15"],
                Some(&regression),
            );
            add_typed(&fixture, TaskType::Bug, &[], None);
            add_typed(&fixture, TaskType::Chore, &["code-review"], None);

            // Rows indexed before registry v2 have no type yet; the first read
            // must rebuild them rather than report no defects.
            let index =
                rusqlite::Connection::open(fixture.global.join("tasks").join("index.sqlite"))
                    .unwrap();
            index
                .execute("UPDATE task_bundle_index SET task_type = NULL", [])
                .unwrap();
            drop(index);

            let server = fixture.server(false);
            let day = json_ok(server.get(&format!("/api/diagnostics/defects?since=24h&{WS}")));
            let current = &day["current"];
            assert_eq!(current["total"], 3, "only bug tasks count: {day}");
            assert_eq!(
                current["lineage"],
                json!({ "fix_for_fix": 1, "regression": 1, "unattributed": 1 })
            );
            assert_eq!(current["origin"]["full-code-review"], 1);
            assert_eq!(current["origin"]["code-review"], 0);
            assert_eq!(current["origin"]["qa-sweep"], 1);
            assert_eq!(current["origin"]["other"], 1);
            let summed: u64 = day["buckets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|bucket| bucket["total"].as_u64().unwrap())
                .sum();
            assert_eq!(summed, 3, "buckets add up to the window total");
        },
    );
}

#[test]
fn succeeded_durations_survive_run_gc_and_upgrade_backfill() {
    isolated(
        "metrics_trends::succeeded_durations_survive_run_gc_and_upgrade_backfill",
        || {
            let fixture = Fixture::new();
            let at = Utc::now() - Duration::days(75);
            super::support::rewind_retention_analytics(&fixture);
            for (name, decision) in [
                ("committed", "performed"),
                ("no-diff", "verified_no_diff"),
                ("not-committed", "performed"),
            ] {
                record_run(&fixture, name, None, 20, at, None);
                outcome(&fixture, name, at, JobRunState::Success, decision);
                if name == "not-committed" {
                    let store = fixture.runtime.stored().sqlite_store().unwrap();
                    let workspace = fixture.runtime.base().workspace_id().unwrap();
                    let jobs = orbit_core::runtime::JobRuns::new(store, workspace);
                    let mut state = jobs.read_run_state(name).unwrap().unwrap();
                    state.pipeline["commit"]["committed"] = json!(false);
                    jobs.write_run_state(name, &state).unwrap();
                }
            }
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE job_runs SET created_at = ?1, finished_at = ?1",
                            [at.to_rfc3339()],
                        )
                        .map_err(|e| orbit_common::OrbitError::Store(e.to_string()))?;
                    Ok(())
                })
                .unwrap();
            super::support::upgrade_retention_analytics(&fixture);
            // A new run after upgrade must persist its outcome on every checkpoint.
            record_run(&fixture, "new-committed", None, 30, at, None);
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    tx.connection()
                        .execute("UPDATE job_runs SET finished_at = ?1", [at.to_rfc3339()])
                        .map_err(|e| orbit_common::OrbitError::Store(e.to_string()))?;
                    Ok(())
                })
                .unwrap();
            let read = || {
                json_ok(
                    fixture
                        .server(false)
                        .get(&format!("/api/diagnostics/implement_one?{WS}&since=all")),
                )
            };
            let before = read();
            assert_eq!(before["current"]["all"]["n"], 2);
            assert_eq!(before["slowest"].as_array().unwrap().len(), 2);
            let gc = gc::gc_runs(fixture.runtime.stored(), true, Some(60)).unwrap();
            assert_eq!(gc.runs_archived, 4);
            // Reopening must not erase outcomes for already-archived runs.
            super::support::upgrade_retention_analytics(&fixture);
            let after = read();
            for key in ["current", "actors", "slowest"] {
                assert_eq!(after[key], before[key], "{key} survives run-state archival");
            }
            let all = json_ok(fixture.server(false).get(&format!(
                "/api/diagnostics/implement_one?{WS}&since=all&outcome=all"
            )));
            assert_eq!(
                all["current"]["all"]["n"], 4,
                "the non-committing run stays excluded only by succeeded"
            );
        },
    );
}

#[test]
fn trend_endpoints_refuse_oversized_windows_and_bound_all_history() {
    isolated(
        "metrics_trends::trend_endpoints_refuse_oversized_windows_and_bound_all_history",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let old = now - Duration::days(800);
            // History far older than any ladder window can split into the
            // bucket ceiling, reachable only through an `all` window.
            let task = add_task(&fixture, TaskComplexity::Low, TaskStatus::Backlog);
            record_run(&fixture, "old-run", Some(&task), 10, old, None);
            outcome(&fixture, "old-run", old, JobRunState::Success, "performed");
            let closed = add_task(&fixture, TaskComplexity::Low, TaskStatus::Done);
            close_at(&fixture, &closed, TaskStatus::Done, old);
            let defect = add_typed(&fixture, TaskType::Bug, &[], None);
            let index =
                rusqlite::Connection::open(fixture.global.join("tasks").join("index.sqlite"))
                    .unwrap();
            index
                .execute(
                    "UPDATE task_bundle_index SET created_at = ?1 WHERE task_id = ?2",
                    (old.to_rfc3339(), &defect),
                )
                .unwrap();
            drop(index);

            let server = fixture.server(false);
            for endpoint in ["implement_one", "completions", "defects"] {
                // A representable cutoff whose previous window is not
                // representable, and a very old cutoff that would create
                // over 100,000 weekly buckets: both are client errors,
                // never a panic surfaced as 500.
                for query in ["since=5000000000000s", "since=0001-01-01T00:00:00Z"] {
                    let response = server.get(&format!("/api/diagnostics/{endpoint}?{query}&{WS}"));
                    let status = response.status().as_u16();
                    let body: Value = response.json().expect("HTTP JSON body");
                    assert_eq!(status, 400, "{endpoint} {query}: {body}");
                    assert!(
                        body["error"]
                            .as_str()
                            .is_some_and(|error| !error.is_empty()),
                        "{endpoint} {query} returns a structured error: {body}"
                    );
                }

                // Ordinary windows keep clock alignment and previous counts.
                let day =
                    json_ok(server.get(&format!("/api/diagnostics/{endpoint}?since=24h&{WS}")));
                assert_eq!(day["window"]["bucket_seconds"], 3600, "{endpoint}");
                let buckets = day["buckets"].as_array().unwrap();
                assert_eq!(buckets.len(), 25, "{endpoint}");
                assert!(day["previous"].is_object(), "{endpoint}");

                // `all` is accepted however old the history is, widened
                // past the ladder so its bucket count stays bounded.
                let all =
                    json_ok(server.get(&format!("/api/diagnostics/{endpoint}?since=all&{WS}")));
                assert_eq!(all["previous"], Value::Null, "{endpoint}");
                let buckets = all["buckets"].as_array().unwrap();
                assert!(
                    buckets.len() <= 61,
                    "{endpoint} all window has {} buckets",
                    buckets.len()
                );
            }

            let runs =
                json_ok(server.get(&format!("/api/diagnostics/implement_one?since=all&{WS}")));
            assert_eq!(runs["current"]["all"]["n"], 1);
            let completions =
                json_ok(server.get(&format!("/api/diagnostics/completions?since=all&{WS}")));
            assert_eq!(completions["current"]["done"]["total"], 1);
            let defects = json_ok(server.get(&format!("/api/diagnostics/defects?since=all&{WS}")));
            assert_eq!(defects["current"]["total"], 1);
        },
    );
}

fn add_crewed_task(fixture: &Fixture, crew: &str) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: format!("{crew} delivery friction fixture"),
            description: "delivery friction fixture".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Done),
            crew: Some(crew.into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

/// The crew picker lists the window's done-task crews whichever families
/// the request names, and a crew filter still narrows the denominator
/// [ORB-18424].
#[test]
fn delivery_friction_lists_done_crews_for_non_history_families() {
    isolated(
        "metrics_trends::delivery_friction_lists_done_crews_for_non_history_families",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            for (crew, at) in [
                ("haiku", now - Duration::hours(1)),
                ("haiku", now - Duration::hours(2)),
                ("sol", now - Duration::hours(3)),
                ("sol", now - Duration::days(40)),
            ] {
                let task = add_crewed_task(&fixture, crew);
                close_at(&fixture, &task, TaskStatus::Done, at);
            }

            let server = fixture.server(false);
            let expected = json!([
                { "crew": "haiku", "tasks": 2 },
                { "crew": "sol", "tasks": 1 },
            ]);
            for families in [
                "cost",
                "tokens",
                "step_recovery,cost",
                "final_recovery,merge_conflict",
            ] {
                let response = json_ok(server.get(&format!(
                    "/api/diagnostics/delivery_friction?since=24h&families={families}&{WS}"
                )));
                assert_eq!(
                    response["available_crews"], expected,
                    "families={families} still offers the window's crews"
                );
            }

            let filtered = json_ok(server.get(&format!(
                "/api/diagnostics/delivery_friction?since=24h&families=cost&crew=sol&{WS}"
            )));
            assert_eq!(filtered["available_crews"], expected);
            assert_eq!(filtered["done"]["total"], 1, "the crew filter narrows done");
            assert_eq!(filtered["done"]["unfiltered_total"], 3);
        },
    );
}

/// One invocation linked to `task`, recorded now, with `cost` as its provider
/// cost (`None` for an invocation that reported none).
fn record_spend(fixture: &Fixture, run: &str, task: &str, cost: Option<f64>) {
    record_spend_at(fixture, run, task, cost, Utc::now());
}

/// [`record_spend`] stamped at `at`, so an invocation can predate every counted
/// row of an all-time window.
fn record_spend_at(fixture: &Fixture, run: &str, task: &str, cost: Option<f64>, at: DateTime<Utc>) {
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
            task_ids: vec![task.to_string()],
            trace: InvocationTrace {
                provider_cost_usd: cost,
                ..Default::default()
            },
        })
        .unwrap();
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE invocations SET ts = ?1
                     WHERE id = (SELECT MAX(id) FROM invocations WHERE job_run_id = ?2)",
                    (at.to_rfc3339(), run),
                )
                .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}

/// A cost or token total that leaves invocations out is a partial sum: its
/// per-done-task rate is withheld with the coverage counts, never the partial
/// spend divided by every done task [ORB-26731].
#[test]
fn delivery_friction_withholds_rates_over_partial_cost_and_token_coverage() {
    isolated(
        "metrics_trends::delivery_friction_withholds_rates_over_partial_cost_and_token_coverage",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let mut sol = Vec::new();
            for hours in 1..=3 {
                let task = add_crewed_task(&fixture, "sol");
                close_at(
                    &fixture,
                    &task,
                    TaskStatus::Done,
                    now - Duration::hours(hours),
                );
                sol.push(task);
            }
            let priced = add_crewed_task(&fixture, "haiku");
            close_at(
                &fixture,
                &priced,
                TaskStatus::Done,
                now - Duration::hours(4),
            );
            record_spend(&fixture, "sol-a", &sol[0], None);
            record_spend(&fixture, "sol-b", &sol[1], None);
            record_spend(&fixture, "claude-a", &priced, Some(2.0));

            let server = fixture.server(false);
            let read = |crew: &str| {
                let response = json_ok(server.get(&format!(
                    "/api/diagnostics/delivery_friction?since=24h&families=cost,tokens{crew}&{WS}"
                )));
                let family = |key: &str| {
                    response["families"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|family| family["family"] == key)
                        .unwrap_or_else(|| panic!("{key} in {response}"))["total"]
                        .clone()
                };
                (family("cost"), family("tokens"))
            };

            // Only unpriced invocations: no spend was measured, so no rate.
            let (cost, tokens) = read("&crew=sol");
            assert_eq!(cost["denominator"], 3, "{cost}");
            assert_eq!(cost["count"], 0.0, "{cost}");
            assert_eq!(cost["covered_invocations"], 0, "{cost}");
            assert_eq!(cost["excluded_invocations"], 2, "{cost}");
            assert_eq!(cost["rate_withheld"], true, "{cost}");
            assert!(cost["rate"].is_null(), "{cost}");
            assert_eq!(tokens["excluded_invocations"], 2, "{tokens}");
            assert_eq!(tokens["rate_withheld"], true, "{tokens}");
            assert!(tokens["rate"].is_null(), "{tokens}");

            // One priced invocation beside two unpriced ones is still partial.
            let (cost, _) = read("");
            assert_eq!(cost["denominator"], 4, "{cost}");
            assert_eq!(cost["count"], 2.0, "{cost}");
            assert_eq!(cost["covered_invocations"], 1, "{cost}");
            assert_eq!(cost["excluded_invocations"], 2, "{cost}");
            assert!(cost["rate"].is_null(), "{cost}");

            // A fully priced cohort keeps its rate.
            let (cost, _) = read("&crew=haiku");
            assert_eq!(cost["denominator"], 1, "{cost}");
            assert_eq!(cost["excluded_invocations"], 0, "{cost}");
            assert_eq!(cost["rate_withheld"], false, "{cost}");
            assert_f64(&cost["rate"], 2.0);
        },
    );
}

/// One invocation linked to `task` that names a priced model and measured
/// token usage but recorded no provider cost, so the price table derives it.
fn record_priced_spend(fixture: &Fixture, run: &str, task: &str, model: &str) {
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
            model: Some(model.into()),
            task_ids: vec![task.to_string()],
            trace: InvocationTrace {
                usage: TokenUsage {
                    input: 100_000,
                    output: 10_000,
                    ..Default::default()
                },
                ..Default::default()
            },
        })
        .unwrap();
}

/// A cost cell counts an invocation with no provider cost at its table-derived
/// cost, so a cohort whose invocations are all priced keeps its rate; only an
/// invocation with neither cost stays out and withholds the rate [ORB-37796].
#[test]
fn delivery_friction_prices_cost_from_the_table_when_no_provider_cost() {
    isolated(
        "metrics_trends::delivery_friction_prices_cost_from_the_table_when_no_provider_cost",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let mut luna = Vec::new();
            for hours in 1..=2 {
                let task = add_crewed_task(&fixture, "luna");
                close_at(
                    &fixture,
                    &task,
                    TaskStatus::Done,
                    now - Duration::hours(hours),
                );
                luna.push(task);
            }
            let unpriced = add_crewed_task(&fixture, "sol");
            close_at(
                &fixture,
                &unpriced,
                TaskStatus::Done,
                now - Duration::hours(3),
            );
            record_priced_spend(&fixture, "luna-a", &luna[0], "gpt-6-luna");
            record_priced_spend(&fixture, "luna-b", &luna[1], "gpt-6-luna");
            record_spend(&fixture, "sol-a", &unpriced, None);

            let server = fixture.server(false);
            let cost = |crew: &str| {
                let response = json_ok(server.get(&format!(
                    "/api/diagnostics/delivery_friction?since=24h&families=cost{crew}&{WS}"
                )));
                response["families"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|family| family["family"] == "cost")
                    .unwrap_or_else(|| panic!("cost in {response}"))["total"]
                    .clone()
            };

            // Every invocation in the luna cohort is priced: the cell is complete
            // and its per-task rate is populated.
            let luna = cost("&crew=luna");
            assert_eq!(luna["denominator"], 2, "{luna}");
            assert_eq!(luna["covered_invocations"], 2, "{luna}");
            assert_eq!(luna["excluded_invocations"], 0, "{luna}");
            assert_eq!(luna["rate_withheld"], false, "{luna}");
            assert!(luna["count"].as_f64().unwrap() > 0.0, "{luna}");
            assert!(luna["rate"].as_f64().unwrap() > 0.0, "{luna}");

            // The unpriced invocation is left out, so the all-crew cell is partial
            // and its rate stays withheld.
            let all = cost("");
            assert_eq!(all["denominator"], 3, "{all}");
            assert_eq!(all["covered_invocations"], 2, "{all}");
            assert_eq!(all["excluded_invocations"], 1, "{all}");
            assert_eq!(all["rate_withheld"], true, "{all}");
            assert!(all["rate"].is_null(), "{all}");

            let sol = cost("&crew=sol");
            assert_eq!(sol["covered_invocations"], 0, "{sol}");
            assert_eq!(sol["excluded_invocations"], 1, "{sol}");
            assert!(sol["rate"].is_null(), "{sol}");
        },
    );
}

/// The `families` entry for `key` in a delivery-friction response.
fn friction_family<'a>(response: &'a Value, key: &str) -> &'a Value {
    response["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|family| family["family"] == key)
        .unwrap_or_else(|| panic!("{key} in {response}"))
}

/// An all-time window opens at the oldest sample it reads, excluded invocations
/// included. An unpriced invocation older than every counted row stays in the
/// first bucket and the coverage counts, and withholds the rate, while the
/// measured sum is kept. An explicit window and the crew or complexity filters
/// still leave out the rows they do not cover [ORB-37825].
#[test]
fn delivery_friction_all_time_counts_an_exclusion_older_than_every_counted_row() {
    isolated(
        "metrics_trends::delivery_friction_all_time_counts_an_exclusion_older_than_every_counted_row",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let sol = add_crewed_task(&fixture, "sol");
            close_at(&fixture, &sol, TaskStatus::Done, now - Duration::hours(2));
            let haiku = add_crewed_task(&fixture, "haiku");
            close_at(&fixture, &haiku, TaskStatus::Done, now - Duration::hours(1));
            record_spend_at(&fixture, "sol-old", &sol, None, now - Duration::days(10));
            record_spend_at(
                &fixture,
                "haiku-a",
                &haiku,
                Some(2.0),
                now - Duration::hours(1),
            );
            record_spend_at(
                &fixture,
                "haiku-b",
                &haiku,
                Some(3.0),
                now - Duration::hours(2),
            );

            let server = fixture.server(false);
            let cost_total = |query: &str| {
                let response = json_ok(server.get(&format!(
                    "/api/diagnostics/delivery_friction?families=cost&{query}&{WS}"
                )));
                friction_family(&response, "cost")["total"].clone()
            };

            // The measured sum is kept. The old exclusion is counted, so it
            // withholds the rate instead of reading as full coverage.
            let all = cost_total("since=all");
            assert_f64(&all["count"], 5.0);
            assert_eq!(all["denominator"], 2, "{all}");
            assert_eq!(all["covered_invocations"], 2, "{all}");
            assert_eq!(all["excluded_invocations"], 1, "{all}");
            assert_eq!(all["rate_withheld"], true, "{all}");
            assert!(all["rate"].is_null(), "{all}");

            // The exclusion opens the first bucket; the priced rows are counted
            // in later buckets.
            let response = json_ok(server.get(&format!(
                "/api/diagnostics/delivery_friction?since=all&families=cost,tokens&{WS}"
            )));
            let cost = friction_family(&response, "cost");
            let points = cost["points"].as_array().unwrap();
            assert_eq!(points[0]["excluded_invocations"], 1, "{cost}");
            assert_eq!(points[0]["covered_invocations"], 0, "{cost}");
            let covered: u64 = points
                .iter()
                .map(|cell| cell["covered_invocations"].as_u64().unwrap())
                .sum();
            assert_eq!(covered, 2, "{cost}");

            // Tokens lose the same exclusion, so their rate is withheld too.
            let tokens = friction_family(&response, "tokens");
            assert_eq!(tokens["points"][0]["excluded_invocations"], 1, "{tokens}");
            assert_eq!(tokens["total"]["rate_withheld"], true, "{tokens}");
            assert!(tokens["total"]["rate"].is_null(), "{tokens}");

            // An explicit window leaves the older invocation out.
            let windowed = cost_total("since=24h");
            assert_eq!(windowed["excluded_invocations"], 0, "{windowed}");
            assert_eq!(windowed["rate_withheld"], false, "{windowed}");
            assert_f64(&windowed["rate"], 2.5);

            // The crew and complexity filters keep only the rows they admit.
            let haiku_only = cost_total("since=all&crew=haiku");
            assert_eq!(haiku_only["denominator"], 1, "{haiku_only}");
            assert_eq!(haiku_only["excluded_invocations"], 0, "{haiku_only}");
            assert_eq!(haiku_only["rate_withheld"], false, "{haiku_only}");
            assert_f64(&haiku_only["rate"], 5.0);
            let sol_only = cost_total("since=all&crew=sol");
            assert_eq!(sol_only["covered_invocations"], 0, "{sol_only}");
            assert_eq!(sol_only["excluded_invocations"], 1, "{sol_only}");
            assert!(sol_only["rate"].is_null(), "{sol_only}");
            let no_match = cost_total("since=all&complexity=hard");
            assert_eq!(no_match["excluded_invocations"], 0, "{no_match}");
            assert_eq!(no_match["covered_invocations"], 0, "{no_match}");
        },
    );
}

/// An all-time history with no counted row keeps every exclusion: the window
/// opens at the oldest excluded invocation, and each one lands in its own bucket
/// instead of vanishing when no done task or priced invocation anchors the
/// window [ORB-37825].
#[test]
fn delivery_friction_all_time_keeps_an_excluded_only_history() {
    isolated(
        "metrics_trends::delivery_friction_all_time_keeps_an_excluded_only_history",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            // Open work has no terminal transition, so it counts no row.
            let open = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "excluded-only friction fixture".into(),
                    description: "delivery friction fixture".into(),
                    complexity: TaskComplexity::Low,
                    status: Some(TaskStatus::Backlog),
                    crew: Some("sol".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            for (run, days) in [("old", 10), ("mid", 4), ("new", 1)] {
                record_spend_at(&fixture, run, &open, None, now - Duration::days(days));
            }

            let server = fixture.server(false);
            let response = json_ok(server.get(&format!(
                "/api/diagnostics/delivery_friction?since=all&families=cost,tokens&{WS}"
            )));
            for key in ["cost", "tokens"] {
                let family = friction_family(&response, key);
                assert_eq!(family["total"]["count"], 0.0, "{family}");
                assert_eq!(family["total"]["covered_invocations"], 0, "{family}");
                assert_eq!(family["total"]["excluded_invocations"], 3, "{family}");
                assert_eq!(family["total"]["rate_withheld"], true, "{family}");
                assert!(family["total"]["rate"].is_null(), "{family}");

                // Six-hour buckets over ten days: each exclusion sits in its own
                // bucket, and the oldest one opens the window.
                let occupied: Vec<usize> = family["points"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .filter(|(_, cell)| cell["excluded_invocations"] != 0)
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(occupied.len(), 3, "{family}");
                assert_eq!(occupied[0], 0, "{family}");
            }
        },
    );
}

fn tool_call(seq: u32, name: &str, bytes: u64) -> ToolCallTrace {
    ToolCallTrace {
        seq,
        tool_name: name.to_string(),
        result_bytes: bytes,
        ..Default::default()
    }
}

/// One implement invocation linked to `task`, stamped at `at`. No job run is
/// required: the turns read does not filter on a successful candidate.
fn record_implement(
    fixture: &Fixture,
    run: &str,
    task: &str,
    activity: &str,
    agent: &str,
    at: DateTime<Utc>,
    calls: Vec<ToolCallTrace>,
) {
    fixture
        .runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: run.into(),
            account: None,
            activity_id: activity.into(),
            agent: agent.into(),
            provider: None,
            model: None,
            task_ids: vec![task.to_string()],
            trace: InvocationTrace {
                tool_calls: calls,
                ..Default::default()
            },
        })
        .unwrap();
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE invocations SET ts = ?1
                     WHERE id = (SELECT MAX(id) FROM invocations WHERE job_run_id = ?2)",
                    (at.to_rfc3339(), run),
                )
                .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}

fn add_closed(
    fixture: &Fixture,
    complexity: TaskComplexity,
    status: TaskStatus,
    tags: &[&str],
) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: format!("{complexity:?} {status:?} turns fixture"),
            description: "turns to first edit fixture".into(),
            complexity,
            status: Some(status),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn assert_f64(value: &Value, expected: f64) {
    let got = value
        .as_f64()
        .unwrap_or_else(|| panic!("expected {expected}, got {value}"));
    assert_eq!(got.to_bits(), expected.to_bits(), "{got} != {expected}");
}

fn assert_fraction(value: &Value, expected: f64) {
    let got = value
        .as_f64()
        .unwrap_or_else(|| panic!("expected fraction {expected}, got {value}"));
    assert!((got - expected).abs() < 1e-12, "{got} != {expected}");
}

fn assert_scored(cell: &Value, n: u64, turns: (f64, f64), bytes: (f64, f64), thin: bool) {
    assert_eq!(cell["n"].as_u64(), Some(n), "{cell}");
    assert_eq!(cell["thin"].as_bool(), Some(thin), "{cell}");
    if n == 0 {
        assert!(cell["mean_turns"].is_null(), "{cell}");
        assert!(cell["median_turns"].is_null(), "{cell}");
        assert!(cell["mean_result_bytes"].is_null(), "{cell}");
        assert!(cell["median_result_bytes"].is_null(), "{cell}");
    } else {
        assert_f64(&cell["mean_turns"], turns.0);
        assert_f64(&cell["median_turns"], turns.1);
        assert_f64(&cell["mean_result_bytes"], bytes.0);
        assert_f64(&cell["median_result_bytes"], bytes.1);
    }
}

fn assert_excluded(cell: &Value, no_edit: u64, no_invocation: u64) {
    assert_eq!(cell["excluded_no_edit"].as_u64(), Some(no_edit), "{cell}");
    assert_eq!(
        cell["excluded_no_invocation"].as_u64(),
        Some(no_invocation),
        "{cell}"
    );
}

fn assert_coverage_categories(
    cell: &Value,
    empty_trace: u64,
    no_detectable_edit: u64,
    no_invocation: u64,
) {
    let measured = cell["n"].as_u64().expect("measured task count");
    let tasks = measured + empty_trace + no_detectable_edit + no_invocation;
    assert_eq!(
        cell["excluded_empty_trace"].as_u64(),
        Some(empty_trace),
        "{cell}"
    );
    assert_eq!(
        cell["excluded_no_detectable_edit"].as_u64(),
        Some(no_detectable_edit),
        "{cell}"
    );
    assert_eq!(cell["tasks"].as_u64(), Some(tasks), "{cell}");
    assert_eq!(
        cell["excluded_no_edit"].as_u64(),
        Some(empty_trace + no_detectable_edit),
        "{cell}"
    );
    assert_eq!(
        cell["excluded_no_invocation"].as_u64(),
        Some(no_invocation),
        "{cell}"
    );
}

fn series<'a>(body: &'a Value, complexity: &str, cohort: &str) -> &'a Value {
    body["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["complexity"] == complexity && entry["cohort"] == cohort)
        .unwrap_or_else(|| panic!("missing {complexity}/{cohort} in {body}"))
}

fn turns_body(server: &super::support::Server, query: &str) -> Value {
    json_ok(server.get(&format!("/api/diagnostics/turns_to_edit?{query}&{WS}")))
}

/// The public turns-to-first-edit readout: seq order, a real zero, shell and
/// empty traces excluded, the earlier implement activity winning, an
/// `agent_implement`-only task, tag cohorts, a provider filter, thin buckets,
/// rejected tasks, and rejected query parameters.
#[test]
fn turns_to_edit_scores_the_first_implement_invocation_and_excludes_shells() {
    isolated(
        "metrics_trends::turns_to_edit_scores_the_first_implement_invocation_and_excludes_shells",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let a = add_closed(
                &fixture,
                TaskComplexity::Medium,
                TaskStatus::Done,
                &["explore-brief"],
            );
            let b = add_closed(
                &fixture,
                TaskComplexity::Medium,
                TaskStatus::Done,
                &["explore-brief"],
            );
            let c = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let d = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let e = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let h = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let i = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let j = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let k = add_closed(&fixture, TaskComplexity::Low, TaskStatus::Done, &[]);
            let n = add_closed(&fixture, TaskComplexity::Low, TaskStatus::Done, &[]);
            let _l = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let p = add_closed(&fixture, TaskComplexity::XHard, TaskStatus::Done, &[]);
            let q = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Rejected, &[]);

            // Pin every closed task to the middle of one hourly bucket, so
            // tasks created across an hour boundary cannot split into two
            // points and flake the single-point assertion below.
            let closed_at = {
                let base = (now - Duration::hours(2)).timestamp();
                DateTime::from_timestamp(base - base.rem_euclid(3600) + 1800, 0)
                    .expect("pinned close time is representable")
            };
            for task in [&a, &b, &c, &d, &e, &h, &i, &j, &k, &n, &_l, &p] {
                close_at(&fixture, task, TaskStatus::Done, closed_at);
            }
            close_at(&fixture, &q, TaskStatus::Rejected, closed_at);

            // Inserted out of seq order: Read, Grep, then Edit. Turns are 2.
            record_implement(
                &fixture,
                "run-a",
                &a,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![
                    tool_call(3, "Edit", 20),
                    tool_call(1, "Read", 100),
                    tool_call(2, "Grep", 50),
                ],
            );
            record_implement(
                &fixture,
                "run-b",
                &b,
                "implement_one",
                "codex",
                now - Duration::hours(2),
                vec![tool_call(1, "command_execution", 80)],
            );
            record_implement(
                &fixture,
                "run-c",
                &c,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![],
            );
            record_implement(
                &fixture,
                "run-d",
                &d,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![tool_call(1, "Write", 40)],
            );
            // The earlier shell invocation wins over a later edit.
            record_implement(
                &fixture,
                "run-e-early",
                &e,
                "implement_one",
                "codex",
                now - Duration::hours(5),
                vec![tool_call(1, "command_execution", 12)],
            );
            record_implement(
                &fixture,
                "run-e-late",
                &e,
                "agent_implement",
                "claude",
                now - Duration::hours(1),
                vec![tool_call(1, "Edit", 9)],
            );
            for (run, task) in [("run-h", &h), ("run-i", &i)] {
                record_implement(
                    &fixture,
                    run,
                    task,
                    "implement_one",
                    "claude",
                    now - Duration::hours(2),
                    vec![
                        tool_call(1, "Read", 100),
                        tool_call(2, "Read", 100),
                        tool_call(3, "Read", 100),
                        tool_call(4, "Edit", 1),
                    ],
                );
            }
            record_implement(
                &fixture,
                "run-j",
                &j,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![tool_call(1, "Bash", 30)],
            );
            record_implement(
                &fixture,
                "run-k",
                &k,
                "implement_one",
                "codex",
                now - Duration::hours(2),
                vec![
                    tool_call(1, "command_execution", 10),
                    tool_call(2, "apply_patch", 4),
                ],
            );
            record_implement(
                &fixture,
                "run-n",
                &n,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![
                    tool_call(1, "Read", 4),
                    tool_call(2, "Read", 6),
                    tool_call(3, "mcp__filesystem__write_file", 2),
                ],
            );
            record_implement(
                &fixture,
                "run-p",
                &p,
                "agent_implement",
                "claude",
                now - Duration::hours(2),
                vec![tool_call(1, "Read", 8), tool_call(2, "Edit", 1)],
            );
            record_implement(
                &fixture,
                "run-q",
                &q,
                "implement_one",
                "claude",
                now - Duration::hours(2),
                vec![tool_call(1, "Edit", 3)],
            );

            let server = fixture.server(false);
            let body = turns_body(&server, "since=24h");
            assert_eq!(body["window"]["key"], "24h");
            assert_eq!(body["window"]["bucket_seconds"], 3600);
            assert_eq!(body["outcome"], "done");
            assert!(body["provider"].is_null());
            assert_eq!(body["min_tasks"], 3);
            assert_eq!(body["truncated"], false);
            assert_eq!(body["excluded_other_provider"], 0);
            assert_eq!(
                body["coverage"]["tasks"].as_u64(),
                Some(12),
                "all coverage categories reconcile to the done task cohort"
            );
            assert_eq!(body["coverage"]["measured"], 7);
            assert_eq!(body["coverage"]["empty_trace"], 1);
            assert_eq!(body["coverage"]["no_detectable_edit"], 3);
            assert_eq!(body["coverage"]["no_invocation"], 1);
            assert_fraction(&body["coverage"]["trace_rate"], 10.0 / 11.0);
            assert_fraction(&body["coverage"]["measured_rate"], 7.0 / 12.0);
            let names: Vec<_> = body["series"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| {
                    format!(
                        "{}:{}",
                        entry["complexity"].as_str().unwrap(),
                        entry["cohort"].as_str().unwrap()
                    )
                })
                .collect();
            assert_eq!(
                names,
                vec!["low:all", "medium:all", "hard:all", "xhard:all"]
            );

            let medium = series(&body, "medium", "all");
            // A 2/150, D 0/0, H 3/300, I 3/300. C has an empty trace;
            // B, E and J have populated traces without a recognized editor. L has no invocation.
            assert_scored(&medium["total"], 4, (2.0, 2.5), (187.5, 225.0), false);
            assert_excluded(&medium["total"], 4, 1);
            assert_coverage_categories(&medium["total"], 1, 3, 1);
            let scored: Vec<_> = medium["points"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|point| point["n"].as_u64() != Some(0))
                .collect();
            assert_eq!(
                scored.len(),
                1,
                "closed tasks share the pinned hourly bucket"
            );
            assert_scored(scored[0], 4, (2.0, 2.5), (187.5, 225.0), false);

            let low = series(&body, "low", "all");
            assert_scored(&low["total"], 2, (1.5, 1.5), (10.0, 10.0), true);
            assert_excluded(&low["total"], 0, 0);
            let xhard = series(&body, "xhard", "all");
            assert_scored(&xhard["total"], 1, (1.0, 1.0), (8.0, 8.0), true);
            assert_scored(
                &series(&body, "hard", "all")["total"],
                0,
                (0.0, 0.0),
                (0.0, 0.0),
                false,
            );
            assert_eq!(
                body["available_tags"],
                json!([{ "tag": "explore-brief", "tasks": 2 }])
            );
            let providers = body["available_providers"].as_array().unwrap();
            assert_eq!(providers[0]["provider"], "claude");
            assert_eq!(providers[0]["tasks"], 8);
            assert_eq!(providers[0]["coverage"]["measured"], 6);
            assert_eq!(providers[0]["coverage"]["empty_trace"], 1);
            assert_eq!(providers[0]["coverage"]["no_detectable_edit"], 1);
            assert_fraction(&providers[0]["coverage"]["trace_rate"], 7.0 / 8.0);
            assert_fraction(&providers[0]["coverage"]["measured_rate"], 6.0 / 8.0);
            assert_eq!(providers[1]["provider"], "codex");
            assert_eq!(providers[1]["tasks"], 3);
            assert_eq!(providers[1]["coverage"]["measured"], 1);
            assert_eq!(providers[1]["coverage"]["no_detectable_edit"], 2);
            assert_fraction(&providers[1]["coverage"]["trace_rate"], 1.0);
            assert_fraction(&providers[1]["coverage"]["measured_rate"], 1.0 / 3.0);

            let tagged = turns_body(&server, "since=24h&tags=explore-brief");
            let with = series(&tagged, "medium", "with");
            assert_scored(&with["total"], 1, (2.0, 2.0), (150.0, 150.0), true);
            assert_excluded(&with["total"], 1, 0);
            assert_coverage_categories(&with["total"], 0, 1, 0);
            let without = series(&tagged, "medium", "without");
            assert_scored(&without["total"], 3, (2.0, 3.0), (200.0, 300.0), false);
            assert_excluded(&without["total"], 3, 1);
            assert_coverage_categories(&without["total"], 1, 2, 1);
            assert!(
                tagged["series"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["complexity"] == "medium" && entry["cohort"] == "with")
            );
            let order: Vec<_> = tagged["series"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["complexity"] == "medium")
                .map(|entry| entry["cohort"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(order, vec!["with", "without"]);

            let claude = turns_body(&server, "since=24h&provider=claude");
            assert_eq!(claude["excluded_other_provider"], 3);
            assert_scored(
                &series(&claude, "medium", "all")["total"],
                4,
                (2.0, 2.5),
                (187.5, 225.0),
                false,
            );
            assert_excluded(&series(&claude, "medium", "all")["total"], 2, 0);
            assert_scored(
                &series(&claude, "low", "all")["total"],
                1,
                (2.0, 2.0),
                (10.0, 10.0),
                true,
            );
            assert_eq!(claude["available_providers"], body["available_providers"]);
            assert_eq!(claude["coverage"]["tasks"], 8);
            assert_eq!(claude["coverage"]["measured"], 6);
            assert_eq!(claude["coverage"]["empty_trace"], 1);
            assert_eq!(claude["coverage"]["no_detectable_edit"], 1);
            assert_eq!(claude["coverage"]["no_invocation"], 0);

            let low_only = turns_body(&server, "since=24h&complexity=low");
            assert_eq!(low_only["coverage"]["tasks"], 2);
            assert_eq!(low_only["coverage"]["measured"], 2);
            assert_eq!(low_only["coverage"]["empty_trace"], 0);
            assert_eq!(low_only["coverage"]["no_detectable_edit"], 0);
            assert_eq!(low_only["coverage"]["no_invocation"], 0);

            let closed = turns_body(&server, "since=24h&outcome=all");
            assert_scored(
                &series(&closed, "medium", "all")["total"],
                5,
                (8.0 / 5.0, 2.0),
                (150.0, 150.0),
                false,
            );

            let nobody = turns_body(&server, "since=24h&provider=nobody");
            assert_eq!(nobody["excluded_other_provider"], 11);
            assert_scored(
                &series(&nobody, "medium", "all")["total"],
                0,
                (0.0, 0.0),
                (0.0, 0.0),
                false,
            );
            assert_excluded(&series(&nobody, "medium", "all")["total"], 0, 0);
            assert_eq!(nobody["coverage"]["tasks"], 0);
            assert_eq!(nobody["coverage"]["no_invocation"], 0);
            assert_eq!(nobody["excluded_unattributed"], 1);
            assert_eq!(
                nobody["coverage"]["tasks"].as_u64().unwrap()
                    + nobody["excluded_other_provider"].as_u64().unwrap()
                    + nobody["excluded_unattributed"].as_u64().unwrap(),
                12,
                "provider exclusion discloses other-provider and unattributed tasks separately"
            );

            for query in [
                "since=24h&outcome=later",
                "since=24h&complexity=nope",
                "since=24h&tags=a,b,c,d,e,f,g,h,i",
            ] {
                let response = server.get(&format!("/api/diagnostics/turns_to_edit?{query}&{WS}"));
                assert_eq!(response.status().as_u16(), 400, "{query}");
                let message = response.text().unwrap();
                assert!(
                    message.contains("later")
                        || message.contains("nope")
                        || message.contains("too many tags"),
                    "{query}: {message}"
                );
            }
        },
    );
}

#[test]
fn turns_to_edit_provider_filter_excludes_unattributed_tasks() {
    isolated(
        "metrics_trends::turns_to_edit_provider_filter_excludes_unattributed_tasks",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let task_a = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let task_b = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);
            let task_unattributed =
                add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);

            let closed_at = {
                let base = (now - Duration::hours(2)).timestamp();
                DateTime::from_timestamp(base - base.rem_euclid(3600) + 1800, 0)
                    .expect("pinned close time is representable")
            };
            for task in [&task_a, &task_b, &task_unattributed] {
                close_at(&fixture, task, TaskStatus::Done, closed_at);
            }

            record_implement(
                &fixture,
                "run-a",
                &task_a,
                "implement_one",
                "provider-a",
                now - Duration::hours(2),
                vec![tool_call(1, "Read", 50), tool_call(2, "Edit", 20)],
            );
            record_implement(
                &fixture,
                "run-b",
                &task_b,
                "implement_one",
                "provider-b",
                now - Duration::hours(2),
                vec![tool_call(1, "Read", 40), tool_call(2, "Edit", 10)],
            );

            let server = fixture.server(false);

            // Unfiltered request reports every unattributed task once as no_invocation
            let unfiltered = turns_body(&server, "since=24h");
            assert_eq!(unfiltered["coverage"]["tasks"], 3);
            assert_eq!(unfiltered["coverage"]["measured"], 2);
            assert_eq!(unfiltered["coverage"]["no_invocation"], 1);

            // provider=provider-a returns only provider-a tasks in coverage and series
            let a_res = turns_body(&server, "since=24h&provider=provider-a");
            assert_eq!(a_res["excluded_other_provider"], 1);
            assert_eq!(a_res["coverage"]["tasks"], 1);
            assert_eq!(a_res["coverage"]["measured"], 1);
            assert_eq!(a_res["coverage"]["no_invocation"], 0);
            assert_eq!(
                a_res["excluded_unattributed"], 1,
                "the task with no implement invocation is disclosed, not dropped"
            );
            assert_eq!(
                a_res["coverage"]["tasks"].as_u64().unwrap()
                    + a_res["excluded_other_provider"].as_u64().unwrap()
                    + a_res["excluded_unattributed"].as_u64().unwrap(),
                unfiltered["coverage"]["tasks"].as_u64().unwrap(),
                "a provider-filtered response reconciles to the window's tasks"
            );
            assert_eq!(unfiltered["excluded_unattributed"], 0);

            let providers = a_res["available_providers"].as_array().unwrap();
            let prov_a = providers
                .iter()
                .find(|p| p["provider"] == "provider-a")
                .expect("provider-a in available_providers");
            assert_eq!(a_res["coverage"], prov_a["coverage"]);
            assert_eq!(a_res["coverage"]["tasks"], prov_a["tasks"]);

            let med_a = series(&a_res, "medium", "all");
            assert_eq!(med_a["total"]["tasks"], 1);
            assert_eq!(med_a["total"]["n"], 1);
            assert_eq!(med_a["total"]["excluded_no_invocation"], 0);
            assert_eq!(a_res["total"]["tasks"], 1);
            assert_eq!(a_res["total"]["n"], 1);
            assert_eq!(a_res["total"]["excluded_no_invocation"], 0);

            // provider=nobody has 0 tasks in coverage
            let nobody = turns_body(&server, "since=24h&provider=nobody");
            assert_eq!(nobody["excluded_other_provider"], 2);
            assert_eq!(nobody["excluded_unattributed"], 1);
            assert_eq!(nobody["coverage"]["tasks"], 0);
            assert_eq!(nobody["coverage"]["no_invocation"], 0);
            let med_nobody = series(&nobody, "medium", "all");
            assert_eq!(med_nobody["total"]["tasks"], 0);
            assert_eq!(med_nobody["total"]["n"], 0);
            assert_eq!(med_nobody["total"]["excluded_no_invocation"], 0);
        },
    );
}

fn provider_summary<'a>(body: &'a Value, provider: &str) -> &'a Value {
    body["provider_summary"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == provider)
        .unwrap_or_else(|| panic!("missing {provider} in {body}"))
}

/// A provider with no measured sample in a window where another provider is
/// scored is listed with `thin` set, so the panel's fewer-than-`min_tasks`
/// marker covers it, and its mean and median stay null.
#[test]
fn turns_to_edit_provider_summary_marks_zero_measured_provider_thin() {
    isolated(
        "metrics_trends::turns_to_edit_provider_summary_marks_zero_measured_provider_thin",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let scored = [
                add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]),
                add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]),
                add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]),
            ];
            let unmeasured = add_closed(&fixture, TaskComplexity::Medium, TaskStatus::Done, &[]);

            let closed_at = {
                let base = (now - Duration::hours(2)).timestamp();
                DateTime::from_timestamp(base - base.rem_euclid(3600) + 1800, 0)
                    .expect("pinned close time is representable")
            };
            for task in scored.iter().chain([&unmeasured]) {
                close_at(&fixture, task, TaskStatus::Done, closed_at);
            }

            // Turns and summed result bytes before the first edit: 1 and 10,
            // 2 and 50, then 0 and 0.
            let calls = [
                vec![tool_call(1, "Read", 10), tool_call(2, "Edit", 20)],
                vec![
                    tool_call(1, "Read", 30),
                    tool_call(2, "Grep", 20),
                    tool_call(3, "Edit", 5),
                ],
                vec![tool_call(1, "Edit", 7)],
            ];
            for (index, (task, calls)) in scored.iter().zip(calls).enumerate() {
                record_implement(
                    &fixture,
                    &format!("run-claude-{index}"),
                    task,
                    "implement_one",
                    "claude",
                    now - Duration::hours(2),
                    calls,
                );
            }
            // An empty trace attributes the task to codex without a sample.
            record_implement(
                &fixture,
                "run-codex",
                &unmeasured,
                "implement_one",
                "codex",
                now - Duration::hours(2),
                vec![],
            );

            let server = fixture.server(false);
            let body = turns_body(&server, "since=24h");
            let claude = provider_summary(&body, "claude");
            assert_eq!(claude["n"], 3, "{claude}");
            assert_eq!(claude["thin"], false, "{claude}");
            assert_f64(&claude["mean_turns"], 1.0);
            assert_f64(&claude["median_turns"], 1.0);

            let codex = provider_summary(&body, "codex");
            assert_eq!(codex["n"], 0, "{codex}");
            assert_eq!(codex["thin"], true, "{codex}");
            assert!(codex["mean_turns"].is_null(), "{codex}");
            assert!(codex["median_turns"].is_null(), "{codex}");
        },
    );
}

/// Per day sums the lead buckets into the first trailing day, so deliveries
/// that landed only in the lead still reach their series: an unassigned crew
/// and a crew folded behind the window's busiest ones alike. The window's own
/// totals and crew ranking stay as the window alone makes them.
#[test]
fn diff_stats_keeps_lead_only_crews_for_per_day() {
    isolated(
        "metrics_trends::diff_stats_keeps_lead_only_crews_for_per_day",
        || {
            use orbit_core::test_support::fixture_store::contract::{
                DiffClassCounts, LandedDiffSource, LandedDiffStats,
            };

            let fixture = Fixture::new();
            let store = fixture.runtime.stored().sqlite_store().unwrap();
            let path = format!("/api/diagnostics/diff_stats?{WS}&since=24h");
            let empty = json_ok(fixture.server(false).get(&path));
            let lead_n = |series: &Value| {
                series["lead_points"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|cell| cell["n"].as_u64().unwrap())
                    .sum::<u64>()
            };
            assert_eq!(empty["overall"]["total"]["n"], 0);
            assert_eq!(lead_n(&empty["overall"]), 0, "an empty lead stays empty");
            let width = empty["window"]["bucket_seconds"].as_i64().unwrap();
            let lead_at = since(&empty["window"]) - Duration::seconds(width / 2);
            let now = Utc::now();
            let landed = |index: usize, crew: Option<&str>, at: DateTime<Utc>| {
                let task_id = add_task(&fixture, TaskComplexity::Medium, TaskStatus::Done);
                assert!(
                    store
                        .write(|tx| {
                            tx.landed_diff().put(&LandedDiffStats {
                                workspace_id: "ws_http_fixture".into(),
                                task_id,
                                base_commit: format!("{:040x}", 2 * index),
                                landed_commit: format!("{:040x}", 2 * index + 1),
                                landed_at: at,
                                recorded_at: at,
                                job_run_id: None,
                                source: LandedDiffSource::Landing,
                                crew: crew.map(str::to_string),
                                model: None,
                                complexity: Some("medium".into()),
                                task_type: None,
                                code: DiffClassCounts {
                                    added: 10,
                                    deleted: 0,
                                    files: 1,
                                },
                                tests: DiffClassCounts::default(),
                                other: DiffClassCounts::default(),
                                reviewable: None,
                            })
                        })
                        .unwrap()
                );
            };
            for index in 0..6 {
                landed(index, Some(&format!("window-{index}")), now);
            }
            landed(6, None, lead_at);
            landed(7, Some("lead-only"), lead_at);

            // The trends memo keeps the first answer, so read on a fresh server.
            let body = json_ok(fixture.server(false).get(&path));
            assert_eq!(
                body["overall"]["total"]["n"], 6,
                "the window counts its own deliveries"
            );
            assert_eq!(lead_n(&body["overall"]), 2);
            let crews = body["crews"].as_array().unwrap();
            let row = |id: &str| crews.iter().find(|row| row["series_id"] == id).unwrap();
            for index in 0..6 {
                let named = row(&format!("crew:window-{index}"));
                assert_eq!(named["total"]["n"], 1);
                assert_eq!(lead_n(named), 0);
            }
            let unassigned = row("unassigned");
            assert_eq!(unassigned["total"]["n"], 0);
            assert_eq!(
                lead_n(unassigned),
                1,
                "lead-only unassigned work keeps a series"
            );
            let folded = row("folded");
            assert_eq!(folded["crews"], json!(["lead-only"]));
            assert_eq!(folded["total"]["n"], 0);
            assert_eq!(
                lead_n(folded),
                1,
                "a lead-only crew folds behind the window's crews"
            );
        },
    );
}
