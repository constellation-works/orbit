//! Regression costs must be visible at the public forecast boundary.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::gc::test_support as gc;
use orbit_core::app::task;
use orbit_core::test_support::fixture_store;
use orbit_core::test_support::fixture_store::contract::TaskHistoryUpdateParams;
use orbit_core::unit::backlog_forecast::{backlog_forecasts, record_backlog_forecast};
use orbit_types::task::{
    CONTEXT_FILES_WIDENED_EVENT, ContextFilesWidening, ContextWideningStep, Task, TaskComplexity,
    TaskDecision, TaskEnvelopeV2, TaskEventRowV2, TaskHistoryEntry, TaskRelation, TaskRelationType,
    TaskStatus,
};
use serde_json::{Value, json};

use super::backlog_forecast::{
    CompletedDelivery, ENDPOINT, backlog_task, completed, completed_delivery_with_provider_tokens,
    forecast_tick, history, prediction,
};
use super::support::{Fixture, isolated, json_ok};

const WIDE: [&str; 3] = ["file:risky.rs", "file:risky-a.rs", "file:risky-b.rs"];

fn bundle_path(fixture: &Fixture, id: &str) -> std::path::PathBuf {
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path
}

/// A legacy done record: its history keeps no transition into done.
fn forget_completion(fixture: &Fixture, id: &str) {
    let path = bundle_path(fixture, id).join("events.jsonl");
    let events = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut event: TaskEventRowV2 = serde_json::from_str(line).unwrap();
            if event.to_status == Some(TaskStatus::Done) {
                event.to_status = None;
            }
            serde_json::to_string(&event).unwrap() + "\n"
        })
        .collect::<String>();
    std::fs::write(path, events).unwrap();
}

