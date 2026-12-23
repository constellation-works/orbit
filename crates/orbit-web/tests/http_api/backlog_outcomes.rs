//! Blocked, failed and abandoned attempts in the backlog forecast
//! [ORB-18688], from dated status histories at the HTTP boundary.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::fixture_store;
use orbit_core::test_support::fixture_store::contract::StoredBacklogForecast;
use orbit_core::test_support::fixture_store::contract::{
    InvocationInsertParams, TaskHistoryUpdateParams,
};
use orbit_core::unit::backlog_forecast::{backlog_forecasts, record_backlog_forecast};
use orbit_types::task::{TaskComment, TaskComplexity, TaskEnvelopeV2, TaskEventRowV2, TaskStatus};
use orbit_types::telemetry::{InvocationTrace, TokenUsage};
use serde_json::{Value, json};

use super::backlog_forecast::{
    ENDPOINT, backlog_task, completed, drain_hours, initial_work_forecast_baseline,
    one_hour_history, prediction,
};
use super::backlog_rework::edit_task;
use super::support::{Fixture, isolated, json_ok};

/// A task with `complexity` and optional `crew` now in `status`, whose
/// recorded history is `steps`: each the status it entered and when, after
/// its creation in backlog.
fn dated_task_with(
    fixture: &Fixture,
    complexity: TaskComplexity,
    crew: Option<&str>,
    status: TaskStatus,
    steps: &[(DateTime<Utc>, TaskStatus)],
) -> String {
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: "Observed attempts".into(),
            complexity,
            crew: crew.map(str::to_string),
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let events_path = registry
        .find_task_binding(&id)
        .unwrap()
        .unwrap()
        .canonical_path
        .join("events.jsonl");
    let created: TaskEventRowV2 = serde_json::from_str(
        std::fs::read_to_string(&events_path)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let mut rows = vec![TaskEventRowV2 {
        actor: None,
        at: steps[0].0 - Duration::minutes(1),
        to_status: Some(TaskStatus::Backlog),
        ..created.clone()
    }];
    let mut from = TaskStatus::Backlog;
    for (index, (at, to)) in steps.iter().enumerate() {
        rows.push(TaskEventRowV2 {
            actor: None,
            event_id: format!("{}-{index}", created.event_id),
            at: *at,
            event_type: "status_changed".into(),
            note: None,
            from_status: Some(from),
            to_status: Some(*to),
            ..created.clone()
        });
        from = *to;
    }
    let events: String = rows
        .iter()
        .map(|row| serde_json::to_string(row).unwrap() + "\n")
        .collect();
    std::fs::write(events_path, events).unwrap();
    id
}

/// A medium task now in `status`, whose recorded history is `steps`: each
/// the status it entered and when, after its creation in backlog.
fn dated_task(
    fixture: &Fixture,
    status: TaskStatus,
    steps: &[(DateTime<Utc>, TaskStatus)],
) -> String {
    dated_task_with(fixture, TaskComplexity::Medium, None, status, steps)
}

/// Ten clean one-hour deliveries ten days ago and, with `blocking`, ten
/// attempts that blocked after two hours and returned a day later, plus
/// two waits that never returned within 90 days.
fn attempt_history(fixture: &Fixture, blocking: bool) {
    one_hour_history(fixture);
    let now = Utc::now();
    let at = now - Duration::days(10);
    let hours = |count: i64| at + Duration::hours(count);
    for _ in 0..10 {
        dated_task(
            fixture,
            TaskStatus::Done,
            &[
                (at, TaskStatus::InProgress),
                (hours(1), TaskStatus::Review),
                (hours(2), TaskStatus::Done),
            ],
        );
    }
    if !blocking {
        return;
    }
    for _ in 0..10 {
        dated_task(
            fixture,
            TaskStatus::Done,
            &[
                (at, TaskStatus::InProgress),
                (hours(2), TaskStatus::Blocked),
                (hours(26), TaskStatus::Backlog),
                (hours(27), TaskStatus::InProgress),
                (hours(28), TaskStatus::Review),
                (hours(29), TaskStatus::Done),
            ],
        );
    }
    for _ in 0..2 {
        dated_task(
            fixture,
            TaskStatus::Rejected,
            &[
                (now - Duration::days(100), TaskStatus::Blocked),
                (now - Duration::days(1), TaskStatus::Rejected),
            ],
        );
    }
}

fn forecast(fixture: &Fixture) -> Value {
    initial_work_forecast_baseline(json_ok(
        fixture
            .server(false)
            .get(&format!("{ENDPOINT}&concurrency=1")),
    ))
}

#[test]
fn unresolved_paths_make_critical_path_unknown() {
    isolated(
        "backlog_outcomes::unresolved_paths_make_critical_path_unknown",
        || {
            let fixture = Fixture::new();
            one_hour_history(&fixture);
            let now = Utc::now();
            // A supported wait that survived past the 90-day return horizon so
            // the blocked task is scheduled with supported non-return mass.
            dated_task(
                &fixture,
                TaskStatus::Rejected,
                &[
                    (now - Duration::days(100), TaskStatus::Blocked),
                    (now - Duration::days(1), TaskStatus::Rejected),
                ],
            );
            let blocked = dated_task(
                &fixture,
                TaskStatus::Blocked,
                &[(now - Duration::hours(1), TaskStatus::Blocked)],
            );
            let unknown = json!({"p50": null, "p90": null});
            let all_unfinished = forecast(&fixture);
            assert_eq!(
                prediction(&all_unfinished, &blocked)["completion_probability"],
                0.0
            );
            assert_eq!(all_unfinished["forecast"]["critical_path_hours"], unknown);

            let finite = backlog_task(&fixture, "Finite", &["file:finite.rs"], &[], &[]);
            let dependent = backlog_task(
                &fixture,
                "Dependent",
                &["file:dependent.rs"],
                &[],
                &[&blocked],
            );
            let mixed = forecast(&fixture);
            assert_eq!(prediction(&mixed, &finite)["completion_probability"], 1.0);
            assert_eq!(
                prediction(&mixed, &dependent)["completion_probability"],
                0.0
            );
            assert_eq!(mixed["forecast"]["critical_path_hours"], unknown);
        },
    );
}

#[test]
fn block_history_frees_slots_requeues_and_leaves_work_undrained() {
    isolated(
        "backlog_outcomes::block_history_frees_slots_requeues_and_leaves_work_undrained",
        || {
            let clean = Fixture::new();
            attempt_history(&clean, false);
            let first = backlog_task(&clean, "First", &["file:a.rs"], &[], &[]);
            let second = backlog_task(&clean, "Second", &["file:b.rs"], &[], &[]);
            let clean = forecast(&clean);
            // Outcomes arrived in model 5; later factors retain them.
            assert!(clean["model_version"].as_u64().unwrap() >= 5);
            assert_eq!(clean["inputs"]["admission_factors"]["outcomes"], 1);
            assert_eq!(
                clean["inputs"]["outcomes"]["episodes"],
                json!({"delivered": 10})
            );
            assert_eq!(drain_hours(&clean), (2.0, 2.0), "{}", clean["forecast"]);
            assert_eq!(clean["forecast"]["not_expected_to_drain"], 0.0);
            assert_eq!(clean["forecast"]["outcomes"]["blocked_attempts"], 0.0);
            assert_eq!(
                prediction(&clean, &first)["predicted_start_hours"]["p90"],
                0.0
            );
            assert_eq!(
                prediction(&clean, &second)["predicted_start_hours"]["p90"],
                1.0
            );

            let fixture = Fixture::new();
            attempt_history(&fixture, true);
            let first = backlog_task(&fixture, "First", &["file:a.rs"], &[], &[]);
            let second = backlog_task(&fixture, "Second", &["file:b.rs"], &[], &[]);
            let blocking = forecast(&fixture);
            let outcomes = &blocking["inputs"]["outcomes"];
            // Attempts of tasks that never reached done are sampled too.
            assert_eq!(
                outcomes["episodes"],
                json!({"delivered": 20, "blocked": 10})
            );
            assert_eq!(
                outcomes["returns"],
                json!({"waits": 12, "returned": 10, "resolved": 0, "absorbed": 0, "censored": 2})
            );
            let p50 = blocking["forecast"]["time_to_drain_hours"]["p50"].as_f64();
            assert!(
                p50.is_none_or(|p50| p50 > 2.0),
                "a third of attempts block, so most drains wait for a return: {}",
                blocking["forecast"]
            );
            let undrained = blocking["forecast"]["not_expected_to_drain"]
                .as_f64()
                .unwrap();
            assert!(
                undrained > 0.0,
                "a sixth of blocks never return: {}",
                blocking["forecast"]
            );
            assert!(blocking["forecast"]["outcomes"]["blocked_attempts"].as_f64() > Some(0.0));
            assert!(blocking["forecast"]["wait_hours"]["return"]["p90"].as_f64() > Some(0.0));
            // A blocked first attempt frees the only slot at its two-hour
            // hold, so the second task starts then rather than after the
            // first task's return and delivery.
            let started = &prediction(&blocking, &second)["predicted_start_hours"];
            assert_eq!(
                (started["p50"].as_f64(), started["p90"].as_f64()),
                (Some(1.0), Some(2.0))
            );
            let returned = prediction(&blocking, &first)["completion_probability"]
                .as_f64()
                .unwrap();
            assert!(
                returned > 0.8 && returned < 1.0,
                "a blocked attempt requeues after its return: {returned}"
            );

            // A task blocked now starts out waiting for the rest of its
            // return: the only return observed came a day after blocking.
            let now = Utc::now();
            dated_task(
                &fixture,
                TaskStatus::Blocked,
                &[(now - Duration::hours(1), TaskStatus::Blocked)],
            );
            let with_blocked = forecast(&fixture);
            assert_eq!(with_blocked["coverage"]["blocked"], 1);
            let blocked = with_blocked["forecast"]["task_predictions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["status"] == "blocked")
                .unwrap();
            let start = blocked["predicted_start_hours"]["p50"].as_f64().unwrap();
            assert!((start - 23.0).abs() < 0.1, "{blocked}");
            assert!(
                with_blocked["forecast"]["not_expected_to_drain"]
                    .as_f64()
                    .unwrap()
                    > undrained
            );
        },
    );
}

#[test]
fn abandoned_and_blocked_tasks_do_not_corrupt_settled_actuals() {
    isolated(
        "backlog_outcomes::abandoned_and_blocked_tasks_do_not_corrupt_settled_actuals",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let done_at = now - Duration::days(2);
            let delivered = completed(&fixture, done_at);
            let rejected = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Abandoned".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Rejected),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            let blocked = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Still blocked".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Blocked),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            let quantiles = json!({"p50": 1.0, "p90": 2.0});
            let store = |version: u32, minutes: i64, ids: &[&str]| {
                let tasks: Vec<Value> = ids
                    .iter()
                    .map(|id| json!({"id": id, "complexity": "medium", "forecast": {"hours": quantiles}}))
                    .collect();
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: done_at - Duration::hours(1) - Duration::minutes(minutes),
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: json!({"time_to_drain_hours": quantiles}).to_string(),
                            tasks_json: Value::Array(tasks).to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            };
            store(4, 180, &[&delivered, &rejected]);
            store(5, 120, &[&delivered, &rejected]);
            store(5, 60, &[&delivered, &blocked]);

            let calibration = &forecast(&fixture)["calibration"];
            let row = |version: u64, pending: u64| {
                calibration["forecasts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["model_version"] == version && row["pending"] == pending)
                    .unwrap()
                    .clone()
            };
            // Model 4 keeps its exclusion.
            let old = row(4, 0);
            assert_eq!(old["excluded"]["rejected"], 1);
            assert_eq!(old["scored_whole"], false);
            // Model 5 settles an abandoned cohort without draining it: no
            // drain time from the task that happened to finish.
            let abandoned = row(5, 0);
            assert_eq!(abandoned["excluded"]["rejected"], 0);
            assert_eq!(abandoned["abandoned"], 1);
            assert_eq!(abandoned["settled"], true);
            assert_eq!(abandoned["scored_whole"], true);
            assert_eq!(abandoned["actual"]["drained"], false);
            assert_eq!(abandoned["actual"]["time_to_drain_hours"], Value::Null);
            assert_eq!(abandoned["actual"]["usd"], 1.0);
            // A blocked task is still pending.
            let pending = row(5, 1);
            assert_eq!(pending["pending"], 1);
            assert_eq!(pending["settled"], false);
            // Model 5's own calibration, which later versions keep apart.
            let five = calibration["by_model_version"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model_version"] == 5)
                .unwrap();
            let current = &five["forecast_level"];
            assert_eq!(current["time_to_drain_hours"]["n"], 0);
            assert_eq!(current["settled"], 1);
            assert_eq!(current["not_drained"], 1);
            // The delivered task is in both model-5 forecasts and counts
            // once, from the first of them.
            assert_eq!(five["task_level"]["hours"]["n"], 1);
        },
    );
}

#[test]
fn whole_forecast_baseline_scores_without_filling_withheld_adjusted_totals() {
    isolated(
        "backlog_outcomes::whole_forecast_baseline_scores_without_filling_withheld_adjusted_totals",
        || {
            let fixture = Fixture::new();
            let version = forecast(&fixture)["model_version"].as_u64().unwrap() as u32;
            let at = Utc::now() - Duration::days(100);
            let delivered = dated_task(
                &fixture,
                TaskStatus::Done,
                &[
                    (at, TaskStatus::InProgress),
                    (at + Duration::hours(1), TaskStatus::Done),
                ],
            );
            // Use a model priced at this mature snapshot's historical date.
            invocation_model(
                &fixture,
                &delivered,
                at + Duration::hours(1),
                1,
                1.0,
                "claude-opus-4-7",
            );
            let baseline = json!({
                "time_to_drain_hours": {"p50": 0.5, "p90": 8.0},
                "tokens": {"p50": 0.0, "p90": 1_000_000.0},
                "usd": {"p50": 0.5, "p90": 2.0},
            });
            let withheld = json!({"p50": null, "p90": null});
            let adjusted = json!({
                "time_to_drain_hours": {"p50": 8.0, "p90": 8.0},
                "tokens": {"p50": 1_000_000.0, "p90": 1_000_000.0},
                "usd": {"p50": 2.0, "p90": 2.0},
            });
            let store = |when, result: Value| {
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: when,
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: result.to_string(),
                            tasks_json:
                                json!([{"id": delivered, "complexity": "medium", "forecast": {}}])
                                    .to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            };
            store(
                at - Duration::hours(2),
                json!({
                    "time_to_drain_hours": withheld, "tokens": withheld, "usd": withheld,
                    "pre_regression_baseline": baseline,
                }),
            );
            let body = forecast(&fixture);
            let calibration = &body["calibration"];
            let level = &calibration["forecast_level"];
            for metric in ["time_to_drain_hours", "tokens", "usd"] {
                assert_eq!(
                    level["pre_regression_baseline"][metric],
                    json!({"n": 1, "under_p50": 0.0, "under_p90": 1.0, "without_p90": 0}),
                    "{body}"
                );
                assert_eq!(
                    level["adjusted"][metric],
                    json!({"n": 0, "under_p50": null, "under_p90": null, "without_p90": 0}),
                    "{body}"
                );
                assert_eq!(
                    calibration["forecasts"][0]["forecast"][metric], withheld,
                    "{body}"
                );
                assert_eq!(
                    level[metric], level["adjusted"][metric],
                    "legacy metrics retain adjusted semantics"
                );
            }
            assert_eq!(level["settled"], 1);
            assert_eq!(calibration["by_model_version"][0]["forecast_level"], *level);
            // The series that matures while adjusted totals are withheld is
            // labeled, and each stored forecast names the series it carries.
            let series = level["series"].as_array().unwrap();
            assert_eq!(series[1]["key"], "pre_regression_baseline", "{level}");
            assert!(
                series[1]["scores"]
                    .as_str()
                    .unwrap()
                    .contains("without simulated regression follow-up")
            );
            let row = &calibration["forecasts"][0];
            assert_eq!(
                row["scorable_series"],
                json!(["pre_regression_baseline"]),
                "{row}"
            );
            assert_eq!(row["pre_regression_baseline"], baseline, "{row}");

            // An adjusted-only stored row scores as before and contributes
            // no invented baseline. A young baseline stays provisional.
            store(at - Duration::hours(1), adjusted);
            store(
                Utc::now() - Duration::days(1),
                json!({
                    "time_to_drain_hours": withheld, "tokens": withheld, "usd": withheld,
                    "pre_regression_baseline": baseline,
                }),
            );
            let body = forecast(&fixture);
            let level = &body["calibration"]["forecast_level"];
            assert_eq!(level["settled"], 2);
            assert_eq!(body["calibration"]["forecasts"][0]["provisional"], true);
            for metric in ["time_to_drain_hours", "tokens", "usd"] {
                assert_eq!(
                    level["adjusted"][metric],
                    json!({"n": 1, "under_p50": 1.0, "under_p90": 1.0, "without_p90": 0}),
                    "{body}"
                );
                assert_eq!(
                    level["pre_regression_baseline"][metric],
                    json!({"n": 1, "under_p50": 0.0, "under_p90": 1.0, "without_p90": 0}),
                    "{body}"
                );
                assert_eq!(level[metric], level["adjusted"][metric]);
            }
        },
    );
}

/// One blocked episode that returns `delay` after leaving the queue, then
/// one delivery. A zero delay is a return at the same instant as the block.
fn block_that_returned(fixture: &Fixture, delay: Duration) {
    let at = Utc::now() - Duration::days(10);
    let blocked = at + Duration::hours(1);
    let back = blocked + delay;
    dated_task(
        fixture,
        TaskStatus::Done,
        &[
            (at, TaskStatus::InProgress),
            (blocked, TaskStatus::Blocked),
            (back, TaskStatus::Backlog),
            (back + Duration::hours(1), TaskStatus::InProgress),
            (back + Duration::hours(2), TaskStatus::Review),
            (back + Duration::hours(3), TaskStatus::Done),
        ],
    );
}

fn assert_observed_return_can_finish(forecast: &Value, id: &str) {
    let completion = prediction(forecast, id)["completion_probability"]
        .as_f64()
        .unwrap();
    assert!(
        completion >= 0.99,
        "a recorded return must stay possible for a new block: {completion} {}",
        forecast["forecast"]
    );
    let no_return = forecast["forecast"]["outcomes"]["no_return"]
        .as_f64()
        .unwrap();
    assert!(
        no_return <= 0.02,
        "observed returns must not become no-return mass: {no_return}"
    );
    assert!(
        forecast["forecast"]["time_to_drain_hours"]["p50"]
            .as_f64()
            .is_some(),
        "time to drain p50: {}",
        forecast["forecast"]["time_to_drain_hours"]
    );
    assert!(
        forecast["forecast"]["time_to_drain_hours"]["p90"]
            .as_f64()
            .is_some(),
        "time to drain p90: {}",
        forecast["forecast"]["time_to_drain_hours"]
    );
    assert_eq!(forecast["coverage"]["return_tail_unsupported"], 0);
}

#[test]
fn subsecond_and_immediate_returns_stay_drawable() {
    isolated(
        "backlog_outcomes::subsecond_and_immediate_returns_stay_drawable",
        || {
            for delay in [Duration::milliseconds(500), Duration::zero()] {
                let fixture = Fixture::new();
                one_hour_history(&fixture);
                block_that_returned(&fixture, delay);
                let id = backlog_task(&fixture, "Waiting", &["file:wait.rs"], &[], &[]);
                let forecast = forecast(&fixture);
                assert_eq!(forecast["model_version"], 26);
                assert_eq!(
                    forecast["inputs"]["outcomes"]["episodes"],
                    json!({"blocked": 1, "delivered": 1})
                );
                assert_eq!(
                    forecast["inputs"]["outcomes"]["returns"],
                    json!({"waits": 1, "returned": 1, "resolved": 0, "absorbed": 0, "censored": 0})
                );
                assert_observed_return_can_finish(&forecast, &id);
            }

            // Already waiting two hours: the one-hour returns have elapsed,
            // so the draw is the remainder of the day-later return.
            let aged = Fixture::new();
            one_hour_history(&aged);
            block_that_returned(&aged, Duration::hours(1));
            block_that_returned(&aged, Duration::hours(1));
            block_that_returned(&aged, Duration::hours(24));
            dated_task(
                &aged,
                TaskStatus::Blocked,
                &[(Utc::now() - Duration::hours(2), TaskStatus::Blocked)],
            );
            let aged_forecast = forecast(&aged);
            let blocked = aged_forecast["forecast"]["task_predictions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["status"] == "blocked")
                .unwrap();
            let start = blocked["predicted_start_hours"]["p50"].as_f64().unwrap();
            assert!(
                (start - 22.0).abs() < 0.1,
                "age must drop returns already elapsed: {blocked}"
            );

            // A censored wait clamped to the same instant as the only
            // return leaves an unknown tail at age 0. A fresh block is
            // not past that observation.
            let fresh = Fixture::new();
            one_hour_history(&fresh);
            block_that_returned(&fresh, Duration::zero());
            dated_task(
                &fresh,
                TaskStatus::Blocked,
                &[(Utc::now() + Duration::hours(1), TaskStatus::Blocked)],
            );
            let id = backlog_task(&fresh, "Fresh", &["file:fresh.rs"], &[], &[]);
            let fresh_forecast = forecast(&fresh);
            assert_eq!(
                fresh_forecast["inputs"]["outcomes"]["returns"]["censored"],
                1
            );
            assert_eq!(fresh_forecast["coverage"]["return_tail_unsupported"], 0);
            let completion = prediction(&fresh_forecast, &id)["completion_probability"]
                .as_f64()
                .unwrap();
            assert!(
                completion > 0.6,
                "the same-instant return must still be drawn: {completion}"
            );
        },
    );
}

fn quantile_pair(value: &Value) -> (Option<f64>, Option<f64>) {
    (value["p50"].as_f64(), value["p90"].as_f64())
}

fn metric(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("{value} is not a number"))
}

/// Five one-hour deliveries, one episode, and one queued task. The episode's
/// task ends in `status`, which is outside the forecast cohort.
fn forecast_queued_against(
    label: &str,
    status: TaskStatus,
    steps: &[(DateTime<Utc>, TaskStatus)],
) -> (Value, String) {
    let fixture = Fixture::new();
    one_hour_history(&fixture);
    dated_task(&fixture, status, steps);
    let id = backlog_task(&fixture, label, &["file:queued.rs"], &[], &[]);
    let forecast = forecast(&fixture);
    assert_eq!(forecast["model_version"], 26, "{label}");
    assert_eq!(forecast["inputs"]["history_deliveries"], 5, "{label}");
    assert_eq!(forecast["forecast"]["tasks"], 1, "{label}");
    assert_eq!(
        quantile_pair(&prediction(&forecast, &id)["predicted_start_hours"]),
        (Some(0.0), Some(0.0)),
        "{label} must start at once: {}",
        prediction(&forecast, &id)
    );
    (forecast, id)
}

fn assert_return_wait(forecast: &Value, hours: f64, label: &str) {
    let waits = &forecast["forecast"]["wait_hours"];
    assert_eq!(
        quantile_pair(&waits["return"]),
        (Some(hours), Some(hours)),
        "{label} return wait: {waits}"
    );
    for key in [
        "dependency",
        "lock",
        "reservation",
        "footprint",
        "capacity",
        "resource",
    ] {
        assert_eq!(
            quantile_pair(&waits[key]),
            (Some(0.0), Some(0.0)),
            "{label} also counted the wait as {key}: {waits}"
        );
    }
}

fn assert_hold_without_the_wait(forecast: &Value, parallelism: f64, label: &str) {
    let body = &forecast["forecast"];
    assert_eq!(
        quantile_pair(&body["by_complexity"][0]["work_hours"]),
        (Some(2.0), Some(2.0)),
        "{label} slot hold: {body}"
    );
    assert_eq!(
        quantile_pair(&body["effective_parallelism"]),
        (Some(parallelism), Some(parallelism)),
        "{label} kept a slot during the wait: {body}"
    );
}

#[test]
fn censored_blocks_wait_through_the_horizon_without_a_slot() {
    isolated(
        "backlog_outcomes::censored_blocks_wait_through_the_horizon_without_a_slot",
        || {
            let at = Utc::now() - Duration::days(10);
            let hours = |count: i64| at + Duration::hours(count);
            // Still out of the queue, so the only draw is a censored block.
            // The two-hour hold is the slot; the other 2158 hours are not.
            let (censored, _) = forecast_queued_against(
                "Censored",
                TaskStatus::Someday,
                &[
                    (at, TaskStatus::InProgress),
                    (hours(2), TaskStatus::Someday),
                ],
            );
            assert_eq!(
                censored["inputs"]["outcomes"]["episodes"],
                json!({"blocked": 1})
            );
            assert_eq!(
                censored["inputs"]["outcomes"]["returns"],
                json!({"waits": 1, "returned": 0, "resolved": 0, "absorbed": 0, "censored": 1})
            );
            assert_return_wait(&censored, 2_158.0, "censored");
            assert_hold_without_the_wait(&censored, 0.0, "censored");
            assert_eq!(
                metric(&censored["forecast"]["outcomes"]["blocked_attempts"]),
                1.0
            );
            assert_eq!(metric(&censored["forecast"]["outcomes"]["no_return"]), 1.0);
            assert_eq!(metric(&censored["forecast"]["not_expected_to_drain"]), 1.0);
            assert_eq!(metric(&censored["forecast"]["completion_probability"]), 0.0);
            assert!(censored["forecast"]["time_to_drain_hours"]["p50"].is_null());

            // Resolves 24 hours after the block: one finite return wait,
            // then the task is finished and the rest of the horizon is not.
            let (finite, id) = forecast_queued_against(
                "Finite",
                TaskStatus::Done,
                &[
                    (at, TaskStatus::InProgress),
                    (hours(2), TaskStatus::Blocked),
                    (hours(26), TaskStatus::Done),
                ],
            );
            assert_eq!(finite["inputs"]["outcomes"]["returns"]["resolved"], 1);
            assert_return_wait(&finite, 24.0, "finite");
            assert_hold_without_the_wait(&finite, 0.08, "finite");
            assert_eq!(metric(&finite["forecast"]["outcomes"]["no_return"]), 0.0);
            assert_eq!(metric(&finite["forecast"]["not_expected_to_drain"]), 0.0);
            assert_eq!(metric(&finite["forecast"]["completion_probability"]), 1.0);
            assert_eq!(
                metric(&prediction(&finite, &id)["completion_probability"]),
                1.0
            );
            assert_eq!(
                quantile_pair(&finite["forecast"]["time_to_drain_hours"]),
                (Some(26.0), Some(26.0))
            );

            // Absorption ten hours after the block stops there. It is not
            // a censored wait, and it does not finish the task.
            let (absorbed, _) = forecast_queued_against(
                "Absorbed",
                TaskStatus::Rejected,
                &[
                    (at, TaskStatus::InProgress),
                    (hours(2), TaskStatus::Blocked),
                    (hours(12), TaskStatus::Rejected),
                ],
            );
            assert_eq!(absorbed["inputs"]["outcomes"]["returns"]["absorbed"], 1);
            assert_return_wait(&absorbed, 10.0, "absorbed");
            assert_hold_without_the_wait(&absorbed, 0.0, "absorbed");
            assert_eq!(metric(&absorbed["forecast"]["outcomes"]["no_return"]), 1.0);
            assert_eq!(
                metric(&absorbed["forecast"]["outcomes"]["abandoned_attempts"]),
                0.0
            );
            assert_eq!(metric(&absorbed["forecast"]["not_expected_to_drain"]), 1.0);
            assert_eq!(metric(&absorbed["forecast"]["completion_probability"]), 0.0);
            assert!(absorbed["forecast"]["time_to_drain_hours"]["p50"].is_null());

            // Abandonment is the attempt's end, not time out of the queue.
            let (abandoned, _) = forecast_queued_against(
                "Abandoned",
                TaskStatus::Rejected,
                &[
                    (at, TaskStatus::InProgress),
                    (hours(2), TaskStatus::Rejected),
                ],
            );
            assert_eq!(
                abandoned["inputs"]["outcomes"]["episodes"],
                json!({"abandoned": 1})
            );
            assert_eq!(abandoned["inputs"]["outcomes"]["returns"]["waits"], 0);
            assert_return_wait(&abandoned, 0.0, "abandoned");
            assert_hold_without_the_wait(&abandoned, 0.0, "abandoned");
            assert_eq!(
                metric(&abandoned["forecast"]["outcomes"]["abandoned_attempts"]),
                1.0
            );
            assert_eq!(
                metric(&abandoned["forecast"]["outcomes"]["blocked_attempts"]),
                0.0
            );
            assert_eq!(metric(&abandoned["forecast"]["outcomes"]["no_return"]), 1.0);
            assert_eq!(metric(&abandoned["forecast"]["not_expected_to_drain"]), 1.0);
            assert_eq!(
                metric(&abandoned["forecast"]["completion_probability"]),
                0.0
            );
        },
    );
}

/// Delivery-hour samples, five medium failures of `hold_hours` parked in
/// someday, and two medium backlog tasks. The failures are the only
/// episodes, so every drawn attempt fails for that long. The someday tasks
/// stay out of the cohort.
fn forecast_failed_retries(hold_hours: i64) -> Value {
    let fixture = Fixture::new();
    let at = Utc::now() - Duration::days(10);
    one_hour_history(&fixture);
    for _ in 0..5 {
        dated_task(
            &fixture,
            TaskStatus::Someday,
            &[
                (at, TaskStatus::InProgress),
                (at + Duration::hours(hold_hours), TaskStatus::Backlog),
                (
                    at + Duration::hours(hold_hours) + Duration::minutes(1),
                    TaskStatus::Someday,
                ),
            ],
        );
    }
    backlog_task(&fixture, "First", &["file:cap-a.rs"], &[], &[]);
    backlog_task(&fixture, "Second", &["file:cap-b.rs"], &[], &[]);
    let forecast = forecast(&fixture);
    assert_eq!(forecast["forecast"]["tasks"], 2, "{forecast}");
    assert_eq!(forecast["inputs"]["history_deliveries"], 5, "{forecast}");
    assert_eq!(
        forecast["inputs"]["outcomes"]["episodes"],
        json!({"failed": 5}),
        "the duration samples must not dilute the failed pool: {forecast}"
    );
    forecast
}

#[test]
fn attempt_limit_is_the_mean_of_caps_the_drain_started() {
    isolated(
        "backlog_outcomes::attempt_limit_is_the_mean_of_caps_the_drain_started",
        || {
            // One-hour failures finish 25 attempts on each task inside the
            // horizon: 50 starts, and both tasks hit the cap.
            let short = forecast_failed_retries(1);
            let short_outcomes = &short["forecast"]["outcomes"];
            assert_eq!(metric(&short_outcomes["failed_attempts"]), 50.0);
            assert_eq!(metric(&short_outcomes["blocked_attempts"]), 0.0);
            assert_eq!(metric(&short_outcomes["abandoned_attempts"]), 0.0);
            assert_eq!(metric(&short_outcomes["attempt_limited"]), 2.0);
            assert_eq!(short_outcomes["max_attempts"], 25);

            // 100-hour failures reach the 2160-hour horizon after 22
            // starts. The second task never runs, so neither task starts
            // its 25th attempt even though every script has 25 steps.
            let long = forecast_failed_retries(100);
            let long_outcomes = &long["forecast"]["outcomes"];
            assert_eq!(metric(&long_outcomes["failed_attempts"]), 22.0);
            assert_eq!(metric(&long_outcomes["attempt_limited"]), 0.0);
            assert_eq!(long_outcomes["max_attempts"], 25);
            let mut started: Vec<f64> = long["forecast"]["task_predictions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| metric(&row["started_probability"]))
                .collect();
            started.sort_by(f64::total_cmp);
            assert_eq!(started, vec![0.0, 1.0], "{long}");
        },
    );
}

/// One `hours`-long invocation of task `id` ending at `end`, costing `usd`.
fn invocation(fixture: &Fixture, id: &str, end: DateTime<Utc>, hours: u64, usd: f64) {
    invocation_model(fixture, id, end, hours, usd, "gpt-6.1-sol");
}

fn invocation_model(
    fixture: &Fixture,
    id: &str,
    end: DateTime<Utc>,
    hours: u64,
    usd: f64,
    model: &str,
) {
    let run = format!("run-{id}-{}", end.timestamp());
    fixture
        .runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: run.clone(),
            account: None,
            activity_id: "implement_one".into(),
            agent: "codex".into(),
            provider: None,
            model: Some(model.into()),
            task_ids: vec![id.to_string()],
            trace: InvocationTrace {
                duration_ms: hours * 3_600_000,
                usage: TokenUsage {
                    input: 100 * hours,
                    ..Default::default()
                },
                provider_cost_usd: Some(usd),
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
                    "UPDATE invocations SET ts = ?1 WHERE job_run_id = ?2",
                    (end.to_rfc3339(), &run),
                )
                .map_err(|e| orbit_common::OrbitError::Store(e.to_string()))?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn stored_task_forecasts_count_failed_attempts_and_score_like_measures() {
    isolated(
        "backlog_outcomes::stored_task_forecasts_count_failed_attempts_and_score_like_measures",
        || {
            // Five one-hour, $1 deliveries; an outcome pool of one delivered
            // and one two-hour, $2 failed attempt (both parked in someday);
            // one queued medium task and no arrivals.
            let fixture = Fixture::new();
            one_hour_history(&fixture);
            let at = Utc::now() - Duration::days(10);
            dated_task(
                &fixture,
                TaskStatus::Someday,
                &[
                    (at, TaskStatus::InProgress),
                    (at + Duration::hours(1), TaskStatus::Review),
                    (at + Duration::hours(2), TaskStatus::Someday),
                ],
            );
            let failed = dated_task(
                &fixture,
                TaskStatus::Someday,
                &[
                    (at, TaskStatus::InProgress),
                    (at + Duration::hours(2), TaskStatus::Backlog),
                    (at + Duration::hours(3), TaskStatus::Someday),
                ],
            );
            invocation(&fixture, &failed, at + Duration::hours(2), 2, 2.0);
            let queued = backlog_task(&fixture, "Queued", &["file:queued.rs"], &[], &[]);

            let response = json_ok(fixture.server(false).get(ENDPOINT));
            assert_eq!(response["stored"]["recorded"], true, "{response}");
            assert_eq!(
                response["inputs"]["outcomes"]["episodes"],
                json!({"delivered": 1, "failed": 1}),
                "{response}"
            );
            let response = initial_work_forecast_baseline(response);
            let cohort = &response["forecast"];
            assert_eq!(cohort["tasks"], 1, "{response}");
            let simulated = prediction(&response, &queued);
            let stored = backlog_forecasts(fixture.runtime.stored(), 1)
                .unwrap()
                .remove(0);
            assert_eq!(stored.model_version, 26);
            let tasks: Value = serde_json::from_str(&stored.tasks_json).unwrap();
            let task = &tasks[0]["forecast"];
            assert_eq!(tasks[0]["id"], queued.as_str());
            // With one task and no arrivals, its stored quantiles are the
            // cohort's own simulated work and spend.
            assert_eq!(task["usd"], cohort["usd"], "{response}");
            assert_eq!(task["tokens"], cohort["tokens"], "{response}");
            assert_eq!(
                task["work_hours"], cohort["by_complexity"][0]["work_hours"],
                "{response}"
            );
            for metric in ["work_hours", "tokens", "usd"] {
                assert_eq!(task[metric], simulated[metric], "{metric}: {response}");
            }
            // Retries are in it: p90 is above one delivery's $1 and hour,
            // and every failed hour carries its dollar and 100 tokens.
            let p90 = metric(&task["usd"]["p90"]);
            assert!(p90 >= 3.0, "{task}");
            assert_eq!(metric(&task["work_hours"]["p90"]), p90, "{task}");
            assert_eq!(metric(&task["tokens"]["p90"]), 100.0 * p90, "{task}");

            // Calibration: a task done after one failed attempt and a
            // delivery is scored against these stored quantiles in model 10
            // and against one delivery draw in an older snapshot, which
            // stays readable under its own measure. A fresh workspace, so
            // the snapshots are not newer than the one just recorded.
            let fixture = Fixture::new();
            let forecast_at = Utc::now() - Duration::days(3);
            let start = forecast_at + Duration::hours(1);
            let retried = dated_task(
                &fixture,
                TaskStatus::Done,
                &[
                    (start, TaskStatus::InProgress),
                    (start + Duration::hours(2), TaskStatus::Backlog),
                    (start + Duration::hours(3), TaskStatus::InProgress),
                    (start + Duration::hours(4), TaskStatus::Review),
                    (start + Duration::hours(5), TaskStatus::Done),
                ],
            );
            invocation(&fixture, &retried, start + Duration::hours(2), 2, 2.0);
            invocation(&fixture, &retried, start + Duration::hours(4), 1, 1.0);
            let one_delivery = json!({"p50": 1.0, "p90": 1.0});
            // Oldest first: the store refuses a row older than its newest.
            for (version, minutes, forecast) in [
                (
                    9,
                    60,
                    json!({"hours": one_delivery, "tokens": {"p50": 100.0, "p90": 100.0}, "usd": one_delivery}),
                ),
                (10, 0, task.clone()),
            ] {
                let tasks = json!([{"id": retried, "complexity": "medium", "forecast": forecast}]);
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: forecast_at - Duration::minutes(minutes),
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: "{}".into(),
                            tasks_json: tasks.to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            }
            let calibration = &json_ok(fixture.server(false).get(ENDPOINT))["calibration"];
            assert_eq!(calibration["task_hours_measure"], "attempt_work_hours");
            // Two hours held by the failed attempt and the delivery's one,
            // $3 and 300 tokens: inside the retry-aware p90.
            // These persisted predictions belong to model 10. A newer
            // scheduling model must keep their calibration separate.
            assert_eq!(calibration["task_level"]["hours"]["n"], 0);
            let ten = calibration["by_model_version"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model_version"] == 10)
                .unwrap();
            let current = &ten["task_level"];
            for metric in ["hours", "tokens", "usd"] {
                assert_eq!(current[metric]["n"], 1, "{metric}: {calibration}");
                assert_eq!(current[metric]["under_p90"], 1.0, "{metric}: {calibration}");
            }
            let nine = calibration["by_model_version"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model_version"] == 9)
                .unwrap();
            assert_eq!(nine["task_hours_measure"], "delivery_hours");
            for metric in ["hours", "tokens", "usd"] {
                assert_eq!(nine["task_level"][metric]["n"], 1, "{metric}: {nine}");
            }
        },
    );
}

/// Point `id`'s envelope and index at `updated_at`. Opening the HTTP server
/// rebuilds the index from `task.yaml`, so dating only the projection does
/// not keep the metadata old.
fn age_task_metadata(
    fixture: &Fixture,
    id: &str,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) {
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let bundle = registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path;
    let envelope_path = bundle.join("task.yaml");
    let mut envelope: TaskEnvelopeV2 =
        serde_yaml::from_str(&std::fs::read_to_string(&envelope_path).unwrap()).unwrap();
    envelope.created_at = created_at;
    envelope.updated_at = updated_at;
    std::fs::write(&envelope_path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    let index = rusqlite::Connection::open(fixture.global.join("tasks/index.sqlite")).unwrap();
    assert_eq!(
        index
            .execute(
                "UPDATE task_bundle_index SET created_at = ?1, updated_at = ?2, terminal_month = ?3 WHERE task_id = ?4",
                (
                    created_at.to_rfc3339(),
                    updated_at.to_rfc3339(),
                    updated_at.format("%Y-%m").to_string(),
                    id,
                ),
            )
            .unwrap(),
        1
    );
}

fn append_terminal_comment(fixture: &Fixture, id: &str) {
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    fixture_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        fixture.runtime.base().workspace_id().unwrap(),
        fixture.runtime.stored().sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .history
    .update_task_history(
        id,
        TaskHistoryUpdateParams {
            actor: "fixture".into(),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "fixture".into(),
                message: "Delivery evidence recorded after completion".into(),
                operation_id: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn mature_model10_cohort_keeps_retry_slot_hours_outside_the_sample_window() {
    isolated(
        "backlog_outcomes::mature_model10_cohort_keeps_retry_slot_hours_outside_the_sample_window",
        || {
            // Snapshot F is 200 days old. The task holds a slot for two hours
            // with no invocation, then delivers on a one-hour invocation the
            // next day. Metadata stays at that completion, outside
            // lookback + 90 days, while the status log stays readable.
            let fixture = Fixture::new();
            let forecast_at = Utc::now() - Duration::days(200);
            let admitted = forecast_at + Duration::hours(1);
            let failed = forecast_at + Duration::hours(3);
            let reentered = forecast_at + Duration::days(1);
            let delivered = reentered + Duration::hours(1);
            let retried = dated_task(
                &fixture,
                TaskStatus::Done,
                &[
                    (admitted, TaskStatus::InProgress),
                    (failed, TaskStatus::Backlog),
                    (reentered, TaskStatus::InProgress),
                    (delivered, TaskStatus::Done),
                ],
            );
            age_task_metadata(
                &fixture,
                &retried,
                admitted - Duration::minutes(1),
                delivered,
            );
            invocation(&fixture, &retried, delivered, 1, 1.0);

            let within_two = json!({"p50": 2.0, "p90": 2.0});
            // Oldest first: the store refuses a row older than its newest.
            for (version, at, forecast) in [
                (
                    9u32,
                    forecast_at - Duration::hours(1),
                    json!({"hours": within_two, "tokens": within_two, "usd": within_two}),
                ),
                (
                    10,
                    forecast_at,
                    json!({"work_hours": within_two, "tokens": within_two, "usd": within_two}),
                ),
            ] {
                let tasks = json!([{
                    "id": retried,
                    "complexity": "medium",
                    "forecast": forecast,
                }]);
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: at,
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: "{}".into(),
                            tasks_json: tasks.to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap(),
                    "model {version} snapshot was not stored"
                );
            }

            let server = fixture.server(false);
            let hour_calibration = |lookback: i64| {
                let body = json_ok(server.get(&format!("{ENDPOINT}&lookback_days={lookback}")));
                let calibration = &body["calibration"];
                let legacy = calibration["by_model_version"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["model_version"] == 9)
                    .unwrap();
                let ten = calibration["by_model_version"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["model_version"] == 10)
                    .unwrap();
                assert_eq!(
                    calibration["task_level"]["hours"]["n"], 0,
                    "new models keep historical calibration separate"
                );
                (
                    json!({
                        "measure": ten["task_hours_measure"],
                        "current": ten["task_level"]["hours"],
                        "legacy_measure": legacy["task_hours_measure"],
                        "legacy": legacy["task_level"]["hours"],
                        "episodes": body["inputs"]["outcomes"]["episodes"],
                    }),
                    body,
                )
            };
            // 2h failed hold + 1h delivery = 3h, so p90=2 misses (under_p90 0).
            // Invocation-only fallback is 1h and would hit. The legacy row
            // still scores that 1h delivery. The old attempts stay outside
            // the outcome sample.
            let expected = json!({
                "measure": "attempt_work_hours",
                "current": {"n": 1, "under_p50": 0.0, "under_p90": 0.0, "without_p90": 0},
                "legacy_measure": "delivery_hours",
                "legacy": {"n": 1, "under_p50": 1.0, "under_p90": 1.0, "without_p90": 0},
                "episodes": {},
            });
            let (default, default_body) = hour_calibration(30);
            assert_eq!(default, expected, "{default_body}");
            for lookback in [7_i64, 180] {
                let (hours, body) = hour_calibration(lookback);
                assert_eq!(
                    hours, expected,
                    "lookback {lookback} moved the retained cohort's work-hours actual: {body}"
                );
            }
            append_terminal_comment(&fixture, &retried);
            let (commented, commented_body) = hour_calibration(30);
            assert_eq!(
                commented, expected,
                "a terminal comment moved the retained cohort's work-hours actual: {commented_body}"
            );
        },
    );
}

/// A mature current-model snapshot of one measured $1, 100-token origin and the
/// done fix `repair` filed against it afterwards; the fix has no invocation
/// of its own. Returns the calibration after scoring.
fn calibrated_origin_with_unmeasured_fix(
    repair: impl FnOnce(&mut orbit_types::task::TaskEnvelopeV2, &str),
) -> Value {
    let fixture = Fixture::new();
    let version = forecast(&fixture)["model_version"].as_u64().unwrap() as u32;
    let at = Utc::now() - Duration::days(100);
    let step = |hours: i64, to| (at + Duration::hours(hours), to);
    let origin = dated_task(
        &fixture,
        TaskStatus::Done,
        &[step(0, TaskStatus::InProgress), step(1, TaskStatus::Done)],
    );
    invocation_model(
        &fixture,
        &origin,
        at + Duration::hours(1),
        1,
        1.0,
        "claude-opus-4-7",
    );
    let fix = dated_task(
        &fixture,
        TaskStatus::Done,
        &[step(2, TaskStatus::InProgress), step(3, TaskStatus::Done)],
    );
    edit_task(&fixture, &fix, |task| {
        task.created_at = at + Duration::hours(2);
        repair(task, &origin);
    });
    let quantiles = json!({
        "time_to_drain_hours": {"p50": 0.5, "p90": 8.0},
        "tokens": {"p50": 50.0, "p90": 1_000_000.0},
        "usd": {"p50": 0.5, "p90": 2.0},
    });
    assert!(
        record_backlog_forecast(
            fixture.runtime.stored(),
            StoredBacklogForecast {
                workspace_id: String::new(),
                forecast_at: at - Duration::hours(2),
                model_version: version,
                inputs_json: "{}".into(),
                result_json: quantiles.to_string(),
                tasks_json: json!([{"id": origin, "complexity": "medium", "forecast": {}}])
                    .to_string(),
            },
            Duration::minutes(1),
        )
        .unwrap()
    );
    forecast(&fixture)["calibration"].clone()
}

#[test]
fn an_in_origin_review_repair_keeps_the_measured_origin_spend_scorable() {
    isolated(
        "backlog_outcomes::an_in_origin_review_repair_keeps_the_measured_origin_spend_scorable",
        || {
            let relation = |relation_type, origin: &str| orbit_types::task::TaskRelation {
                relation_type,
                target: origin.into(),
                regression: None,
            };
            // Repaired by the origin's landing review: its spend is the
            // origin's, counted once.
            let calibration = calibrated_origin_with_unmeasured_fix(|task, origin| {
                task.tags = vec!["defect-record".into()];
                task.relations = vec![
                    relation(orbit_types::task::TaskRelationType::RegressionFrom, origin),
                    relation(orbit_types::task::TaskRelationType::SpawnedFrom, origin),
                ];
            });
            let row = &calibration["forecasts"][0];
            assert_eq!(row["actual"]["usd"], 1.0, "{calibration}");
            assert_eq!(row["actual"]["tokens"], 100.0, "{calibration}");
            assert_eq!(row["actual"]["drained"], true, "{calibration}");
            let level = &calibration["forecast_level"]["adjusted"];
            assert_eq!(
                level["usd"],
                json!({"n": 1, "under_p50": 0.0, "under_p90": 1.0, "without_p90": 0}),
                "{calibration}"
            );
            assert_eq!(
                level["tokens"],
                json!({"n": 1, "under_p50": 0.0, "under_p90": 1.0, "without_p90": 0}),
                "{calibration}"
            );

            // Repaired by hand: the fix's spend is unknown and stays missing.
            let calibration = calibrated_origin_with_unmeasured_fix(|task, origin| {
                task.relations = vec![relation(
                    orbit_types::task::TaskRelationType::RegressionFrom,
                    origin,
                )];
            });
            let row = &calibration["forecasts"][0];
            assert!(row["actual"]["usd"].is_null(), "{calibration}");
            assert!(row["actual"]["tokens"].is_null(), "{calibration}");
            assert_eq!(
                calibration["forecast_level"]["adjusted"]["usd"]["n"], 0,
                "{calibration}"
            );
        },
    );
}

#[test]
fn blocked_task_past_thin_return_cell_falls_back_to_wider_supported_basis() {
    isolated(
        "backlog_outcomes::blocked_task_past_thin_return_cell_falls_back_to_wider_supported_basis",
        || {
            let fixture = Fixture::new();
            one_hour_history(&fixture);
            let now = Utc::now();
            let base = now - Duration::days(10);
            // Thin 5-wait cell for medium × opus: three short returns (1h,
            // 2h, 5h), one ongoing censored wait in someday (4h), and the
            // currently blocked task itself (12h) — past every completed
            // observation in the cell.
            for wait_hours in [1, 2, 5] {
                dated_task_with(
                    &fixture,
                    TaskComplexity::Medium,
                    Some("opus"),
                    TaskStatus::Done,
                    &[
                        (base, TaskStatus::Blocked),
                        (base + Duration::hours(wait_hours), TaskStatus::Backlog),
                        (
                            base + Duration::hours(wait_hours) + Duration::minutes(1),
                            TaskStatus::InProgress,
                        ),
                        (base + Duration::hours(wait_hours + 1), TaskStatus::Done),
                    ],
                );
            }
            dated_task_with(
                &fixture,
                TaskComplexity::Medium,
                Some("opus"),
                TaskStatus::Someday,
                &[
                    (now - Duration::hours(4), TaskStatus::Blocked),
                    (now - Duration::hours(3), TaskStatus::Someday),
                ],
            );
            // Wider medium history (sonnet) with supported 24h returns past
            // the blocked task's 12h wait age.
            for _ in 0..5 {
                dated_task_with(
                    &fixture,
                    TaskComplexity::Medium,
                    Some("sonnet"),
                    TaskStatus::Done,
                    &[
                        (base, TaskStatus::Blocked),
                        (base + Duration::hours(24), TaskStatus::Backlog),
                        (
                            base + Duration::hours(24) + Duration::minutes(1),
                            TaskStatus::InProgress,
                        ),
                        (base + Duration::hours(25), TaskStatus::Done),
                    ],
                );
            }
            let blocked = dated_task_with(
                &fixture,
                TaskComplexity::Medium,
                Some("opus"),
                TaskStatus::Blocked,
                &[(now - Duration::hours(12), TaskStatus::Blocked)],
            );
            backlog_task(&fixture, "Ready work", &["file:ready.rs"], &[], &[]);

            let body = forecast(&fixture);
            assert_eq!(body["model_version"], 26);
            assert_eq!(body["coverage"]["return_tail_unsupported"], 0, "{body}");
            let row = prediction(&body, &blocked);
            assert!(row["unforecastable"].is_null(), "{row}");
            assert_eq!(row["return_basis"], "complexity", "{row}");
            assert_eq!(row["return_support"]["tail_unsupported"], false, "{row}");
            assert!(
                row["completion_probability"].as_f64().unwrap() > 0.9,
                "wider basis must yield a supported return draw: {row}"
            );
            let totals = &body["forecast"];
            assert!(totals["schedulable_subset"].is_null(), "{totals}");
            for metric_key in ["time_to_drain_hours", "tokens", "usd"] {
                assert!(
                    totals[metric_key]["p50"].as_f64().is_some(),
                    "{metric_key} p50 must be non-null: {totals}"
                );
                assert!(
                    totals[metric_key]["p90"].as_f64().is_some(),
                    "{metric_key} p90 must be non-null: {totals}"
                );
            }
        },
    );
}

#[test]
fn blocked_task_past_every_return_observation_is_unforecastable_with_subset() {
    isolated(
        "backlog_outcomes::blocked_task_past_every_return_observation_is_unforecastable_with_subset",
        || {
            let fixture = Fixture::new();
            one_hour_history(&fixture);
            let now = Utc::now();
            let base = now - Duration::days(10);
            // Every return observation in the entire workspace is <= 5h, plus
            // two open censored waits, so even the widest basis cannot support
            // the 12h blocked task.
            for wait_hours in [1, 2, 5] {
                dated_task_with(
                    &fixture,
                    TaskComplexity::Medium,
                    Some("opus"),
                    TaskStatus::Done,
                    &[
                        (base, TaskStatus::Blocked),
                        (base + Duration::hours(wait_hours), TaskStatus::Backlog),
                        (
                            base + Duration::hours(wait_hours) + Duration::minutes(1),
                            TaskStatus::InProgress,
                        ),
                        (base + Duration::hours(wait_hours + 1), TaskStatus::Done),
                    ],
                );
            }
            dated_task_with(
                &fixture,
                TaskComplexity::Medium,
                Some("opus"),
                TaskStatus::Someday,
                &[
                    (now - Duration::hours(4), TaskStatus::Blocked),
                    (now - Duration::hours(3), TaskStatus::Someday),
                ],
            );
            let blocked = dated_task_with(
                &fixture,
                TaskComplexity::Medium,
                Some("opus"),
                TaskStatus::Blocked,
                &[(now - Duration::hours(12), TaskStatus::Blocked)],
            );
            let downstream = backlog_task(
                &fixture,
                "Waits on blocked",
                &["file:downstream.rs"],
                &[],
                &[&blocked],
            );
            let free = backlog_task(&fixture, "Free work", &["file:free.rs"], &[], &[]);

            let body = forecast(&fixture);
            assert_eq!(body["model_version"], 26);
            let coverage = &body["coverage"];
            assert_eq!(coverage["return_tail_unsupported"], 1, "{coverage}");
            assert_eq!(coverage["dependency_unforecastable"], 1, "{coverage}");
            assert_eq!(
                coverage["dependency_unforecastable_reasons"],
                json!({"upstream": 1}),
                "{coverage}"
            );
            let blocked_row = prediction(&body, &blocked);
            assert_eq!(
                blocked_row["unforecastable"], "return_tail_unsupported",
                "{blocked_row}"
            );
            assert!(
                blocked_row["completion_probability"].is_null(),
                "{blocked_row}"
            );
            assert_eq!(prediction(&body, &downstream)["unforecastable"], "upstream");
            assert_eq!(prediction(&body, &free)["completion_probability"], 1.0);

            let totals = &body["forecast"];
            let unknown = json!({"p50": null, "p90": null});
            for metric_key in ["time_to_drain_hours", "tokens", "usd"] {
                assert_eq!(totals[metric_key], unknown, "{metric_key}: {totals}");
            }
            assert!(totals["drain_probability"].is_null(), "{totals}");
            assert!(totals["completion_probability"].is_null(), "{totals}");
            assert!(totals["not_expected_to_drain"].is_null(), "{totals}");
            let subset = &totals["schedulable_subset"];
            assert_eq!(subset["tasks"], 1, "{subset}");
            assert_eq!(subset["of"], 3, "{subset}");
            assert_eq!(subset["time_to_drain_hours"]["p50"], 1.0, "{subset}");
            assert!(subset["tokens"]["p50"].as_f64().is_some(), "{subset}");
            assert!(subset["usd"]["p50"].as_f64().is_some(), "{subset}");
        },
    );
}

#[test]
fn someday_or_archived_dependency_stores_scorable_subset_series() {
    isolated(
        "backlog_outcomes::someday_or_archived_dependency_stores_scorable_subset_series",
        || {
            let fixture = Fixture::new();
            one_hour_history(&fixture);
            let someday = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Deferred idea".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Someday),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            let archived_task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Old work".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            task::archive_task_as_operator(&fixture.runtime, &archived_task.id, false).unwrap();
            let archived = archived_task.id.to_string();
            backlog_task(
                &fixture,
                "Blocked on someday",
                &["file:someday.rs"],
                &[],
                &[&someday],
            );
            backlog_task(
                &fixture,
                "Blocked on archived",
                &["file:archived.rs"],
                &[],
                &[&archived],
            );
            backlog_task(&fixture, "Schedulable work", &["file:free.rs"], &[], &[]);

            let server = fixture.server(false);
            let response = json_ok(server.get(ENDPOINT));
            assert_eq!(response["stored"]["recorded"], true, "{response}");
            assert_eq!(response["coverage"]["dependency_unforecastable"], 2);
            assert!(
                response["forecast"]["time_to_drain_hours"]["p50"].is_null(),
                "{}",
                response["forecast"]
            );
            let series = response["calibration"]["forecast_level"]["series"]
                .as_array()
                .unwrap();
            let keys: Vec<&str> = series.iter().filter_map(|s| s["key"].as_str()).collect();
            assert!(keys.contains(&"schedulable_subset"), "{keys:?}");
            assert!(
                keys.contains(&"pre_regression_baseline_schedulable_subset"),
                "{keys:?}"
            );
            let row = &response["calibration"]["forecasts"][0];
            let scorable = row["scorable_series"].as_array().unwrap();
            assert!(
                !scorable.is_empty(),
                "stored snapshot with schedulable task must carry a scorable series: {row}"
            );
            assert!(
                scorable.iter().any(|k| {
                    k == "schedulable_subset" || k == "pre_regression_baseline_schedulable_subset"
                }),
                "{scorable:?}"
            );
            assert!(row["unscorable_reason"].is_null(), "{row}");
            assert_eq!(response["calibration"]["unscorable_forecasts"], 0);

            // Second canonical read serves the stored snapshot with the same scorable series.
            let stored = json_ok(server.get(ENDPOINT));
            assert_eq!(stored["served_from"], "stored");
            assert_eq!(
                stored["calibration"]["forecasts"][0]["scorable_series"],
                row["scorable_series"]
            );
        },
    );
}

#[test]
fn schedulable_subset_scores_without_baseline_substitution_or_unforecastable_drain() {
    isolated(
        "backlog_outcomes::schedulable_subset_scores_without_baseline_substitution_or_unforecastable_drain",
        || {
            let fixture = Fixture::new();
            let version = forecast(&fixture)["model_version"].as_u64().unwrap() as u32;
            let at = Utc::now() - Duration::days(100);
            let subset_task = dated_task(
                &fixture,
                TaskStatus::Done,
                &[
                    (at, TaskStatus::InProgress),
                    (at + Duration::hours(2), TaskStatus::Done),
                ],
            );
            invocation_model(
                &fixture,
                &subset_task,
                at + Duration::hours(2),
                1,
                1.0,
                "claude-opus-4-7",
            );
            let someday_dep = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Someday blocker".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Someday),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            let archived_dep_task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "Archived blocker".into(),
                    complexity: TaskComplexity::Medium,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            task::archive_task_as_operator(&fixture.runtime, &archived_dep_task.id, false).unwrap();
            let archived_dep = archived_dep_task.id.to_string();
            let unknown = json!({"p50": null, "p90": null});
            let store = |when, result: Value, tasks: Value| {
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: when,
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: result.to_string(),
                            tasks_json: tasks.to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            };
            // Store oldest first so the hourly throttle admits each snapshot.
            // Snapshot C: missing unforecastable markers refuses to score subset.
            store(
                at - Duration::hours(2),
                json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "schedulable_subset": {
                        "tasks": 1, "of": 2,
                        "time_to_drain_hours": {"p50": 4.0, "p90": 8.0},
                        "tokens": unknown, "usd": unknown,
                    },
                }),
                json!([
                    {"id": subset_task, "complexity": "medium", "forecast": {}},
                    {"id": someday_dep, "complexity": "medium", "forecast": {}},
                ]),
            );
            // Snapshot B: adjusted subset withheld, baseline subset present.
            // Observed subset drain = 3h > p50 (0.5h) and > p90 (1.5h) => 0.0, 0.0.
            store(
                at - Duration::hours(1),
                json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "schedulable_subset": {
                        "tasks": 1, "of": 2,
                        "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    },
                    "pre_regression_baseline": {
                        "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                        "schedulable_subset": {
                            "tasks": 1, "of": 2,
                            "time_to_drain_hours": {"p50": 0.5, "p90": 1.5},
                            "tokens": {"p50": 0.0, "p90": 1_000_000.0},
                            "usd": {"p50": 0.5, "p90": 2.0},
                        },
                    },
                }),
                json!([
                    {
                        "id": subset_task,
                        "complexity": "medium",
                        "unforecastable": null,
                        "forecast": {}
                    },
                    {
                        "id": archived_dep,
                        "complexity": "medium",
                        "unforecastable": "archived",
                        "forecast": {}
                    },
                ]),
            );
            // Snapshot A: adjusted subset present, no baseline subset.
            // Observed subset drain = 2h <= p50 (4h) and <= p90 (8h) => 1.0, 1.0.
            store(
                at,
                json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "schedulable_subset": {
                        "tasks": 1, "of": 2,
                        "time_to_drain_hours": {"p50": 4.0, "p90": 8.0},
                        "tokens": {"p50": 0.0, "p90": 1_000_000.0},
                        "usd": {"p50": 0.5, "p90": 2.0},
                    },
                }),
                json!([
                    {
                        "id": subset_task,
                        "complexity": "medium",
                        "unforecastable": null,
                        "forecast": {}
                    },
                    {
                        "id": someday_dep,
                        "complexity": "medium",
                        "unforecastable": "someday",
                        "forecast": {}
                    },
                ]),
            );

            let body = forecast(&fixture);
            let calibration = &body["calibration"];
            let level = &calibration["forecast_level"];
            assert_eq!(level["adjusted"]["time_to_drain_hours"]["n"], 0);
            assert_eq!(
                level["pre_regression_baseline"]["time_to_drain_hours"]["n"],
                0
            );
            assert_eq!(
                level["schedulable_subset"]["time_to_drain_hours"],
                json!({"n": 1, "under_p50": 1.0, "under_p90": 1.0, "without_p90": 0}),
                "baseline subset must not fill adjusted subset: {level}"
            );
            assert_eq!(
                level["pre_regression_baseline_schedulable_subset"]["time_to_drain_hours"],
                json!({"n": 1, "under_p50": 0.0, "under_p90": 0.0, "without_p90": 0}),
                "{level}"
            );
            assert_eq!(level["subset_settled"], 2);
            assert_eq!(level["subset_not_drained"], 0);
            assert_eq!(level["settled"], 2);
            assert_eq!(level["not_drained"], 2);

            let rows = calibration["forecasts"].as_array().unwrap();
            let row_a = &rows[0];
            assert_eq!(row_a["scorable_series"], json!(["schedulable_subset"]));
            assert_eq!(row_a["scored_subset"], true);
            assert_eq!(row_a["scored_whole"], true);
            assert_eq!(row_a["actual"]["drained"], false);
            assert!(row_a["actual"]["time_to_drain_hours"].is_null());
            assert_eq!(row_a["subset_actual"]["drained"], true);
            assert_eq!(row_a["subset_actual"]["time_to_drain_hours"], 2.0);
            assert_eq!(row_a["subset_actual"]["tasks"], 1);
            assert_eq!(row_a["subset_actual"]["of"], 2);
            assert_eq!(
                row_a["residual"]["schedulable_subset_time_to_drain_hours"],
                json!(-0.693)
            );
            let row_b = &rows[1];
            assert_eq!(
                row_b["scorable_series"],
                json!(["pre_regression_baseline_schedulable_subset"])
            );
            assert_eq!(row_b["scored_subset"], true);
            assert_eq!(row_b["actual"]["drained"], false);
            assert_eq!(row_b["subset_actual"]["drained"], true);
            assert_eq!(row_b["subset_actual"]["time_to_drain_hours"], 3.0);
            assert!(
                row_b["residual"]["schedulable_subset_time_to_drain_hours"].is_null(),
                "adjusted residual must not borrow baseline: {row_b}"
            );
            let row_c = &rows[2];
            assert_eq!(row_c["scorable_series"], json!([]));
            assert_eq!(row_c["scored_subset"], false);
            assert_eq!(row_c["unscorable_reason"], "no_schedulable_quantiles");
        },
    );
}

#[test]
fn unscorable_snapshots_expose_count_and_reason_without_awaiting_settlement() {
    isolated(
        "backlog_outcomes::unscorable_snapshots_expose_count_and_reason_without_awaiting_settlement",
        || {
            let fixture = Fixture::new();
            let version = forecast(&fixture)["model_version"].as_u64().unwrap() as u32;
            let now = Utc::now();
            let unknown = json!({"p50": null, "p90": null});
            let store = |when, result: Value, tasks: Value| {
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: when,
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: result.to_string(),
                            tasks_json: tasks.to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            };
            // Store oldest first so the hourly throttle admits each snapshot.
            store(
                now - Duration::days(2),
                json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "unavailable": {"simulation_cut": true},
                }),
                json!([
                    {
                        "id": "ORB-99998",
                        "complexity": "medium",
                        "unforecastable": null,
                        "forecast": {}
                    },
                ]),
            );
            store(
                now - Duration::days(1),
                json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "schedulable_subset": {
                        "tasks": 0, "of": 1,
                        "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    },
                }),
                json!([
                    {
                        "id": "ORB-99999",
                        "complexity": "medium",
                        "unforecastable": "someday",
                        "forecast": {}
                    },
                ]),
            );

            let body = forecast(&fixture);
            let calibration = &body["calibration"];
            assert_eq!(calibration["unscorable_forecasts"], 2, "{calibration}");
            assert_eq!(
                calibration["unscorable_reasons"],
                json!({"all_tasks_unforecastable": 1, "simulation_cut": 1}),
                "{calibration}"
            );
            let level = &calibration["forecast_level"];
            assert_eq!(level["unscorable_forecasts"], 2);
            assert_eq!(
                level["unscorable_reasons"],
                calibration["unscorable_reasons"]
            );
            assert_eq!(calibration["mature_forecasts"], 0);
            let rows = calibration["forecasts"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["unscorable_reason"], "all_tasks_unforecastable");
            assert_eq!(rows[1]["unscorable_reason"], "simulation_cut");
            for row in rows {
                assert_eq!(row["scorable_series"], json!([]), "{row}");
                assert_eq!(row["provisional"], false, "{row}");
                assert!(row["observation_cutoff"].is_null(), "{row}");
                assert_eq!(row["settled"], false, "{row}");
                assert_eq!(row["scored_whole"], false, "{row}");
                assert_eq!(row["scored_subset"], false, "{row}");
            }
        },
    );
}