pub(super) fn edit_task(fixture: &Fixture, id: &str, edit: impl FnOnce(&mut TaskEnvelopeV2)) {
    let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
        &fixture_store::maintenance::task_registry::task_registry_path(
            &fixture.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let path = registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path
        .join("task.yaml");
    let mut envelope: TaskEnvelopeV2 =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut envelope);
    std::fs::write(path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
}

fn link(target: &str) -> TaskRelation {
    TaskRelation {
        relation_type: TaskRelationType::RegressionFrom,
        target: target.into(),
        regression: None,
    }
}

fn measured_history(fixture: &Fixture, lag: Duration, missing_usd: bool) {
    seeded_history(fixture, lag, missing_usd, false);
}

/// Five regressed origins, five clean tasks and five fixes. `sized` varies
/// their footprints so riskiness, which fits size alone, has a slope:
/// three-file tasks regress more often (4 of 9) than one-file tasks (1 of
/// 6), with both outcomes at each size. Otherwise every task declares one
/// file.
fn seeded_history(fixture: &Fixture, lag: Duration, missing_usd: bool, sized: bool) {
    let now = Utc::now();
    for index in 0..5 {
        let risky = completed(fixture, now - Duration::days(2) - lag);
        edit_task(fixture, &risky, |task| {
            task.context_files = if index == 0 || !sized {
                vec!["file:risky.rs".into()]
            } else {
                WIDE.iter().map(|path| (*path).into()).collect()
            }
        });
        let safe = completed(fixture, now - Duration::days(2));
        edit_task(fixture, &safe, |task| {
            task.context_files = vec!["file:safe.rs".into()]
        });
        // With `missing_usd`, the fix has neither provider nor derived cost:
        // a `claude` provider on an unpriced model keeps normalized tokens
        // while its cost stays unknown. Nulling only `provider_cost_usd` on
        // the priced model would leave a derived cost to fill the gap.
        let fix = if missing_usd {
            completed_delivery_with_provider_tokens(
                fixture,
                CompletedDelivery {
                    at: now - Duration::days(1),
                    complexity: TaskComplexity::Medium,
                    model: "claude-unpriced",
                    provider: Some("claude"),
                    usd: None,
                    hours: 1,
                    tokens: 100,
                },
            )
        } else {
            completed(fixture, now - Duration::days(1))
        };
        edit_task(fixture, &fix, |task| {
            let suffixes: &[&str] = if sized { &["", "-a", "-b"] } else { &[""] };
            task.context_files = suffixes
                .iter()
                .map(|suffix| format!("file:fix-{index}{suffix}.rs"))
                .collect();
            task.created_at = now - Duration::days(2);
            task.relations = vec![link(&risky)];
        });
    }
}

fn risk_forecast(paths: &[&str], lag: Duration, missing_usd: bool) -> Value {
    sized_risk_forecast(paths, lag, missing_usd, false)
}

fn sized_risk_forecast(paths: &[&str], lag: Duration, missing_usd: bool, sized: bool) -> Value {
    let fixture = Fixture::new();
    seeded_history(&fixture, lag, missing_usd, sized);
    for _ in 0..3 {
        backlog_task(&fixture, "Future work", paths, &[], &[]);
    }
    let server = fixture.server(false);
    json_ok(server.get(&format!("{ENDPOINT}&concurrency=1")))
}

#[test]
fn regression_draws_add_cost_time_and_count_prior_fallbacks() {
    isolated(
        "backlog_rework::regression_draws_add_cost_time_and_count_prior_fallbacks",
        || {
            let high = sized_risk_forecast(&WIDE, Duration::hours(1), false, true);
            let low = sized_risk_forecast(&["file:safe.rs"], Duration::hours(1), false, true);
            assert!(high["model_version"].as_u64().unwrap() > 7);
            assert_eq!(high["inputs"]["admission_factors"]["regression_rework"], 3);
            assert_eq!(high["coverage"]["risk_prior_fallbacks"], 0);
            for metric in ["time_to_drain_hours", "usd", "tokens"] {
                assert!(
                    high["forecast"][metric]["p50"].as_f64().unwrap()
                        > low["forecast"][metric]["p50"].as_f64().unwrap(),
                    "{metric}: high={} low={}",
                    high["forecast"],
                    low["forecast"]
                );
            }
            assert!(
                high["forecast"]["regression_rework"]["expected_followups"]
                    .as_f64()
                    .unwrap()
                    > low["forecast"]["regression_rework"]["expected_followups"]
                        .as_f64()
                        .unwrap()
            );
            assert_eq!(high["forecast"]["regression_rework"]["generation_limit"], 1);
            let prior = risk_forecast(&[], Duration::hours(1), false);
            assert_eq!(prior["coverage"]["risk_prior_fallbacks"], 3);
            assert_eq!(prior["coverage"]["risk_unestimated"], 0);
            assert!(
                prior["forecast"]["regression_rework"]["expected_followups"]
                    .as_f64()
                    .unwrap()
                    > 0.0
            );
            assert!(prior["forecast"]["task_predictions"][0]["riskiness"]["probability"].is_null());
            assert_eq!(prior["arrivals"]["excluded_regression_filings"], 5);
        },
    );
}

#[test]
fn regression_detection_lags_and_unknown_costs_are_not_discarded() {
    isolated(
        "backlog_rework::regression_detection_lags_and_unknown_costs_are_not_discarded",
        || {
            let delayed = risk_forecast(&["file:risky.rs"], Duration::days(10), false);
            assert!(
                delayed["forecast"]["time_to_drain_hours"]["p50"]
                    .as_f64()
                    .unwrap()
                    >= 240.0
            );
            // The lag is reported apart from the backlog's own chain, and the
            // adjusted totals still include it.
            let forecast = &delayed["forecast"];
            let path = forecast["critical_path_hours"]["p50"].as_f64().unwrap();
            let unfiled = forecast["critical_path_without_filing_hours"]["p50"]
                .as_f64()
                .unwrap();
            assert!(path >= 240.0, "{forecast}");
            assert!(unfiled < 24.0, "{forecast}");
            assert!(
                forecast["wait_hours"]["regression_detection"]["p50"]
                    .as_f64()
                    .unwrap()
                    >= 240.0,
                "{forecast}"
            );
            assert!(path - unfiled >= 240.0 - 1e-6, "{forecast}");
            let outside = risk_forecast(&["file:risky.rs"], Duration::days(100), false);
            // The old origins are outside the risk window, so these tasks use a
            // supported workspace prior, without inventing a UI estimate.
            assert!(
                outside["forecast"]["regression_rework"]["detection_outside_horizon"]
                    .as_f64()
                    .unwrap()
                    > 0.0
            );
            assert_eq!(
                outside["forecast"]["regression_rework"]["expected_followups"],
                0.0
            );
            assert_eq!(outside["forecast"]["usd"]["p90"], 3.0);
            // Supported draws whose follow-ups all fall past the horizon have
            // no filing lag: a measured zero, not an unknown.
            assert_eq!(
                outside["forecast"]["wait_hours"]["regression_detection"]["p50"], 0.0,
                "{outside}"
            );
            let missing = risk_forecast(&["file:risky.rs"], Duration::hours(1), true);
            assert!(
                missing["forecast"]["usd"]["p90"].is_null(),
                "unknown regression-fix costs must keep adjusted USD unknown: {}",
                missing["forecast"]
            );
            assert!(missing["forecast"]["tokens"]["p90"].as_f64().unwrap() > 0.0);
        },
    );
}

/// Five regressed origins, each with two measured fixes, and five clean
/// tasks. Every bundle therefore holds two follow-ups.
fn double_fix_history(fixture: &Fixture, lag: Duration) {
    let now = Utc::now();
    for index in 0..5 {
        let risky = completed(fixture, now - Duration::days(2) - lag);
        edit_task(fixture, &risky, |task| {
            task.context_files = vec!["file:risky.rs".into()]
        });
        for suffix in ["a", "b"] {
            let path = format!("file:fix-{index}{suffix}.rs");
            measured_fix(fixture, &risky, &[path.as_str()]);
        }
        let safe = completed(fixture, now - Duration::days(2));
        edit_task(fixture, &safe, |task| {
            task.context_files = vec!["file:safe.rs".into()]
        });
    }
}

#[test]
fn capped_regression_draws_without_arrivals_withhold_their_filing_lag() {
    isolated(
        "backlog_rework::capped_regression_draws_without_arrivals_withhold_their_filing_lag",
        || {
            let fixture = Fixture::new();
            double_fix_history(&fixture, Duration::days(10));
            backlog_task(&fixture, "Future work", &["file:risky.rs"], &[], &[]);
            // A bound of one generated follow-up cuts every bundle of two.
            let server = fixture.server_with_envs(
                false,
                &[(
                    orbit_core::test_support::BACKLOG_FORECAST_MAX_GENERATED_ENV,
                    "1".as_ref(),
                )],
            );
            let read = json_ok(server.get(&format!("{ENDPOINT}&concurrency=1")));
            let forecast = &read["forecast"];
            assert!(
                forecast["simulation_truncated"].as_u64().unwrap() > 0,
                "{forecast}"
            );
            // Only complete draws may sample filing lag. A cut draw holds
            // about 240 hours of it, which the quantiles must not carry.
            let detection = &forecast["wait_hours"]["regression_detection"];
            for quantile in ["p50", "p90"] {
                assert!(
                    detection[quantile]
                        .as_f64()
                        .is_none_or(|hours| hours == 0.0),
                    "{quantile} carries a cut draw's filing lag: {forecast}"
                );
            }
            // The same cut draws must not reach the critical path, which
            // includes filing lag: its complete draws are about one hour.
            for quantile in ["p50", "p90"] {
                assert!(
                    forecast["critical_path_hours"][quantile]
                        .as_f64()
                        .is_none_or(|hours| hours < 240.0),
                    "{quantile} carries a cut draw's filing lag: {forecast}"
                );
            }
        },
    );
}

#[test]
fn capped_regression_draws_exclude_outside_horizon_followups() {
    isolated(
        "backlog_rework::capped_regression_draws_exclude_outside_horizon_followups",
        || {
            let fixture = Fixture::new();
            // Every bundle holds two follow-ups filed 100 days out, past
            // the 90-day (2160-hour) horizon.
            double_fix_history(&fixture, Duration::days(100));
            backlog_task(&fixture, "Future work", &["file:risky.rs"], &[], &[]);
            // A bound of one generated follow-up cuts every two-fix bundle,
            // alongside complete draws that sample no regression.
            let server = fixture.server_with_envs(
                false,
                &[(
                    orbit_core::test_support::BACKLOG_FORECAST_MAX_GENERATED_ENV,
                    "1".as_ref(),
                )],
            );
            let capped = json_ok(server.get(&format!("{ENDPOINT}&concurrency=1")));
            drop(server);
            let forecast = &capped["forecast"];
            let truncated = forecast["simulation_truncated"].as_u64().unwrap();
            assert!(
                truncated > 0 && truncated < 1000,
                "a subset of draws must be capped: {forecast}"
            );
            // Only complete draws sample the horizon: the capped draws'
            // partial outside-horizon counts must not leak into the mean, so
            // the zero-follow-up complete draws report a measured zero.
            assert_eq!(
                forecast["regression_rework"]["detection_outside_horizon"]
                    .as_f64()
                    .unwrap(),
                0.0,
                "{forecast}"
            );
            if !capped["if_approved"].is_null() {
                assert_eq!(
                    capped["if_approved"]["regression_rework"]["detection_outside_horizon"]
                        .as_f64()
                        .unwrap(),
                    0.0,
                    "{}",
                    capped["if_approved"]
                );
            }

            // The production bound accommodates the full bundle, so the same
            // history's uncapped draws schedule follow-ups past the horizon.
            let server = fixture.server(false);
            let complete = json_ok(server.get(&format!("{ENDPOINT}&concurrency=1")));
            let forecast = &complete["forecast"];
            assert_eq!(
                forecast["simulation_truncated"].as_u64().unwrap(),
                0,
                "{forecast}"
            );
            assert!(
                forecast["regression_rework"]["detection_outside_horizon"]
                    .as_f64()
                    .unwrap()
                    > 0.0,
                "{forecast}"
            );
        },
    );
}

#[test]
fn regression_bundles_keep_multiplicity_and_donor_lock_contention() {
    isolated(
        "backlog_rework::regression_bundles_keep_multiplicity_and_donor_lock_contention",
        || {
            let mut forecasts = Vec::new();
            for conflicting in [false, true] {
                let fixture = Fixture::new();
                measured_history(&fixture, Duration::hours(1), false);
                // Each observed regression required two fixes. They either
                // edit the same surface, or can hold two slots together.
                let fixes: Vec<_> = task::list_task_metadata(fixture.runtime.stored())
                    .unwrap()
                    .into_iter()
                    .filter(|task| {
                        task.relations
                            .iter()
                            .any(|link| link.relation_type == TaskRelationType::RegressionFrom)
                    })
                    .collect();
                assert_eq!(fixes.len(), 5);
                for (index, first) in fixes.iter().enumerate() {
                    let second = completed(&fixture, Utc::now() - Duration::days(1));
                    edit_task(&fixture, &second, |task| {
                        task.relations = first.relations.clone();
                        task.created_at = first.created_at;
                        task.context_files = vec![if conflicting {
                            "file:repair.rs".into()
                        } else {
                            format!("file:second-{index}.rs")
                        }];
                    });
                    if conflicting {
                        edit_task(&fixture, &first.id, |task| {
                            task.context_files = vec!["file:repair.rs".into()]
                        });
                    }
                }
                backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
                let server = fixture.server(false);
                forecasts.push(json_ok(server.get(&format!("{ENDPOINT}&concurrency=4"))));
            }
            let parallel = &forecasts[0]["forecast"];
            let serial = &forecasts[1]["forecast"];
            assert_eq!(parallel["regression_rework"]["followups"]["p90"], 2.0);
            assert_eq!(serial["regression_rework"]["work_hours"]["p90"], 2.0);
            assert!(
                serial["time_to_drain_hours"]["p90"].as_f64().unwrap()
                    > parallel["time_to_drain_hours"]["p90"].as_f64().unwrap()
            );
            assert!(serial["wait_hours"]["lock"]["p90"].as_f64().unwrap() > 0.0);
            assert_eq!(serial["regression_rework"]["generation_limit"], 1);
        },
    );
}

#[test]
fn known_proposed_fix_only_suppresses_rework_in_the_approved_scenario() {
    isolated(
        "backlog_rework::known_proposed_fix_only_suppresses_rework_in_the_approved_scenario",
        || {
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let origin = backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            task::add_task(
                &fixture.runtime,
                orbit_core::app::task::TaskAddParams {
                    title: "Known proposed fix".into(),
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Proposed),
                    context_files: vec!["file:safe.rs".into()],
                    relations: vec![link(&origin)],
                    ..Default::default()
                },
            )
            .unwrap();
            let server = fixture.server(false);
            let response = json_ok(server.get(&format!("{ENDPOINT}&concurrency=1")));
            let base = response["forecast"]["regression_rework"]["expected_followups"]
                .as_f64()
                .unwrap();
            let approved = response["if_approved"]["regression_rework"]["expected_followups"]
                .as_f64()
                .unwrap();
            assert!(
                base > 0.0,
                "unapproved work cannot suppress a simulated fix"
            );
            assert!(
                approved < base,
                "the known initial fix suppresses its copy; that real fix still has its own risk"
            );
            assert_eq!(response["coverage"]["tasks"], 1);
            assert_eq!(response["proposed_coverage"]["tasks"], 1);
        },
    );
}

/// The seeded regression fixes, in id order.
fn fixes(fixture: &Fixture) -> Vec<Task> {
    let mut fixes: Vec<Task> = task::list_task_metadata(fixture.runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| {
            task.relations
                .iter()
                .any(|link| link.relation_type == TaskRelationType::RegressionFrom)
        })
        .collect();
    fixes.sort_by(|left, right| left.id.cmp(&right.id));
    fixes
}

/// Append the durable record a delivery writes when it widens `id`'s
/// selectors over the paths its agent changed.
fn widened(fixture: &Fixture, id: &str, at: DateTime<Utc>, selectors: &[&str]) {
    let widening = ContextFilesWidening {
        run_id: format!("delivery-{id}"),
        step: ContextWideningStep::Implement,
        activity: "agent_implement".into(),
        selectors: selectors
            .iter()
            .map(|selector| (*selector).into())
            .collect(),
    };
    history(fixture)
        .update_task_history(
            id,
            TaskHistoryUpdateParams {
                actor: "fixture".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at,
                    by: "system".into(),
                    event: CONTEXT_FILES_WIDENED_EVENT.into(),
                    note: Some(serde_json::to_string(&widening).unwrap()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: Some(TaskDecision::ContextFilesWidened(widening)),
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
}

/// A measured fix of `origin`, completed a day ago with `context_files`.
fn measured_fix(fixture: &Fixture, origin: &str, context_files: &[&str]) -> String {
    let fix = completed(fixture, Utc::now() - Duration::days(1));
    edit_task(fixture, &fix, |task| {
        task.context_files = context_files.iter().map(|path| (*path).into()).collect();
        task.created_at = Utc::now() - Duration::days(2);
        task.relations = vec![link(origin)];
    });
    fix
}

fn assert_unavailable_with_baseline(scenario: &Value) {
    assert_eq!(
        scenario["regression_rework"]["available"], false,
        "{scenario}"
    );
    assert!(scenario["regression_rework"]["expected_followups"].is_null());
    assert!(scenario["usd"]["p50"].is_null());
    assert!(scenario["time_to_drain_hours"]["p50"].is_null());
    assert!(
        scenario["pre_regression_baseline"]["time_to_drain_hours"]["p50"]
            .as_f64()
            .is_some(),
        "{scenario}"
    );
    assert_eq!(scenario["unavailable"]["regression_history_missing"], true);
}

#[test]
fn legacy_empty_fix_footprint_recovers_from_delivery_history() {
    isolated(
        "backlog_rework::legacy_empty_fix_footprint_recovers_from_delivery_history",
        || {
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let fix = fixes(&fixture).remove(0);
            // A legacy record: the current selectors are empty, but its
            // delivery recorded the paths it changed before completion.
            edit_task(&fixture, &fix.id, |task| task.context_files.clear());
            widened(
                &fixture,
                &fix.id,
                Utc::now() - Duration::days(1) - Duration::minutes(30),
                &["file:fix-legacy.rs"],
            );
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(support["missing_fix_history"], 0, "{support}");
            assert_eq!(support["recovered_footprints"], 1, "{support}");
            assert_eq!(support["history_bundles"], 5);
            assert_eq!(forecast["forecast"]["regression_rework"]["available"], true);
            assert!(forecast["forecast"]["usd"]["p50"].as_f64().is_some());
            assert!(forecast["forecast"]["unavailable"].is_null());
            assert_eq!(forecast["coverage"]["regression_history_missing"], 0);
            // Recovery reads history; it never rewrites the historical task.
            assert!(
                task::get_task(fixture.runtime.stored(), &fix.id)
                    .unwrap()
                    .context_files
                    .is_empty()
            );
        },
    );
}

#[test]
fn unsupported_fix_footprints_do_not_make_the_bundle_cheaper() {
    isolated(
        "backlog_rework::unsupported_fix_footprints_do_not_make_the_bundle_cheaper",
        || {
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let fixes = fixes(&fixture);
            edit_task(&fixture, &fixes[0].id, |task| {
                task.context_files = vec!["module:unresolved".into()]
            });
            // Legacy: empty selectors and no recorded widening or pruning.
            edit_task(&fixture, &fixes[1].id, |task| task.context_files.clear());
            // A completed fix with no measured delivery.
            let origin = fixes[2].relations[0].target.to_string();
            task::add_task(
                &fixture.runtime,
                orbit_core::app::task::TaskAddParams {
                    title: "Unmeasured fix".into(),
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Done),
                    context_files: vec!["file:unmeasured.rs".into()],
                    relations: vec![link(&origin)],
                    ..Default::default()
                },
            )
            .unwrap();
            let id = backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(support["missing_fix_history"], 3, "{support}");
            assert_eq!(
                support["missing_by_reason"],
                json!({"footprint_unrecoverable": 2, "unmeasured_delivery": 1, "origin_completion_missing": 0})
            );
            assert_eq!(support["recovered_footprints"], 0);
            assert_eq!(forecast["coverage"]["regression_history_missing"], 1);
            assert_unavailable_with_baseline(&forecast["forecast"]);
            assert_eq!(
                forecast["forecast"]["unavailable"]["regression_history_gaps"],
                json!({"footprint_unrecoverable": 2, "unmeasured_delivery": 1, "origin_completion_missing": 0})
            );
            assert_eq!(prediction(&forecast, &id)["regression_history_gaps"], 3);
        },
    );
}

#[test]
fn origin_completion_gaps_stay_unsupported_and_non_simulating_links_are_excluded() {
    isolated(
        "backlog_rework::origin_completion_gaps_stay_unsupported_and_non_simulating_links_are_excluded",
        || {
            // A done origin without a durable completion has no detection lag.
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let origin = completed(&fixture, Utc::now() - Duration::days(3));
            forget_completion(&fixture, &origin);
            measured_fix(&fixture, &origin, &["file:lagless.rs"]);
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(
                support["missing_by_reason"]["origin_completion_missing"], 1,
                "{support}"
            );
            assert_eq!(support["missing_fix_history"], 1);
            assert_unavailable_with_baseline(&forecast["forecast"]);
            drop(server);

            // Links to an absent record or a never-completed task are not
            // regressions of completed work, which is all the model draws.
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let rejected = task::add_task(
                &fixture.runtime,
                orbit_core::app::task::TaskAddParams {
                    title: "Never completed".into(),
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Rejected),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            measured_fix(&fixture, &rejected, &["file:abandoned.rs"]);
            measured_fix(&fixture, "ORB-404404", &["file:foreign.rs"]);
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(support["missing_fix_history"], 0, "{support}");
            assert_eq!(
                support["excluded"],
                json!({"origin_absent": 1, "origin_not_completed": 1})
            );
            assert_eq!(support["history_bundles"], 5);
            assert_eq!(forecast["forecast"]["regression_rework"]["available"], true);
            assert!(forecast["forecast"]["usd"]["p50"].as_f64().is_some());
        },
    );
}

#[test]
fn a_gap_outside_the_sampled_pool_leaves_it_supported() {
    isolated(
        "backlog_rework::a_gap_outside_the_sampled_pool_leaves_it_supported",
        || {
            let mut forecasts = Vec::new();
            for gap_crew in ["beta", "alpha"] {
                let fixture = Fixture::new();
                measured_history(&fixture, Duration::hours(1), false);
                for fix in fixes(&fixture) {
                    edit_task(&fixture, &fix.relations[0].target, |task| {
                        task.crew = Some("alpha".into())
                    });
                }
                let origin = completed(&fixture, Utc::now() - Duration::days(3));
                edit_task(&fixture, &origin, |task| task.crew = Some(gap_crew.into()));
                measured_fix(&fixture, &origin, &[]);
                let id = backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
                edit_task(&fixture, &id, |task| task.crew = Some("alpha".into()));
                let server = fixture.server(false);
                let forecast = json_ok(server.get(ENDPOINT));
                let row = prediction(&forecast, &id).clone();
                assert_eq!(row["regression_bundle_basis"], "complexity_crew", "{row}");
                assert_eq!(row["regression_bundle_samples"], 5);
                assert_eq!(
                    forecast["inputs"]["regression_rework"]["missing_by_reason"]["footprint_unrecoverable"],
                    1
                );
                forecasts.push((forecast, row));
            }
            // The gap's origin is in another crew's cell: this pool is whole.
            let (unrelated, row) = &forecasts[0];
            assert_eq!(row["regression_history_gaps"], 0);
            assert_eq!(
                unrelated["forecast"]["regression_rework"]["available"],
                true
            );
            assert!(unrelated["forecast"]["usd"]["p50"].as_f64().is_some());
            assert_eq!(unrelated["coverage"]["regression_history_missing"], 0);
            // In the sampled cell it is missing relevant evidence.
            let (related, row) = &forecasts[1];
            assert_eq!(row["regression_history_gaps"], 1);
            assert_unavailable_with_baseline(&related["forecast"]);
            assert_eq!(related["coverage"]["regression_history_missing"], 1);
        },
    );
}

#[test]
fn stored_forecasts_keep_their_assumptions_after_fix_metadata_changes() {
    isolated(
        "backlog_rework::stored_forecasts_keep_their_assumptions_after_fix_metadata_changes",
        || {
            // An earlier model's fresh snapshot is readable but never served.
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let older = fixture_store::contract::StoredBacklogForecast {
                workspace_id: String::new(),
                forecast_at: Utc::now() - Duration::minutes(100),
                model_version: 13,
                inputs_json: "{}".into(),
                result_json: json!({"snapshot": {"model_version": 13}}).to_string(),
                tasks_json: "[]".into(),
            };
            assert!(
                record_backlog_forecast(fixture.runtime.stored(), older.clone(), Duration::zero())
                    .unwrap()
            );
            let server = fixture.server(false);
            let live = json_ok(server.get(ENDPOINT));
            assert_eq!(live["served_from"], "live");
            assert_eq!(live["model_version"], 28);
            assert_eq!(live["stored"]["recorded"], true);
            let rows = backlog_forecasts(fixture.runtime.stored(), 10).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].result_json, older.result_json, "never rewritten");
            drop(server);

            // The clock's snapshot freezes the fix evidence it saw.
            let fixture = Fixture::new();
            measured_history(&fixture, Duration::hours(1), false);
            let fix = fixes(&fixture).remove(0);
            widened(
                &fixture,
                &fix.id,
                Utc::now() - Duration::days(1) - Duration::minutes(30),
                &["file:fix-0.rs"],
            );
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            forecast_tick(&fixture, Utc::now() - Duration::minutes(5), false);
            let rows = backlog_forecasts(fixture.runtime.stored(), 10).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].model_version, 28);
            let server = fixture.server(false);
            let stored = json_ok(server.get(ENDPOINT));
            assert_eq!(stored["served_from"], "stored");
            assert_eq!(
                stored["inputs"]["regression_rework"]["recovered_footprints"],
                0
            );
            assert_eq!(stored["forecast"]["regression_rework"]["available"], true);

            // Clearing the fix's current selectors changes no stored record.
            edit_task(&fixture, &fix.id, |task| task.context_files.clear());
            let again = json_ok(server.get(ENDPOINT));
            assert_eq!(again["served_from"], "stored");
            assert_eq!(again["generated_at"], stored["generated_at"]);
            assert_eq!(again["inputs"], stored["inputs"]);
            assert_eq!(again["forecast"], stored["forecast"]);
            assert_eq!(
                backlog_forecasts(fixture.runtime.stored(), 10).unwrap(),
                rows
            );

            // A live refresh recovers the footprint from durable history and
            // keeps the hourly write rule.
            let refreshed = json_ok(server.get(&format!("{ENDPOINT}&refresh=1")));
            assert_eq!(refreshed["served_from"], "live");
            assert_eq!(refreshed["model_version"], 28);
            let support = &refreshed["inputs"]["regression_rework"];
            assert_eq!(support["recovered_footprints"], 1, "{support}");
            assert_eq!(support["missing_fix_history"], 0);
            assert_eq!(
                refreshed["forecast"]["regression_rework"]["available"],
                true
            );
            assert_eq!(refreshed["stored"]["recorded"], false);
            assert_eq!(
                backlog_forecasts(fixture.runtime.stored(), 10).unwrap(),
                rows
            );
        },
    );
}