#[test]
fn p50_only_subset_snapshots_score_the_p50_and_count_the_missing_p90() {
    isolated(
        "backlog_outcomes::p50_only_subset_snapshots_score_the_p50_and_count_the_missing_p90",
        || {
            let fixture = Fixture::new();
            let version = forecast(&fixture)["model_version"].as_u64().unwrap() as u32;
            let now = Utc::now();
            let at = now - Duration::days(100);
            let delivered = dated_task(
                &fixture,
                TaskStatus::Done,
                &[
                    (at, TaskStatus::InProgress),
                    (at + Duration::hours(2), TaskStatus::Done),
                ],
            );
            invocation_model(
                &fixture,
                &delivered,
                at + Duration::hours(2),
                1,
                1.0,
                "claude-opus-4-7",
            );
            let open = |title: &str, status| {
                task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: title.into(),
                        complexity: TaskComplexity::Medium,
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .unwrap()
                .id
                .to_string()
            };
            let held = open("Held out of the drain", TaskStatus::Backlog);
            let waiting = open("Still waiting", TaskStatus::Backlog);
            let someday = open("Someday", TaskStatus::Someday);
            let unknown = json!({"p50": null, "p90": null});
            let store = |when, subset_p50: Option<f64>, tasks: Value| {
                let subset_tasks = tasks.as_array().unwrap().len() - 1;
                let mut result = json!({
                    "time_to_drain_hours": unknown, "tokens": unknown, "usd": unknown,
                    "schedulable_subset": {
                        "tasks": subset_tasks, "of": subset_tasks + 1,
                        "time_to_drain_hours": {"p50": subset_p50, "p90": null},
                        "tokens": unknown, "usd": unknown,
                    },
                });
                // Both baseline quantiles would be missed, so borrowing them
                // for the adjusted p90 would show in its rate.
                if subset_p50.is_some() {
                    result["pre_regression_baseline"] = json!({
                        "schedulable_subset": {
                            "tasks": subset_tasks, "of": subset_tasks + 1,
                            "time_to_drain_hours": {"p50": 0.5, "p90": 1.5},
                            "tokens": unknown, "usd": unknown,
                        },
                    });
                }
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        StoredBacklogForecast {
                            workspace_id: String::new(),
                            forecast_at: when,
                            model_version: version,
                            inputs_json: "{}".into(),
                            result_json: result.to_string(),
                            tasks_json: tasks.to_string(),
                        },
                        Duration::minutes(1),
                    )
                    .unwrap()
                );
            };
            let outside = json!(
                {"id": someday, "complexity": "medium", "unforecastable": "someday", "forecast": {}}
            );
            let with_held = json!([
                {"id": delivered, "complexity": "medium", "forecast": {}},
                {"id": held, "complexity": "medium", "drain_hold": "no_drain", "forecast": {}},
                outside,
            ]);
            // Oldest first so the hourly throttle admits each snapshot:
            // neither quantile, a missed p50, a met p50, and a young snapshot
            // whose open task is already past its p50.
            store(at - Duration::hours(2), None, with_held.clone());
            store(at - Duration::hours(1), Some(1.0), with_held.clone());
            store(at, Some(4.0), with_held);
            store(
                now - Duration::days(1),
                Some(0.5),
                json!([
                    {"id": waiting, "complexity": "medium", "forecast": {}},
                    outside,
                ]),
            );

            let body = forecast(&fixture);
            let calibration = &body["calibration"];
            let level = &calibration["forecast_level"];
            // The met and missed p50s settle; the young snapshot adds nothing.
            assert_eq!(
                level["schedulable_subset"]["time_to_drain_hours"],
                json!({"n": 2, "under_p50": 0.5, "under_p90": null, "without_p90": 2}),
                "{level}"
            );
            assert_eq!(level["subset_settled"], 2, "{level}");
            assert_eq!(level["subset_not_drained"], 0, "{level}");
            assert_eq!(
                level["pre_regression_baseline_schedulable_subset"]["time_to_drain_hours"],
                json!({"n": 2, "under_p50": 0.0, "under_p90": 0.0, "without_p90": 0}),
                "{level}"
            );
            assert_eq!(
                calibration["unscorable_reasons"],
                json!({"no_schedulable_quantiles": 1}),
                "{calibration}"
            );

            let rows = calibration["forecasts"].as_array().unwrap();
            let young = &rows[0];
            assert_eq!(young["provisional"], true, "{young}");
            assert_eq!(young["scored_subset"], false, "{young}");
            assert!(young["subset_actual"].is_null(), "{young}");
            for row in &rows[..3] {
                let series = row["scorable_series"].as_array().unwrap();
                assert!(series.contains(&json!("schedulable_subset")), "{row}");
                assert!(row["unscorable_reason"].is_null(), "{row}");
            }
            assert_eq!(rows[3]["scorable_series"], json!([]), "{body}");
            assert_eq!(rows[3]["unscorable_reason"], "no_schedulable_quantiles");
        },
    );
}