#[test]
fn missing_regression_evidence_is_not_free_work() {
    isolated(
        "backlog_rework::missing_regression_evidence_is_not_free_work",
        || {
            let fixture = Fixture::new();
            completed(&fixture, Utc::now() - Duration::days(1));
            // Its only fix names work that never completed: no legitimate
            // regression history, which is unknown rework, not zero.
            let rejected = task::add_task(
                &fixture.runtime,
                orbit_core::app::task::TaskAddParams {
                    title: "Never completed".into(),
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Rejected),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            measured_fix(&fixture, &rejected, &["file:abandoned.rs"]);
            backlog_task(&fixture, "Unknown risk", &[], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            assert_eq!(forecast["coverage"]["risk_unestimated"], 1);
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(support["history_bundles"], 0, "{support}");
            assert_eq!(support["missing_fix_history"], 0);
            assert_eq!(support["excluded"]["origin_not_completed"], 1);
            assert_eq!(forecast["coverage"]["regression_history_missing"], 1);
            assert_unavailable_with_baseline(&forecast["forecast"]);
            assert_eq!(
                forecast["forecast"]["pre_regression_baseline"]["time_to_drain_hours"]["p50"],
                1.0
            );
            // Missing history leaves filing lag unknown, not a measured zero.
            let unknown = json!({"p50": null, "p90": null});
            let scenario = &forecast["forecast"];
            assert_eq!(
                scenario["wait_hours"]["regression_detection"], unknown,
                "{forecast}"
            );
            let baseline = &scenario["pre_regression_baseline"];
            assert_eq!(
                baseline["wait_hours"]["regression_detection"], unknown,
                "{forecast}"
            );
        },
    );
}

#[test]
fn rework_calibration_waits_for_the_horizon_and_keeps_mature_snapshots() {
    isolated(
        "backlog_rework::rework_calibration_waits_for_the_horizon_and_keeps_mature_snapshots",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let snapshot = now - Duration::days(100);
            let origin = completed(&fixture, snapshot + Duration::days(1));
            let fix = completed(&fixture, snapshot + Duration::days(5));
            edit_task(&fixture, &fix, |task| {
                task.relations = vec![link(&origin)];
                task.created_at = snapshot + Duration::days(4);
            });
            let stored_tasks =
                serde_json::json!([{"id": origin, "complexity": "medium", "forecast": {}}]);
            let predicted = serde_json::json!({"time_to_drain_hours": {"p50": 120, "p90": 120}, "usd": {"p50": 2, "p90": 2}, "regression_rework": {"followups": {"p50": 1, "p90": 1}, "work_hours": {"p50": 1, "p90": 1}, "usd": {"p50": 1, "p90": 1}}});
            let row = |at, version| fixture_store::contract::StoredBacklogForecast {
                workspace_id: String::new(),
                forecast_at: at,
                model_version: version,
                inputs_json: "{}".into(),
                result_json: predicted.to_string(),
                tasks_json: stored_tasks.to_string(),
            };
            assert!(
                record_backlog_forecast(
                    fixture.runtime.stored(),
                    row(snapshot, 9),
                    Duration::zero()
                )
                .unwrap()
            );
            // Push the mature row out of the recent-60 read.
            for hour in 0..65 {
                record_backlog_forecast(
                    fixture.runtime.stored(),
                    row(now - Duration::days(4) + Duration::hours(hour), 1),
                    Duration::zero(),
                )
                .unwrap();
            }
            record_backlog_forecast(
                fixture.runtime.stored(),
                row(now - Duration::hours(1), 9),
                Duration::zero(),
            )
            .unwrap();
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let calibration = &forecast["calibration"];
            assert_eq!(calibration["mature_forecasts"], 1);
            let rows = calibration["forecasts"].as_array().unwrap();
            let mature = rows
                .iter()
                .find(|row| row["model_version"] == 9 && row["provisional"] == false)
                .unwrap();
            assert_eq!(mature["scored_whole"], true);
            assert_eq!(mature["actual"]["usd"], 2.0);
            assert_eq!(mature["actual"]["time_to_drain_hours"], 120.0);
            assert_eq!(mature["actual"]["regression_rework"]["followups"], 1);
            assert_eq!(mature["actual"]["regression_rework"]["usd"], 1.0);
            let young = rows
                .iter()
                .find(|row| row["model_version"] == 9 && row["provisional"] == true)
                .unwrap();
            assert_eq!(young["scored_whole"], false);
            assert!(young["actual"].is_null());
            let version = calibration["by_model_version"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["model_version"] == 9)
                .unwrap();
            assert_eq!(version["regression_rework"]["followups"]["n"], 1);
        },
    );
}

#[test]
fn confirmed_gc_keeps_the_mature_cohorts_that_live_calibration_reads() {
    isolated(
        "backlog_rework::confirmed_gc_keeps_the_mature_cohorts_that_live_calibration_reads",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let snapshot = now - Duration::days(100);
            let origin = completed(&fixture, snapshot + Duration::days(1));
            let fix = completed(&fixture, snapshot + Duration::days(5));
            edit_task(&fixture, &fix, |task| {
                task.relations = vec![link(&origin)];
                task.created_at = snapshot + Duration::days(4);
            });
            let stored_tasks =
                serde_json::json!([{"id": origin, "complexity": "medium", "forecast": {}}]);
            let one = json!({"p50": 1, "p90": 1});
            let predicted = json!({
                "time_to_drain_hours": {"p50": 120, "p90": 120},
                "usd": {"p50": 2, "p90": 2},
                "regression_rework": {"followups": one, "work_hours": one, "usd": one},
            });
            let row = |at, version| fixture_store::contract::StoredBacklogForecast {
                workspace_id: String::new(),
                forecast_at: at,
                model_version: version,
                inputs_json: "{}".into(),
                result_json: predicted.to_string(),
                tasks_json: stored_tasks.to_string(),
            };
            // Oldest first, as a store refuses a row behind a newer one. Mature
            // rows of two models, an expired
            // row of a model calibration never reads, and more than 60
            // younger rows that fill the newest-rows protection.
            for (at, version) in [
                (snapshot - Duration::hours(2), 8),
                (snapshot - Duration::hours(1), 10),
                (snapshot, 9),
            ] {
                assert!(
                    record_backlog_forecast(
                        fixture.runtime.stored(),
                        row(at, version),
                        Duration::zero()
                    )
                    .unwrap()
                );
            }
            for hour in 0..65 {
                record_backlog_forecast(
                    fixture.runtime.stored(),
                    row(now - Duration::days(4) + Duration::hours(hour), 10),
                    Duration::zero(),
                )
                .unwrap();
            }
            let server = fixture.server(false);
            let live = || json_ok(server.get(&format!("{ENDPOINT}&refresh=1")));
            let mature_versions = |forecast: &Value| {
                let mut versions = forecast["calibration"]["forecasts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|row| row["provisional"] == false && row["scored_whole"] == true)
                    .map(|row| row["model_version"].as_u64().unwrap())
                    .collect::<Vec<_>>();
                versions.sort_unstable();
                versions
            };
            let before = live();
            assert_eq!(before["served_from"], "live");
            assert_eq!(mature_versions(&before), [9, 10]);

            let plan = gc::gc_runs(fixture.runtime.stored(), false, Some(30)).unwrap();
            assert_eq!(plan.backlog_forecasts.rows, 1, "only the expired v8 row");
            let applied = gc::gc_runs(fixture.runtime.stored(), true, Some(30)).unwrap();
            assert_eq!(applied.backlog_forecasts.rows_removed, 1);

            let after = live();
            assert_eq!(after["served_from"], "live");
            assert_eq!(after["calibration"]["mature_forecasts"], 2);
            assert_eq!(mature_versions(&after), [9, 10]);
        },
    );
}

/// `count` regressed origins, `count` clean tasks and `count` measured
/// fixes.
fn workspace_pool_history(fixture: &Fixture, count: usize) -> Vec<String> {
    let now = Utc::now();
    (0..count)
        .map(|index| {
            let origin = completed(fixture, now - Duration::days(2) - Duration::hours(1));
            edit_task(fixture, &origin, |task| {
                task.context_files = vec!["file:risky.rs".into()]
            });
            let safe = completed(fixture, now - Duration::days(2));
            edit_task(fixture, &safe, |task| {
                task.context_files = vec!["file:safe.rs".into()]
            });
            measured_fix(fixture, &origin, &[&format!("file:fix-{index}.rs")]);
            origin
        })
        .collect()
}

/// A done fix of `origin` with no invocation of its own.
fn unmeasured_fix(fixture: &Fixture, origin: &str, tags: &[&str], spawned: bool) -> String {
    let mut relations = vec![link(origin)];
    if spawned {
        relations.push(TaskRelation {
            relation_type: TaskRelationType::SpawnedFrom,
            target: origin.into(),
            regression: None,
        });
    }
    task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Unmeasured fix".into(),
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Done),
            context_files: vec!["file:unmeasured.rs".into()],
            tags: tags.iter().map(|tag| (*tag).into()).collect(),
            relations,
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

#[test]
fn a_large_workspace_pool_reports_adjusted_totals_with_its_gaps_bounded() {
    isolated(
        "backlog_rework::a_large_workspace_pool_reports_adjusted_totals_with_its_gaps_bounded",
        || {
            let fixture = Fixture::new();
            let origins = workspace_pool_history(&fixture, 10);
            // Repaired by the origin's landing review in its own worktree:
            // the spend is inside the origin's measured delivery.
            unmeasured_fix(&fixture, &origins[0], &["defect-record"], true);
            // Repaired by hand: real rework with no measured cost.
            unmeasured_fix(&fixture, &origins[1], &[], false);
            // Not a regression of completed work.
            measured_fix(&fixture, "ORB-404404", &["file:foreign.rs"]);
            let id = backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            // No origin shares its crew: it samples the workspace pool.
            edit_task(&fixture, &id, |task| task.crew = Some("alpha".into()));
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            // Measured fixes with a link, the excluded one included; only the
            // ten with a completed origin form bundles.
            assert_eq!(support["history_fixes"], 11, "{support}");
            assert_eq!(support["history_bundles"], 10, "{support}");
            assert_eq!(support["recovered_in_origin_review"], 1, "{support}");
            assert_eq!(support["missing_fix_history"], 1, "{support}");
            assert_eq!(
                support["missing_by_reason"],
                json!({"footprint_unrecoverable": 0, "unmeasured_delivery": 1, "origin_completion_missing": 0})
            );
            assert_eq!(support["excluded"]["origin_absent"], 1, "{support}");
            let row = prediction(&forecast, &id);
            assert_eq!(row["regression_bundle_basis"], "workspace", "{row}");
            assert_eq!(row["regression_history_gaps"], 1);
            let scenario = &forecast["forecast"];
            assert_eq!(
                scenario["regression_rework"]["available"], true,
                "{scenario}"
            );
            assert!(scenario["unavailable"].is_null(), "{scenario}");
            assert!(scenario["time_to_drain_hours"]["p50"].as_f64().is_some());
            assert!(scenario["usd"]["p50"].as_f64().is_some());
            assert_eq!(
                scenario["regression_rework"]["bounded_gap"],
                json!({
                    "tasks": 1,
                    "gaps": 1,
                    "drawn_fixes": 10,
                    "gap_share": 0.091,
                    "max_gap_share": 0.1,
                    "by_reason": {"footprint_unrecoverable": 0, "unmeasured_delivery": 1, "origin_completion_missing": 0},
                })
            );
            assert_eq!(forecast["coverage"]["regression_history_bounded"], 1);
            assert_eq!(forecast["coverage"]["regression_history_missing"], 0);
        },
    );
}

#[test]
fn a_pool_of_only_unmeasured_fixes_stays_withheld() {
    isolated(
        "backlog_rework::a_pool_of_only_unmeasured_fixes_stays_withheld",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            for _ in 0..10 {
                let origin = completed(&fixture, now - Duration::days(2));
                unmeasured_fix(&fixture, &origin, &[], false);
            }
            backlog_task(&fixture, "Origin", &["file:risky.rs"], &[], &[]);
            let server = fixture.server(false);
            let forecast = json_ok(server.get(ENDPOINT));
            let support = &forecast["inputs"]["regression_rework"];
            assert_eq!(support["history_bundles"], 0, "{support}");
            assert_eq!(support["missing_fix_history"], 10, "{support}");
            let scenario = &forecast["forecast"];
            assert_unavailable_with_baseline(scenario);
            assert!(scenario["usd"]["p50"].is_null());
            assert!(scenario["regression_rework"]["bounded_gap"].is_null());
        },
    );
}
