//! The pilots scorecard (`/api/agents/pilots/*`) through the runtime API and
//! the HTTP API, over fixture tasks with task-pilot receipts, landed commits,
//! reservations, lock denials and priced implementation runs.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::agent::{AgentQuery, AgentRole, agent_detail, agent_scorecard};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::fixture_store::InvocationInsertParams;
use orbit_types::task::TaskComplexity;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::InvocationTrace;
use serde_json::{Value, json};
use std::time::Duration as StdDuration;

use super::agents::implementation_run;
use super::codebase::{
    TaskEventFixture, add, add_with_status, append_event, append_row, init_repo, land,
    pilot_receipt, pilot_receipt_with, pilot_run, reserve, reserve_request, seed_pilot_run,
};
use super::support::{Fixture, isolated, json_ok};

const WS: &str = "workspace=ws_http_fixture";

/// A done, assessed task: `complexity`, a pilot receipt from `run` naming
/// `after`, an implementation run priced at `cost`, and `files` landed.
struct CalibrationFixture<'a> {
    title: &'a str,
    complexity: TaskComplexity,
    run: &'a str,
    files: &'a [&'a str],
    cost: Option<f64>,
    now: DateTime<Utc>,
}

fn row<'a>(card: &'a Value, crew: &str, model: &str) -> &'a Value {
    card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["model"] == model
                && (row["crew"] == crew
                    || row["crews"]
                        .as_array()
                        .is_some_and(|crews| crews.iter().any(|name| name == crew)))
        })
        .unwrap_or_else(|| panic!("a {crew} / {model} row: {card}"))
}

fn stat(row: &Value, key: &str) -> Value {
    row["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {row}"))["value"]
        .clone()
}

fn term<'a>(detail: &'a Value, key: &str) -> &'a Value {
    detail["terms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|term| term["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {detail}"))
}

fn scorecard(fixture: &Fixture, window: &str) -> Value {
    let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
    let query = AgentQuery::parse(Some(window), Some(1)).unwrap();
    agent_scorecard(&facts, AgentRole::Pilots, &query, StdDuration::ZERO)
}

/// A refused lock request of `task` on `file` at `at`, held by a task or a
/// reservation, as the retained denial row the scan reads.
fn denial(
    fixture: &Fixture,
    id: &str,
    task: &str,
    file: &str,
    held_by: (&str, &str),
    at: DateTime<Utc>,
) {
    let arguments = json!({
        "task_ids": [task],
        "files": [format!("file:{file}")],
        "conflicts": [{"file": format!("file:{file}"), "held_by": held_by.0, "held_by_id": held_by.1}],
        "owner_run_id": null,
    });
    let row = [id.to_string(), at.to_rfc3339(), arguments.to_string()];
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "INSERT INTO task_lock_denials(execution_id, workspace_id, timestamp,
                       job_run_id, arguments_json)
                     VALUES (?1, 'ws_http_fixture', ?2, NULL, ?3)",
                    row,
                )
                .map_err(|error| OrbitError::Store(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}

/// A pilot's task crew is not the pilot: use the frozen activity draw and
/// invocation, including legacy and missing evidence, at the HTTP boundary.
#[test]
fn pilots_attribute_assessments_to_recorded_activity() {
    isolated(
        "agents_pilots::pilots_attribute_assessments_to_recorded_activity",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            let purpose = "workflow.purpose_crews.task_pilot";
            let legacy = "workflow.low_complexity_crews";
            for (index, key, crew, model) in [
                (0, Some(purpose), "haiku", Some("actual-pilot-model")),
                (1, Some(legacy), "luna", Some("legacy-pilot-model")),
                (2, Some(purpose), "haiku", None),
                (3, None, "ignored", Some("unattributed-pilot-model")),
                (4, Some(purpose), "haiku", Some("actual-pilot-model")),
                (5, Some(purpose), "luna", Some("repair-only-model")),
                (6, Some(purpose), "uninvoked", None),
            ] {
                let run_id = format!("jrun-pilot-attribution-{index}");
                if index < 5 {
                    seed_pilot_run(
                        &fixture,
                        &run_id,
                        "sol",
                        "task-model",
                        now - Duration::minutes(2),
                        now,
                    );
                } else {
                    pilot_run(
                        &fixture,
                        &run_id,
                        "sol",
                        "task-model",
                        now - Duration::minutes(2),
                        now,
                    );
                }
                let mut state =
                    orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run_id)
                        .unwrap()
                        .unwrap();
                state.activity_crew_draws.clear();
                if let Some(key) = key {
                    state.activity_crew_draws.insert(
                        key.into(),
                        orbit_types::workflow::ActivityCrewDraw {
                            crew: crew.into(),
                            source: key.into(),
                            eligible_pool: Vec::new(),
                            auto_effort: None,
                        },
                    );
                }
                if index == 4 {
                    // The purpose draw wins when both keys survived a migration.
                    state.activity_crew_draws.insert(
                        legacy.into(),
                        orbit_types::workflow::ActivityCrewDraw {
                            crew: "wrong-legacy-crew".into(),
                            source: legacy.into(),
                            eligible_pool: Vec::new(),
                            auto_effort: None,
                        },
                    );
                }
                orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run_id, &state)
                    .unwrap();
                let task = add_with_status(
                    &fixture,
                    &format!("piloted {index}"),
                    &[],
                    vec![],
                    TaskStatus::Done,
                );
                // The latest task-pilot invocation, even with no model, wins over
                // older evidence. Other activities on the run must not supply it.
                for (activity, model) in [
                    (if index == 5 { "repair_pilot" } else { "pilot" }, model),
                    ("prepare_task_pilot", Some("wrong-activity-model")),
                ]
                .into_iter()
                .filter(|_| index != 6)
                {
                    fixture
                        .runtime
                        .stored()
                        .insert_invocation_trace_record(&InvocationInsertParams {
                            agent_execution_id: None,
                            job_run_id: run_id.clone(),
                            account: None,
                            activity_id: activity.into(),
                            agent: "fixture".into(),
                            provider: None,
                            model: model.map(str::to_string),
                            task_ids: vec![task.clone()],
                            trace: Default::default(),
                        })
                        .unwrap();
                }
                pilot_receipt(
                    &fixture,
                    &task,
                    now,
                    Some(&run_id),
                    &[],
                    &["file:src/pilot.rs"],
                );
                land(&fixture, &repo, &task, &["src/pilot.rs"], now);
            }
            // Two overlapping runs: only structured apply entries identify which
            // run wrote each legacy receipt. One run also repaired an assessment
            // with a different model, so matching the producing step matters.
            let mut overlap_operations = Vec::new();
            for (index, crew, minutes, cost) in
                [(0, "overlap-a", 10, 2.0), (1, "overlap-b", 20, 6.0)]
            {
                let run = format!("jrun-overlap-{index}");
                pilot_run(
                    &fixture,
                    &run,
                    crew,
                    "task-model",
                    now - Duration::minutes(60),
                    now - Duration::minutes(60 - minutes),
                );
                for (activity, model, effort, duration_ms) in [
                    (
                        "pilot",
                        "initial-model",
                        orbit_types::identity::ReasoningEffort::High,
                        10_000,
                    ),
                    (
                        "repair_pilot",
                        "repair-model",
                        orbit_types::identity::ReasoningEffort::Medium,
                        60_000,
                    ),
                ] {
                    if index == 0 && activity == "repair_pilot" {
                        continue;
                    }
                    fixture
                        .runtime
                        .stored()
                        .insert_invocation_trace_record(&InvocationInsertParams {
                            // Each round ran at its own effort; the repair
                            // round ran longest, so a run-wide longest
                            // pick would label the initial model medium.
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
                                            activity,
                                            "fixture",
                                            Some(model),
                                            &orbit_types::telemetry::AgentExecutionIdentity {
                                                crew: Some(crew.into()),
                                                reasoning_effort: Some(effort),
                                            },
                                        )
                                    })
                                    .unwrap(),
                            ),
                            job_run_id: run.clone(),
                            account: None,
                            activity_id: activity.into(),
                            agent: "fixture".into(),
                            provider: None,
                            model: Some(model.into()),
                            task_ids: vec![],
                            trace: InvocationTrace {
                                duration_ms,
                                provider_cost_usd: Some(cost),
                                ..Default::default()
                            },
                        })
                        .unwrap();
                }
                let mut state =
                    orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run)
                        .unwrap()
                        .unwrap();
                for (step, linked) in [
                    ("apply", false),
                    ("apply_repairs", false),
                    ("apply_repairs", true),
                ] {
                    if index == 0 && step == "apply_repairs" {
                        continue;
                    }
                    let task = add_with_status(
                        &fixture,
                        &format!("{crew} {step} {linked}"),
                        &[],
                        vec![],
                        TaskStatus::Done,
                    );
                    pilot_receipt(
                        &fixture,
                        &task,
                        now - Duration::minutes(55),
                        linked.then_some(run.as_str()),
                        &[],
                        &["file:src/overlap.rs"],
                    );
                    let operation = task::get_task_comments(fixture.runtime.stored(), &task)
                        .unwrap()
                        .last()
                        .unwrap()
                        .receipt()
                        .unwrap()
                        .operation_id
                        .to_string();
                    overlap_operations.push((run.clone(), operation.clone()));
                    if state.pipeline.get(step).is_none() {
                        state.pipeline[step] = json!({"tasks": []});
                    }
                    state.pipeline[step]["tasks"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"operation_id": operation}));
                    // A substring in unrelated output must never select this run.
                    state.step_outputs.insert(
                        99,
                        json!({"diagnostic": format!("prefix-{operation}-suffix")}),
                    );
                    land(&fixture, &repo, &task, &["src/overlap.rs"], now);
                }
                orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run, &state)
                    .unwrap();
            }
            // Another run may mention the operation as part of a longer field.
            // Only exact structured operation ids can break the overlap tie.
            for run in ["jrun-overlap-0", "jrun-overlap-1"] {
                let mut state = orbit_core::app::run::read_run_state(fixture.runtime.stored(), run)
                    .unwrap()
                    .unwrap();
                for (_, operation) in overlap_operations.iter().filter(|(owner, _)| owner != run) {
                    state.pipeline["apply"]["tasks"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"operation_id": format!("prefix-{operation}-suffix")}));
                }
                orbit_core::app::run::write_run_state(fixture.runtime.stored(), run, &state)
                    .unwrap();
            }
            let server = fixture.server(false);
            let card = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=7d&min_support=1"
            )));
            let observed: Vec<_> = card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["crew"].as_str().unwrap(),
                        row["model"].as_str().unwrap(),
                        row["units"].as_u64().unwrap(),
                    )
                })
                .collect();
            let expected = [
                ("haiku", "actual-pilot-model", 2),
                // Both overlap runs' initial assessments share the one
                // initial-model row; the crews are its secondary detail.
                ("overlap-a", "initial-model", 2),
                ("overlap-b", "repair-model", 2),
            ];
            let missing: Vec<_> = expected
                .iter()
                .filter(|expected| !observed.contains(expected))
                .collect();
            assert!(
                missing.is_empty(),
                "recorded model and overlapping legacy attribution failures: {missing:?}; observed {observed:?}"
            );
            for (crew, model, units, cost, seconds) in [
                // The merged initial-model row: both runs' costs (2 + 12)
                // over its two units, median of 600s and 1200s runs.
                ("overlap-a", "initial-model", 2, 7.0, 900),
                ("overlap-b", "repair-model", 2, 6.0, 1200),
            ] {
                let attributed = row(&card, crew, model);
                assert_eq!(attributed["units"], units);
                // Each round keeps its own recorded effort: the initial
                // pilot ran high, the (longer) repair pilot medium.
                assert_eq!(
                    attributed["label"],
                    format!(
                        "{model} @ {}",
                        if model == "initial-model" {
                            "high"
                        } else {
                            "medium"
                        }
                    )
                );
                assert_eq!(attributed["runs_without_model"], 0);
                assert_eq!(stat(attributed, "cost_per_assessment"), cost);
                assert_eq!(stat(attributed, "median_run_seconds"), seconds);
            }
            assert_eq!(
                row(&card, "haiku", "actual-pilot-model")["units"],
                2,
                "pilot assessments follow the drawn crew, never the piloted task's crew: {card}"
            );
            assert_eq!(row(&card, "luna", "legacy-pilot-model")["units"], 1);
            assert_eq!(
                row(&card, "haiku", "model unknown")["units"],
                2,
                "the haiku and uninvoked model-unknown assessments share one row"
            );
            assert_eq!(
                row(&card, "haiku", "model unknown")["runs_without_model"],
                2
            );
            assert_eq!(
                row(&card, "luna", "repair-only-model")["runs_without_model"],
                0
            );
            assert_eq!(
                row(&card, "uninvoked", "model unknown")["crews"],
                json!(["haiku", "uninvoked"])
            );
            assert_eq!(
                row(&card, "crew unknown", "unattributed-pilot-model")["units"],
                1
            );
            assert_eq!(
                card["rows"].as_array().unwrap().len(),
                7,
                "no task-crew or other-activity rows: {card}"
            );
        },
    );
}

/// Each pilot crew and model is graded against the landed diffs of the tasks
/// it assessed, with the recall, precision and F1 the Codebase ranking gave
/// the same fixture: dir and wildcard selectors cover the files beneath
/// them, a mirrored skill and a CLI golden count through their sources, the
/// filer's selectors are the baseline, a receipt from before the run link is
/// matched to the one pilot run active then, a receipt whose run is gone is
/// `crew unknown`, and no-diff, bulk, unassessed and out-of-window tasks are
/// left out.
#[test]
fn pilots_grade_each_crew_against_landed_diffs() {
    isolated(
        "agents_pilots::pilots_grade_each_crew_against_landed_diffs",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            seed_pilot_run(
                &fixture,
                "jrun-pilot-luna",
                "luna",
                "luna-model",
                now - Duration::minutes(60),
                now - Duration::minutes(50),
            );
            seed_pilot_run(
                &fixture,
                "jrun-pilot-haiku",
                "haiku",
                "claude-haiku-5-5",
                now - Duration::minutes(120),
                now - Duration::minutes(110),
            );
            let piloted = |title: &str,
                           files: &[&str],
                           run: Option<&str>,
                           before: &[&str],
                           after: &[&str],
                           receipt_at: DateTime<Utc>,
                           landed_at: DateTime<Utc>| {
                let task = add_with_status(&fixture, title, &[], vec![], TaskStatus::Done);
                pilot_receipt(&fixture, &task, receipt_at, run, before, after);
                land(&fixture, &repo, &task, files, landed_at);
                task
            };
            let luna = Some("jrun-pilot-luna");
            let haiku = Some("jrun-pilot-haiku");
            let at = now - Duration::minutes(55);
            // luna: every landed file covered; one of five selectors unused.
            piloted(
                "web and skills",
                &[
                    "src/web/app.js",
                    "src/web/style.css",
                    "crates/orbit-core/assets/skills/orbit/SKILL.md",
                    "plugin/skills/orbit/SKILL.md",
                ],
                luna,
                &["file:src/web/app.js"],
                &[
                    "dir:src/web",
                    "file:crates/orbit-core/assets/skills/orbit/SKILL.md",
                    "file:docs/unused.md",
                ],
                at,
                now,
            );
            piloted(
                "cli and goldens",
                &[
                    "src/lib.rs",
                    "src/main.rs",
                    "crates/orbit-cli/src/command/codebase.rs",
                    "crates/orbit-cli/tests/help_goldens/codebase/root.txt",
                ],
                luna,
                &[],
                &[
                    "file:src/*.rs",
                    "file:crates/orbit-cli/src/command/codebase.rs",
                ],
                at,
                now,
            );
            // haiku: half its prediction right where the filer was exact, then
            // a whole directory where the filer named the wrong file.
            let missed = piloted(
                "half right",
                &["src/x.rs", "src/y.rs"],
                haiku,
                &["file:src/x.rs", "file:src/y.rs"],
                &["file:src/x.rs", "file:src/z.rs"],
                now - Duration::minutes(115),
                now,
            );
            piloted(
                "legacy receipt",
                &["docs/guide.md"],
                None,
                &["file:docs/other.md"],
                &["dir:docs"],
                now - Duration::minutes(115),
                now,
            );
            piloted(
                "deleted run",
                &["src/d.rs"],
                Some("jrun-deleted"),
                &[],
                &["file:src/d.rs"],
                at,
                now,
            );
            // Left out: no-diff, bulk, unassessed; too old for 30 days.
            let no_diff = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "no diff".into(),
                    description: "pilot scorecard fixture".into(),
                    tags: vec!["no-diff-expected".into()],
                    status: Some(TaskStatus::Done),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string();
            pilot_receipt(&fixture, &no_diff, at, luna, &[], &["file:src/n.rs"]);
            land(&fixture, &repo, &no_diff, &["src/n.rs"], now);
            let bulk: Vec<String> = (0..13).map(|n| format!("bulk/{n}.rs")).collect();
            piloted(
                "bulk",
                &bulk.iter().map(String::as_str).collect::<Vec<_>>(),
                luna,
                &[],
                &["dir:bulk"],
                at,
                now,
            );
            let unassessed = add_with_status(&fixture, "unassessed", &[], vec![], TaskStatus::Done);
            land(&fixture, &repo, &unassessed, &["src/u.rs"], now);
            piloted(
                "old",
                &["src/old.rs"],
                luna,
                &[],
                &["file:src/other.rs"],
                now - Duration::days(40),
                now - Duration::days(40),
            );

            let card = scorecard(&fixture, "30d");
            assert_eq!(card["status"], "ok", "{card}");
            let units: Vec<(&str, &str, u64)> = card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["crew"].as_str().unwrap(),
                        row["model"].as_str().unwrap(),
                        row["units"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(units.len(), 3, "{units:?}");
            for expected in [
                ("luna", "luna-model", 2),
                ("haiku", "claude-haiku-5-5", 2),
                ("crew unknown", "model unknown", 1),
            ] {
                assert!(units.contains(&expected), "{expected:?} in {units:?}");
            }

            let luna_row = row(&card, "luna", "luna-model");
            assert_eq!(
                stat(luna_row, "recall_percent"),
                100,
                "dir, wildcard, mirrored and golden files are covered: {luna_row}"
            );
            assert_eq!(stat(luna_row, "precision_percent"), 80, "4 of 5 selectors");
            assert_eq!(stat(luna_row, "f1_percent"), 88.89);
            assert_eq!(stat(luna_row, "filer_f1_percent"), 22.22);
            assert_eq!(stat(luna_row, "missed_files"), 0);
            assert_eq!(stat(luna_row, "unused_selectors"), 1);
            assert_eq!(
                luna_row["counts"]["f1_lift"], 1.4,
                "per-task lifts of 0.4 and 1.0"
            );

            let haiku_row = row(&card, "haiku", "claude-haiku-5-5");
            assert_eq!(stat(haiku_row, "recall_percent"), 66.67);
            assert_eq!(stat(haiku_row, "precision_percent"), 66.67);
            assert_eq!(stat(haiku_row, "filer_f1_percent"), 66.67);
            assert_eq!(
                haiku_row["counts"]["f1_lift"], 0.5,
                "a 0.5 loss on one task and a full gain on the legacy receipt"
            );
            assert!(
                as_f64(&luna_row["score"]) > as_f64(&haiku_row["score"]),
                "the larger lift ranks higher"
            );

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let query = AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let detail = agent_detail(
                &facts,
                AgentRole::Pilots,
                &query,
                "haiku",
                Some("claude-haiku-5-5"),
                StdDuration::ZERO,
            )
            .unwrap();
            let lifted = &term(&detail, "f1_lift")["tasks"];
            let half_right = lifted
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["task_id"] == missed)
                .unwrap_or_else(|| panic!("the half-right task: {lifted}"));
            assert_eq!(half_right["count"], -0.5);
            let occurrence = half_right["occurrences"][0]["detail"].as_str().unwrap();
            assert!(
                occurrence.contains("src/y.rs") && occurrence.contains("src/z.rs"),
                "the detail names the missed file and the unused selector: {occurrence}"
            );

            let wide = scorecard(&fixture, "90d");
            assert_eq!(
                row(&wide, "luna", "luna-model")["units"],
                3,
                "the 40-day-old assessment counts only in a window that reaches it"
            );

            let server = fixture.server(false);
            let http = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(http["status"], "ok", "{http}");
            assert_eq!(http["rows"], card["rows"]);
        },
    );
}

fn calibrated(fixture: &Fixture, repo: &std::path::Path, sample: CalibrationFixture<'_>) -> String {
    let cost = sample.cost;
    let (id, implementation) = assessed(fixture, repo, sample);
    run_invocation(
        fixture,
        (&implementation, &id),
        "implement_one",
        "implement-model",
        cost,
    );
    id
}

/// [`calibrated`]'s task and implementation run, with no invocation
/// recorded: the task id and the implementation run id.
fn assessed(
    fixture: &Fixture,
    repo: &std::path::Path,
    sample: CalibrationFixture<'_>,
) -> (String, String) {
    let CalibrationFixture {
        title,
        complexity,
        run,
        files,
        cost: _,
        now,
    } = sample;
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "pilot scorecard fixture".into(),
            complexity,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let selectors: Vec<String> = files.iter().map(|file| format!("file:{file}")).collect();
    let selectors: Vec<&str> = selectors.iter().map(String::as_str).collect();
    pilot_receipt(
        fixture,
        &id,
        now - Duration::hours(4),
        Some(run),
        &[],
        &selectors,
    );
    let implementation = format!("jrun-implement-{title}");
    let start = now - Duration::hours(3);
    implementation_run(
        fixture,
        &implementation,
        &id,
        "crew",
        Some("implement-model"),
        start,
        now - Duration::hours(2),
    );
    append_event(
        fixture,
        &id,
        start,
        "started",
        None,
        Some(TaskStatus::InProgress),
    );
    land(fixture, repo, &id, files, now - Duration::hours(1));
    (id, implementation)
}

/// One invocation of `activity` by `model` in a job run for a task.
fn run_invocation(
    fixture: &Fixture,
    (run, task): (&str, &str),
    activity: &str,
    model: &str,
    cost: Option<f64>,
) {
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
            task_ids: vec![task.into()],
            trace: InvocationTrace {
                provider_cost_usd: cost,
                ..Default::default()
            },
        })
        .unwrap();
}

/// A lock wait on a path the holder reserved only through a pilot selector
/// that covered none of its landed files is shown only as a diagnostic;
/// a wait on a path a useful selector reserved is not. An uncovered landed
/// file the task's own lock request was refused on is a costly miss, one
/// nothing contested is not. The observed tier cuts the cost ranking in the
/// assessed proportions, and calibration counts the matrix diagonal.
#[test]
fn pilots_report_waits_without_scoring_them_and_grade_misses_and_tiers() {
    isolated(
        "agents_pilots::pilots_report_waits_without_scoring_them_and_grade_misses_and_tiers",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            for (run, crew) in [("jrun-pilot-a", "pilot-a"), ("jrun-pilot-b", "pilot-b")] {
                seed_pilot_run(
                    &fixture,
                    run,
                    crew,
                    &format!("model-{}", &crew[6..]),
                    now - Duration::hours(9),
                    now - Duration::hours(8),
                );
            }

            // The holder reserves both pilot selectors, then lands a diff
            // that only one of them covers, plus two files neither covers.
            let holder = add_with_status(&fixture, "holder", &[], vec![], TaskStatus::Done);
            pilot_receipt(
                &fixture,
                &holder,
                now - Duration::hours(7),
                Some("jrun-pilot-a"),
                &[],
                &["file:src/held.rs", "file:src/core.rs"],
            );
            reserve(
                &fixture,
                "res-holder",
                &holder,
                &["src/held.rs", "src/core.rs"],
                now - Duration::hours(6),
            );
            let wasted = add(&fixture, "waits on the unused selector", &[], vec![]);
            let useful = add(&fixture, "waits on the useful selector", &[], vec![]);
            for waiter in [&wasted, &useful] {
                append_event(
                    &fixture,
                    waiter,
                    now - Duration::hours(6),
                    "approved",
                    None,
                    Some(TaskStatus::Backlog),
                );
            }
            denial(
                &fixture,
                "denial-useful",
                &useful,
                "src/core.rs",
                ("task", &holder),
                now - Duration::hours(5),
            );
            reserve(
                &fixture,
                "res-useful",
                &useful,
                &["src/core.rs"],
                now - Duration::hours(4),
            );
            denial(
                &fixture,
                "denial-holder",
                &holder,
                "src/missed.rs",
                ("task", &useful),
                now - Duration::minutes(330),
            );
            land(
                &fixture,
                &repo,
                &holder,
                &["src/core.rs", "src/missed.rs", "src/quiet.rs"],
                now - Duration::hours(1),
            );

            // Two low and two hard tasks: pilot-a ordered its two right,
            // pilot-b swapped its pair.
            let low = TaskComplexity::Low;
            let hard = TaskComplexity::Hard;
            calibrated(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "t1",
                    complexity: low,
                    run: "jrun-pilot-a",
                    files: &["src/t1.rs"],
                    cost: Some(1.0),
                    now,
                },
            );
            calibrated(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "t2",
                    complexity: low,
                    run: "jrun-pilot-b",
                    files: &["src/t2.rs"],
                    cost: Some(5.0),
                    now,
                },
            );
            calibrated(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "t3",
                    complexity: hard,
                    run: "jrun-pilot-b",
                    files: &["src/t3.rs"],
                    cost: Some(3.0),
                    now,
                },
            );
            calibrated(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "t4",
                    complexity: hard,
                    run: "jrun-pilot-a",
                    files: &["src/t4.rs"],
                    cost: Some(10.0),
                    now,
                },
            );

            // Hold all score inputs fixed while the wasted-path diagnostic changes.
            let before = scorecard(&fixture, "30d");
            for (minutes, status) in [
                (240, TaskStatus::Review),
                (238, TaskStatus::Done),
                (180, TaskStatus::Backlog),
            ] {
                append_event(
                    &fixture,
                    &wasted,
                    now - Duration::minutes(minutes),
                    "updated",
                    None,
                    Some(status),
                );
            }
            let closed = add_with_status(&fixture, "closed waiter", &[], vec![], TaskStatus::Done);
            for (minutes, status) in [
                (300, TaskStatus::Backlog),
                (250, TaskStatus::Review),
                (245, TaskStatus::Done),
            ] {
                append_event(
                    &fixture,
                    &closed,
                    now - Duration::minutes(minutes),
                    "updated",
                    None,
                    Some(status),
                );
            }
            denial(
                &fixture,
                "stale-after-done",
                &closed,
                "src/held.rs",
                ("task", &holder),
                now - Duration::minutes(244),
            );
            // One hour before leaving backlog, one hour after re-entry.
            // Neither the retry nor the post-close refusal starts a new wait.
            for (id, minutes) in [("retry", 270), ("after-close", 237), ("reopened", 180)] {
                denial(
                    &fixture,
                    id,
                    &wasted,
                    "src/held.rs",
                    ("reservation", "res-holder"),
                    now - Duration::minutes(minutes),
                );
            }
            denial(
                &fixture,
                "denial-wasted",
                &wasted,
                "src/held.rs",
                ("reservation", "res-holder"),
                now - Duration::hours(5),
            );
            reserve_request(
                &fixture,
                "res-wasted",
                &[&wasted],
                None,
                &["src/held.rs"],
                now - Duration::hours(2),
            );
            let card = scorecard(&fixture, "30d");
            assert_eq!(card["status"], "ok", "{card}");
            let a = row(&card, "pilot-a", "model-a");
            let b = row(&card, "pilot-b", "model-b");
            assert_eq!((&a["units"], &b["units"]), (&json!(3), &json!(2)));
            assert_eq!(
                stat(a, "lock_wait_hours"),
                2,
                "the two-hour wait on the unused selector, not the hour on the useful one"
            );
            assert_eq!(
                a["counts"]["costly_misses"], 1,
                "src/missed.rs was contested; src/quiet.rs was not"
            );
            assert_eq!(stat(b, "lock_wait_hours"), 0);
            assert_eq!(
                stat(row(&before, "pilot-a", "model-a"), "lock_wait_hours"),
                0
            );
            assert_eq!(card["fleet_average"], before["fleet_average"]);
            for (old, new) in before["rows"]
                .as_array()
                .unwrap()
                .iter()
                .zip(card["rows"].as_array().unwrap())
            {
                for key in ["model", "raw", "score", "interval", "counts", "per_100"] {
                    assert_eq!(old[key], new[key], "{key}");
                }
                assert!(new["counts"].get("lock_wait_hours").is_none());
                assert!(new["per_100"].get("lock_wait_hours").is_none());
            }
            assert_eq!(b["counts"]["costly_misses"], 0);

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let query = AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let detail = agent_detail(
                &facts,
                AgentRole::Pilots,
                &query,
                "pilot-a",
                Some("model-a"),
                StdDuration::ZERO,
            )
            .unwrap();
            for payload in [&card, &detail] {
                let terms = payload["terms"].as_array().unwrap();
                assert_eq!(terms.len(), 6);
                assert!(terms.iter().all(|term| term["key"] != "lock_wait_hours"));
            }
            let costly = &term(&detail, "costly_misses")["tasks"];
            assert_eq!(costly[0]["task_id"], holder, "{costly}");

            assert_eq!(a["counts"]["tier_calibration"], 2);
            assert_eq!(b["counts"]["tier_calibration"], 0);
            let matrix_a = stat(a, "tier_matrix");
            let matrix_b = stat(b, "tier_matrix");
            assert_eq!(matrix_a["tiers"], json!(["low", "hard"]), "{matrix_a}");
            assert_eq!(
                matrix_a["rows"],
                json!([
                    {"assessed": "low", "observed": [1, 0]},
                    {"assessed": "hard", "observed": [0, 1]},
                ])
            );
            assert_eq!(
                (
                    &matrix_a["placed"],
                    &matrix_a["not_placed"],
                    &matrix_a["on_tier"]
                ),
                (&json!(2), &json!(1), &json!(2)),
                "the holder has no assessed tier: {matrix_a}"
            );
            assert_eq!(
                matrix_b["rows"],
                json!([
                    {"assessed": "low", "observed": [0, 1]},
                    {"assessed": "hard", "observed": [1, 0]},
                ])
            );
            assert_eq!(
                (&matrix_b["too_easy"], &matrix_b["too_hard"]),
                (&json!(1), &json!(1)),
                "{matrix_b}"
            );
            // The observed tiers keep the assessed proportions.
            let mut assessed = [0u64; 2];
            let mut observed = [0u64; 2];
            for matrix in [&matrix_a, &matrix_b] {
                for (tier, row) in matrix["rows"].as_array().unwrap().iter().enumerate() {
                    for (column, count) in row["observed"].as_array().unwrap().iter().enumerate() {
                        let count = count.as_u64().unwrap();
                        assessed[tier] += count;
                        observed[column] += count;
                    }
                }
            }
            assert_eq!(assessed, observed);

            let server = fixture.server(false);
            let strip = json_ok(server.get(&format!("/api/agents/attribution?{WS}&window=30d")));
            assert_eq!(strip["owners"]["pilots"], 1, "{strip}");
            assert_eq!(
                strip["charged"]["pilots"],
                json!([{
                    "crew": "pilot-a",
                    "crews": ["pilot-a"],
                    "model": "model-a",
                    "reasoning_effort": "unknown",
                    "effort_label": "effort unknown",
                    "label": "model-a @ effort unknown",
                    "problems": 1
                }]),
                "{strip}"
            );
        },
    );
}

/// Missing implementation prices must not count as wrong tier assessments,
/// and assessed-task support must not hide missing placement support.
#[test]
fn pilots_calibrate_only_placed_tasks() {
    isolated("agents_pilots::pilots_calibrate_only_placed_tasks", || {
        let fixture = Fixture::new();
        let repo = init_repo(&fixture);
        let now = Utc::now();
        for crew in ["mixed", "peer", "unpriced", "full"] {
            seed_pilot_run(
                &fixture,
                &format!("jrun-pilot-{crew}"),
                crew,
                &format!("{crew}-pilot-model"),
                now - Duration::hours(9),
                now - Duration::hours(8),
            );
        }
        // The peer's hard task falls between the mixed pilot's two low
        // tasks by cost, leaving just one of that pilot's placements on tier.
        for (title, crew, tier, cost) in [
            ("cheap", "mixed", TaskComplexity::Low, Some(1.0)),
            ("expensive", "mixed", TaskComplexity::Low, Some(5.0)),
            ("middle", "peer", TaskComplexity::Hard, Some(3.0)),
            ("fully-priced", "full", TaskComplexity::Low, Some(0.5)),
            ("missing", "mixed", TaskComplexity::Hard, None),
            ("missing-a", "unpriced", TaskComplexity::Low, None),
            ("missing-b", "unpriced", TaskComplexity::Low, None),
            ("missing-c", "unpriced", TaskComplexity::Low, None),
        ] {
            calibrated(
                &fixture,
                &repo,
                CalibrationFixture {
                    title,
                    complexity: tier,
                    run: &format!("jrun-pilot-{crew}"),
                    files: &[&format!("src/{title}.rs")],
                    cost,
                    now,
                },
            );
        }
        let server = fixture.server(false);
        let card = json_ok(server.get(&format!(
            "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
        )));
        let mixed = row(&card, "mixed", "mixed-pilot-model");
        assert_eq!(mixed["units"], 3);
        assert_eq!(mixed["counts"]["tier_calibration"], 1);
        assert_eq!(mixed["per_100"]["tier_calibration"], 50);
        assert_eq!(mixed["term_units"]["tier_calibration"], 2);
        assert_eq!(stat(mixed, "tier_matrix")["not_placed"], 1);
        assert_eq!(mixed["per_100"]["f1_lift"], 100);
        assert_eq!(mixed["raw"], 112.5);
        let full = row(&card, "full", "full-pilot-model");
        assert_eq!(full["units"], 1);
        assert_eq!(full["term_units"]["tier_calibration"], 1);
        assert_eq!(full["per_100"]["tier_calibration"], 100);
        assert_eq!(full["raw"], 125, "full coverage retains its score");
        let calibration = card["terms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|term| term["key"] == "tier_calibration")
            .unwrap();
        assert_eq!(calibration["unit"], "placed tasks");
        let detail = json_ok(server.get(&format!(
            "/api/agents/pilots/detail?{WS}&window=30d&min_support=1&crew=mixed&model=mixed-pilot-model"
        )));
        assert_eq!(term(&detail, "tier_calibration")["units"], 2);
        assert_eq!(term(&detail, "tier_calibration")["contribution"], 12.5);
        let unpriced = row(&card, "unpriced", "unpriced-pilot-model");
        assert_eq!(unpriced["term_units"]["tier_calibration"], 0);
        assert_eq!(stat(unpriced, "tier_matrix")["not_placed"], 3);
        assert!(
            unpriced["provisional_terms"]
                .as_array()
                .unwrap()
                .contains(&json!("tier_calibration"))
        );
        assert_eq!(unpriced["raw"], 100, "only F1 lift is measured");

        let supported = json_ok(server.get(&format!(
            "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=3"
        )));
        let mixed = row(&supported, "mixed", "mixed-pilot-model");
        assert_eq!(mixed["below_support"], false);
        assert!(
            mixed["provisional_terms"]
                .as_array()
                .unwrap()
                .contains(&json!("tier_calibration"))
        );
        assert_eq!(mixed["per_100"]["tier_calibration"], 50);
        assert_eq!(mixed["raw"], 100, "two placements cannot support this term");

        // The runtime projection used by CLI/MCP and the dashboard's HTTP
        // projection must carry the same rates, units and provisional terms.
        let runtime = scorecard(&fixture, "30d");
        assert_eq!(runtime["rows"], card["rows"]);
        assert_eq!(runtime["terms"], card["terms"]);
        let tool = orbit_core::adapter::tool_execution::run_tool(
            &fixture.runtime,
            "orbit.agents.scorecard",
            json!({
                "role": "pilots", "window": "30d", "min_support": 1,
            }),
        )
        .unwrap();
        assert_eq!(tool["rows"], card["rows"]);
        assert_eq!(tool["terms"], card["terms"]);
    });
}

/// Tier calibration prices each task by its implementation invocations
/// alone: an unpriced review in the same run neither unprices a priced
/// implementation nor drops it from placement, and a task whose run recorded
/// only recovery spend, with no local implementation invocation, is not
/// placed by that recovery cost.
#[test]
fn pilots_calibrate_by_implementation_cost_alone() {
    isolated(
        "agents_pilots::pilots_calibrate_by_implementation_cost_alone",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            seed_pilot_run(
                &fixture,
                "jrun-pilot-scoped",
                "scoped",
                "scoped-pilot-model",
                now - Duration::hours(9),
                now - Duration::hours(8),
            );
            let sample = |title, complexity, files, cost| CalibrationFixture {
                title,
                complexity,
                run: "jrun-pilot-scoped",
                files,
                cost,
                now,
            };
            // Priced low-tier implementation whose review ran unpriced.
            let reviewed = calibrated(
                &fixture,
                &repo,
                sample(
                    "reviewed",
                    TaskComplexity::Low,
                    &["src/reviewed.rs"],
                    Some(1.0),
                ),
            );
            run_invocation(
                &fixture,
                ("jrun-implement-reviewed", &reviewed),
                "landing_review",
                "review-model",
                None,
            );
            // Priced hard-tier implementation.
            calibrated(
                &fixture,
                &repo,
                sample("heavy", TaskComplexity::Hard, &["src/heavy.rs"], Some(5.0)),
            );
            // A low-tier task implemented elsewhere: its run recorded only
            // priced recovery spend, dearer than either implementation.
            let (recovered, run) = assessed(
                &fixture,
                &repo,
                sample(
                    "recovered",
                    TaskComplexity::Low,
                    &["src/recovered.rs"],
                    None,
                ),
            );
            run_invocation(
                &fixture,
                (&run, &recovered),
                "final_recovery",
                "recovery-model",
                Some(9.0),
            );

            let card = scorecard(&fixture, "30d");
            let scoped = row(&card, "scoped", "scoped-pilot-model");
            assert_eq!(scoped["units"], 3);
            assert_eq!(
                scoped["term_units"]["tier_calibration"], 2,
                "both priced implementations are placed: {scoped}"
            );
            assert_eq!(
                stat(scoped, "tier_matrix")["not_placed"],
                1,
                "recovery spend never places the task"
            );
            assert_eq!(
                scoped["counts"]["tier_calibration"], 2,
                "placed by implementation cost, both tiers are on target"
            );
        },
    );
}

/// Held assessments settle from task history alone, attributed to the pilot
/// run their receipt names: a description edit before approval confirms the
/// warning, an unedited approval delivered clean dismisses it, and an
/// approval after only a bare-note field edit is excluded. Advisory findings
/// never hold, a superseded assessment gives way to the next one, and the
/// warning terms are rated per 100 settled assessments, provisional below
/// ten. With no block-triage record in the window the missed-scope-block
/// source reads as unavailable; a decision triage after a clean assessment is
/// then a miss.
#[test]
fn pilots_settle_held_warnings_from_history() {
    isolated(
        "agents_pilots::pilots_settle_held_warnings_from_history",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let run = "jrun-pilot-warden";
            seed_pilot_run(
                &fixture,
                run,
                "warden",
                "warden-model",
                now - Duration::minutes(5),
                now,
            );
            let proposed =
                |title: &str| add_with_status(&fixture, title, &[], vec![], TaskStatus::Proposed);
            // Every task exists before its records: the receipt and history
            // rows follow its creation.
            let tasks: Vec<String> = [
                "confirmed",
                "dismissed",
                "bare note",
                "advisory",
                "superseded",
                "pending",
            ]
            .into_iter()
            .map(proposed)
            .collect();
            let [confirmed, dismissed, bare, advisory, superseded, pending] =
                <[String; 6]>::try_from(tasks).unwrap();
            let base = Utc::now() + Duration::minutes(1);
            let at = |seconds: i64| base + Duration::seconds(seconds);
            let held = json!({"utility_warnings": [
                {"text": "criterion 2 contradicts the description", "holds_promotion": true},
                {"text": "an advisory note", "holds_promotion": false},
            ]});
            let receipt = |task: &str, seconds: i64, findings: &Value| {
                pilot_receipt_with(
                    &fixture,
                    task,
                    at(seconds),
                    Some(run),
                    &[],
                    &["file:src/pilot.rs"],
                    findings.clone(),
                );
            };
            let row_at = |task: &str,
                          seconds: i64,
                          by: &str,
                          event: &str,
                          note: Option<&str>,
                          to: Option<TaskStatus>| {
                append_row(
                    &fixture,
                    TaskEventFixture {
                        task_id: task,
                        at: at(seconds),
                        by,
                        event,
                        note: note.map(str::to_string),
                        to_status: to,
                        decision: None,
                    },
                );
            };
            let approve = |task: &str, seconds: i64| {
                row_at(
                    task,
                    seconds,
                    "human:operator",
                    "proposal_approved",
                    None,
                    Some(TaskStatus::Backlog),
                );
            };
            let deliver = |task: &str, seconds: i64| {
                row_at(
                    task,
                    seconds,
                    "system",
                    "started",
                    None,
                    Some(TaskStatus::InProgress),
                );
                row_at(
                    task,
                    seconds + 1,
                    "system",
                    "landing_completed",
                    None,
                    Some(TaskStatus::Done),
                );
            };

            // Confirmed: the filer rewrites the description, then approves.
            receipt(&confirmed, 1, &held);
            row_at(
                &confirmed,
                2,
                "task-pilot",
                "updated",
                Some("task fields updated: description"),
                None,
            );
            row_at(
                &confirmed,
                3,
                "claude",
                "updated",
                Some("task fields updated: description, plan"),
                None,
            );
            approve(&confirmed, 4);
            // Dismissed: approved unedited, then delivered with no block.
            receipt(
                &dismissed,
                1,
                &json!({"surface_warnings": ["legacy plain warning"]}),
            );
            row_at(
                &dismissed,
                2,
                "system",
                "updated",
                Some("task fields updated"),
                None,
            );
            approve(&dismissed, 3);
            deliver(&dismissed, 4);
            // Excluded: a field edit naming no document, then approval.
            receipt(&bare, 1, &held);
            row_at(
                &bare,
                2,
                "claude",
                "updated",
                Some("task fields updated"),
                None,
            );
            approve(&bare, 3);
            deliver(&bare, 4);
            // Advisory findings only: clean, and settled once it is done.
            receipt(
                &advisory,
                1,
                &json!({"utility_warnings": [{"text": "advisory", "holds_promotion": false}]}),
            );
            approve(&advisory, 2);
            deliver(&advisory, 3);
            // The first assessment is superseded with no edit between; the
            // second is confirmed when its unedited approval blocks.
            receipt(&superseded, 1, &held);
            receipt(&superseded, 2, &held);
            approve(&superseded, 3);
            row_at(
                &superseded,
                4,
                "system",
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            row_at(
                &superseded,
                5,
                "system",
                "blocked",
                Some("blocked by agent"),
                Some(TaskStatus::Blocked),
            );
            // Pending: still proposed.
            receipt(&pending, 1, &held);

            let card = scorecard(&fixture, "30d");
            assert_eq!(card["status"], "ok", "{card}");
            assert_eq!(card["warning_min_support"], 10);
            let source = &card["sources"]["missed_scope_blocks"];
            assert_eq!(
                (&source["available"], &source["triage_records"]),
                (&json!(false), &json!(0)),
                "with no block-triage record the source is reported unavailable: {card}"
            );
            for key in [
                "confirmed_warnings",
                "dismissed_warnings",
                "missed_scope_blocks",
            ] {
                let term = card["terms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|term| term["key"] == key)
                    .unwrap_or_else(|| panic!("{key}: {card}"));
                assert_eq!(term["unit"], "settled assessments", "{term}");
            }
            let warden = row(&card, "warden", "warden-model");
            assert_eq!(warden["units"], 0, "no graded done task: {warden}");
            assert_eq!(
                (
                    &warden["counts"]["confirmed_warnings"],
                    &warden["counts"]["dismissed_warnings"],
                    &warden["counts"]["missed_scope_blocks"],
                ),
                (&json!(2), &json!(1), &json!(0)),
                "the description edit and the blocked delivery confirm; the clean delivery dismisses: {warden}"
            );
            assert_eq!(
                stat(warden, "settled_assessments"),
                4,
                "confirmed, dismissed, superseded's successor and the advisory one"
            );
            assert_eq!(
                stat(warden, "excluded_assessments"),
                3,
                "bare note, superseded and pending"
            );
            assert_eq!(stat(warden, "warning_precision_percent"), 66.67);
            assert_eq!(
                stat(warden, "holds_per_100_assessments"),
                85.71,
                "six of seven held"
            );
            assert_eq!(stat(warden, "missed_scope_block_count"), 0);
            assert_eq!(warden["term_units"]["confirmed_warnings"], 4);
            assert_eq!(
                warden["per_100"]["confirmed_warnings"], 50,
                "per 100 settled assessments"
            );
            assert_eq!(
                warden["provisional_terms"],
                json!([
                    "confirmed_warnings",
                    "dismissed_warnings",
                    "missed_scope_blocks",
                    "tier_calibration"
                ]),
                "four settled assessments are below the minimum of ten"
            );
            assert_eq!(
                warden["raw"],
                Value::Null,
                "provisional terms leave a zero-unit row unjudged: {warden}"
            );

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let query = AgentQuery::parse(Some("30d"), Some(1)).unwrap();
            let detail = agent_detail(
                &facts,
                AgentRole::Pilots,
                &query,
                "warden",
                Some("warden-model"),
                StdDuration::ZERO,
            )
            .unwrap();
            let confirming = &term(&detail, "confirmed_warnings")["tasks"];
            let mut ids: Vec<&str> = confirming
                .as_array()
                .unwrap()
                .iter()
                .map(|task| task["task_id"].as_str().unwrap())
                .collect();
            ids.sort_unstable();
            let mut expected = vec![confirmed.as_str(), superseded.as_str()];
            expected.sort_unstable();
            assert_eq!(ids, expected, "{confirming}");
            let edit = confirming
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["task_id"] == confirmed)
                .unwrap();
            assert_eq!(
                edit["occurrences"][0]["detail"],
                "held on utility_warnings; description edited by claude"
            );
            assert_eq!(edit["occurrences"][0]["run_id"], run);
            assert_eq!(term(&detail, "confirmed_warnings")["provisional"], true);
            assert_eq!(
                term(&detail, "dismissed_warnings")["tasks"][0]["task_id"],
                dismissed
            );

            // A decision triage after a clean assessment is a miss, and the
            // source is then available. Ten settled assessments score.
            let missed = proposed("missed");
            let clean: Vec<String> = (0..5).map(|n| proposed(&format!("clean {n}"))).collect();
            receipt(&missed, 10, &json!({}));
            approve(&missed, 11);
            row_at(
                &missed,
                12,
                "system",
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            row_at(
                &missed,
                13,
                "system",
                "blocked",
                Some("blocked by agent"),
                Some(TaskStatus::Blocked),
            );
            row_at(
                &missed,
                14,
                "system",
                "blocked_task_triaged",
                Some(&format!(
                    "disposition=decision outcome=proposed episode={}",
                    at(13).to_rfc3339()
                )),
                None,
            );
            for task in &clean {
                receipt(task, 10, &json!({}));
                approve(task, 11);
                deliver(task, 12);
            }
            let card = scorecard(&fixture, "30d");
            assert_eq!(
                card["sources"]["missed_scope_blocks"]["available"], true,
                "{card}"
            );
            let warden = row(&card, "warden", "warden-model");
            assert_eq!(warden["counts"]["missed_scope_blocks"], 1, "{warden}");
            assert_eq!(stat(warden, "settled_assessments"), 10);
            assert_eq!(warden["provisional_terms"], json!(["tier_calibration"]));
            assert_eq!(
                warden["raw"], 20,
                "3 × 20 confirmed − 1 × 10 dismissed − 3 × 10 missed per 100 settled: {warden}"
            );

            let server = fixture.server(false);
            let http = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(http["rows"], card["rows"]);
            assert_eq!(http["sources"], card["sources"]);
        },
    );
}

fn as_f64(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a number: {value}"))
}

/// Re-check and full pilot runs are reported apart: each mode's assessments,
/// runs, durations and tokens, and the re-checks that later needed a full
/// pilot, whether a later full assessment followed or the pilot escalated
/// the re-check itself [ORB-21124].
#[test]
fn pilots_report_recheck_and_full_runs_apart() {
    isolated(
        "agents_pilots::pilots_report_recheck_and_full_runs_apart",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let run = |run_id: &str, minutes: i64, input: u64, output: u64| {
                let started = now - Duration::minutes(40);
                pilot_run(
                    &fixture,
                    run_id,
                    "warden",
                    "warden-model",
                    started,
                    started + Duration::minutes(minutes),
                );
                fixture
                    .runtime
                    .stored()
                    .insert_invocation_trace_record(&InvocationInsertParams {
                        agent_execution_id: None,
                        job_run_id: run_id.into(),
                        account: None,
                        activity_id: "pilot".into(),
                        agent: "fixture".into(),
                        provider: None,
                        model: Some("warden-model".into()),
                        task_ids: Vec::new(),
                        trace: InvocationTrace {
                            usage: orbit_types::telemetry::TokenUsage {
                                input,
                                output,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    })
                    .unwrap();
            };
            run("jrun-pilot-full", 5, 9000, 1000);
            run("jrun-pilot-recheck", 1, 900, 100);
            run("jrun-pilot-full-again", 5, 9000, 1000);
            let proposed =
                |title: &str| add_with_status(&fixture, title, &[], vec![], TaskStatus::Proposed);
            let held = json!({"utility_warnings": [{"text": "Hold.", "holds_promotion": true}]});
            let with_mode = |mode: &str, extra: Value| {
                let mut findings = held.clone();
                findings["mode"] = json!(mode);
                for (key, value) in extra.as_object().into_iter().flatten() {
                    findings[key] = value.clone();
                }
                findings
            };
            let receipt = |task: &str, minutes: i64, run_id: &str, findings: Value| {
                pilot_receipt_with(
                    &fixture,
                    task,
                    now - Duration::minutes(minutes),
                    Some(run_id),
                    &[],
                    &["file:README.md"],
                    findings,
                );
            };
            // Full, then a re-check, then a full pilot again.
            let looped = proposed("looped");
            receipt(&looped, 30, "jrun-pilot-full", with_mode("full", json!({})));
            receipt(
                &looped,
                20,
                "jrun-pilot-recheck",
                with_mode("recheck", json!({})),
            );
            receipt(
                &looped,
                10,
                "jrun-pilot-full-again",
                with_mode("full", json!({})),
            );
            // A re-check that settled the hold, with no full pilot after it.
            let settled = proposed("settled");
            receipt(
                &settled,
                30,
                "jrun-pilot-full",
                with_mode("full", json!({})),
            );
            receipt(
                &settled,
                20,
                "jrun-pilot-recheck",
                with_mode("recheck", json!({})),
            );
            // A re-check the pilot escalated to a full assessment.
            let escalated = proposed("escalated");
            receipt(
                &escalated,
                10,
                "jrun-pilot-full-again",
                with_mode("full", json!({"mode_reason": "recheck_escalated"})),
            );
            // A receipt from before modes reads as a full pilot.
            let legacy = proposed("legacy");
            receipt(&legacy, 30, "jrun-pilot-full", held.clone());

            let card = scorecard(&fixture, "30d");
            assert_eq!(card["status"], "ok", "{card}");
            let modes = &card["pilot_modes"];
            let full = &modes["full"];
            let recheck = &modes["recheck"];
            assert_eq!(full["assessments"], 5, "{modes}");
            assert_eq!(recheck["assessments"], 2, "{modes}");
            assert_eq!(full["runs"], 2, "{modes}");
            assert_eq!(recheck["runs"], 1, "{modes}");
            assert_eq!(as_f64(&full["median_seconds"]), 300.0, "{modes}");
            assert_eq!(as_f64(&recheck["median_seconds"]), 60.0, "{modes}");
            let tokens = |mode: &Value| mode["total_tokens"].as_u64().unwrap();
            assert!(tokens(recheck) > 0, "{modes}");
            assert_eq!(tokens(full), 20 * tokens(recheck), "{modes}");
            assert_eq!(modes["rechecks_followed_by_full"], 1, "{modes}");
            assert_eq!(modes["rechecks_escalated_to_full"], 1, "{modes}");
            // Two of three re-check attempts needed a full pilot.
            assert!(
                (as_f64(&modes["recheck_full_rate"]) - 2.0 / 3.0).abs() < 0.01,
                "{modes}"
            );
        },
    );
}

/// Helper for a done, assessed task whose implementation run records an
/// explicit `implement_model` (or `None` for an unrecorded model).
fn calibrated_with_model(
    fixture: &Fixture,
    repo: &std::path::Path,
    sample: CalibrationFixture<'_>,
    implement_model: Option<&str>,
) -> String {
    let cost = sample.cost;
    let title = sample.title;
    let complexity = sample.complexity;
    let run = sample.run;
    let files = sample.files;
    let now = sample.now;
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "pilot scorecard fixture".into(),
            complexity,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let selectors: Vec<String> = files.iter().map(|file| format!("file:{file}")).collect();
    let selectors: Vec<&str> = selectors.iter().map(String::as_str).collect();
    pilot_receipt(
        fixture,
        &id,
        now - Duration::hours(4),
        Some(run),
        &[],
        &selectors,
    );
    let implementation = format!("jrun-implement-{title}");
    let start = now - Duration::hours(3);
    implementation_run(
        fixture,
        &implementation,
        &id,
        "crew",
        implement_model,
        start,
        now - Duration::hours(2),
    );
    append_event(
        fixture,
        &id,
        start,
        "started",
        None,
        Some(TaskStatus::InProgress),
    );
    land(fixture, repo, &id, files, now - Duration::hours(1));
    fixture
        .runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: implementation,
            account: None,
            activity_id: "implement_one".into(),
            agent: "codex".into(),
            provider: None,
            model: implement_model.map(str::to_string),
            task_ids: vec![id.clone()],
            trace: InvocationTrace {
                provider_cost_usd: cost,
                ..Default::default()
            },
        })
        .unwrap();
    id
}

/// Under strict complexity-based routing (all low tasks on a cheap model,
/// all hard tasks on a 100× pricier model), normalizing by the implementing
/// model's median cost removes the routing price gap: a pilot whose
/// assessments are reversed relative to within-model difficulty scores 0%
/// calibrated, while one matching within-model difficulty scores 100%.
/// The scorecard payload names the basis and reports how much of the raw
/// cost ranking the implementing model explains.
#[test]
fn pilots_calibrate_within_model_when_routing_confounds_cost() {
    isolated(
        "agents_pilots::pilots_calibrate_within_model_when_routing_confounds_cost",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            for (run, crew) in [
                ("jrun-pilot-right", "pilot-right"),
                ("jrun-pilot-wrong", "pilot-wrong"),
            ] {
                seed_pilot_run(
                    &fixture,
                    run,
                    crew,
                    &format!("model-{}", &crew[6..]),
                    now - Duration::hours(9),
                    now - Duration::hours(8),
                );
            }
            for (title, complexity, run, model, cost) in [
                // Strict routing: Low -> cheap-model, Hard -> expensive-model.
                // pilot-right matches within-model difficulty; pilot-wrong is reversed.
                (
                    "right-low",
                    TaskComplexity::Low,
                    "jrun-pilot-right",
                    "cheap-model",
                    0.05,
                ),
                (
                    "wrong-low",
                    TaskComplexity::Low,
                    "jrun-pilot-wrong",
                    "cheap-model",
                    0.20,
                ),
                (
                    "wrong-hard",
                    TaskComplexity::Hard,
                    "jrun-pilot-wrong",
                    "expensive-model",
                    5.0,
                ),
                (
                    "right-hard",
                    TaskComplexity::Hard,
                    "jrun-pilot-right",
                    "expensive-model",
                    20.0,
                ),
            ] {
                calibrated_with_model(
                    &fixture,
                    &repo,
                    CalibrationFixture {
                        title,
                        complexity,
                        run,
                        files: &[&format!("src/{title}.rs")],
                        cost: Some(cost),
                        now,
                    },
                    Some(model),
                );
            }

            let server = fixture.server(false);
            let card = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(card["status"], "ok", "{card}");
            assert_eq!(
                card["observed_tier"],
                json!({
                    "basis": "cost_relative_to_model_median",
                    "min_model_tasks": 2,
                    "placed_tasks": 4,
                    "unplaced_no_model_or_distribution": 0,
                    "models_with_distribution": 2,
                    "cost_ranking_model_explained": 0.8,
                }),
                "{card}"
            );
            let term_def = card["terms"]
                .as_array()
                .unwrap()
                .iter()
                .find(|term| term["key"] == "tier_calibration")
                .unwrap()["definition"]
                .as_str()
                .unwrap();
            assert!(
                term_def.contains("implementing model's median cost"),
                "term definition must explain the observed-tier basis: {term_def}"
            );

            let right = row(&card, "pilot-right", "model-right");
            assert_eq!(right["counts"]["tier_calibration"], 2, "{right}");
            assert_eq!(right["per_100"]["tier_calibration"], 100, "{right}");
            assert_eq!(stat(right, "within_one_tier_percent"), 100, "{right}");
            assert_eq!(stat(right, "tier_matrix")["on_tier"], 2);

            let wrong = row(&card, "pilot-wrong", "model-wrong");
            assert_eq!(wrong["counts"]["tier_calibration"], 0, "{wrong}");
            assert_eq!(wrong["per_100"]["tier_calibration"], 0, "{wrong}");
            assert_eq!(stat(wrong, "within_one_tier_percent"), 0, "{wrong}");
            let matrix_wrong = stat(wrong, "tier_matrix");
            assert_eq!(
                (
                    &matrix_wrong["on_tier"],
                    &matrix_wrong["too_easy"],
                    &matrix_wrong["too_hard"]
                ),
                (&json!(0), &json!(1), &json!(1)),
                "{matrix_wrong}"
            );
        },
    );
}

/// Tasks without a recorded implementing model, on a model with fewer than
/// two priced tasks, or on a model with a zero median cost are left unplaced
/// rather than placed against a degenerate ratio.
#[test]
fn pilots_leave_tasks_without_model_distribution_unplaced() {
    isolated(
        "agents_pilots::pilots_leave_tasks_without_model_distribution_unplaced",
        || {
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            seed_pilot_run(
                &fixture,
                "jrun-pilot-dist",
                "pilot-dist",
                "dist-model",
                now - Duration::hours(9),
                now - Duration::hours(8),
            );
            for (title, complexity, model, cost) in [
                ("paired-low", TaskComplexity::Low, Some("paired-model"), 1.0),
                (
                    "paired-hard",
                    TaskComplexity::Hard,
                    Some("paired-model"),
                    5.0,
                ),
                (
                    "singleton",
                    TaskComplexity::Low,
                    Some("singleton-model"),
                    2.0,
                ),
                ("zero-a", TaskComplexity::Low, Some("zero-model"), 0.0),
                ("zero-b", TaskComplexity::Hard, Some("zero-model"), 0.0),
                ("no-model", TaskComplexity::Medium, None, 3.0),
            ] {
                calibrated_with_model(
                    &fixture,
                    &repo,
                    CalibrationFixture {
                        title,
                        complexity,
                        run: "jrun-pilot-dist",
                        files: &[&format!("src/{title}.rs")],
                        cost: Some(cost),
                        now,
                    },
                    model,
                );
            }

            let server = fixture.server(false);
            let card = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            let dist = row(&card, "pilot-dist", "dist-model");
            assert_eq!(dist["term_units"]["tier_calibration"], 2, "{dist}");
            assert_eq!(dist["counts"]["tier_calibration"], 2, "{dist}");
            assert_eq!(stat(dist, "tier_matrix")["placed"], 2);
            assert_eq!(stat(dist, "tier_matrix")["not_placed"], 4);
            assert_eq!(
                card["observed_tier"]["placed_tasks"], 2,
                "{}",
                card["observed_tier"]
            );
            assert_eq!(
                card["observed_tier"]["unplaced_no_model_or_distribution"], 4,
                "{}",
                card["observed_tier"]
            );
            assert_eq!(
                card["observed_tier"]["models_with_distribution"], 1,
                "{}",
                card["observed_tier"]
            );
            assert!(
                card["observed_tier"]["cost_ranking_model_explained"].is_number(),
                "{}",
                card["observed_tier"]
            );
        },
    );
}

/// Helper for a done, assessed task with one or more priced implementation
/// attempts, each recording its own model (or `None`).
fn calibrated_with_attempts(
    fixture: &Fixture,
    repo: &std::path::Path,
    sample: CalibrationFixture<'_>,
    attempts: &[(Option<&str>, f64)],
) -> String {
    let title = sample.title;
    let complexity = sample.complexity;
    let run = sample.run;
    let files = sample.files;
    let now = sample.now;
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "pilot scorecard fixture".into(),
            complexity,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let selectors: Vec<String> = files.iter().map(|file| format!("file:{file}")).collect();
    let selectors: Vec<&str> = selectors.iter().map(String::as_str).collect();
    pilot_receipt(
        fixture,
        &id,
        now - Duration::hours(6),
        Some(run),
        &[],
        &selectors,
    );
    for (index, &(model, cost)) in attempts.iter().enumerate() {
        let implementation = format!("jrun-implement-{title}-{index}");
        let start = now - Duration::minutes(300 - index as i64 * 60);
        let finish = start + Duration::minutes(30);
        implementation_run(fixture, &implementation, &id, "crew", model, start, finish);
        append_event(
            fixture,
            &id,
            start,
            "started",
            None,
            Some(TaskStatus::InProgress),
        );
        if index + 1 < attempts.len() {
            append_event(
                fixture,
                &id,
                finish,
                "requeued",
                None,
                Some(TaskStatus::Backlog),
            );
        }
        fixture
            .runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: implementation,
                account: None,
                activity_id: "implement_one".into(),
                agent: "codex".into(),
                provider: None,
                model: model.map(str::to_string),
                task_ids: vec![id.clone()],
                trace: InvocationTrace {
                    provider_cost_usd: Some(cost),
                    ..Default::default()
                },
            })
            .unwrap();
    }
    land(fixture, repo, &id, files, now - Duration::hours(1));
    id
}

/// Cross-model retries and tasks with an earlier unattributed attempt stay
/// explicitly unplaced so spend on an earlier model never enters or skews the
/// landing model's median. Same-model cohorts (including same-model retries)
/// retain their calibration.
#[test]
fn pilots_leave_cross_model_retries_unplaced_without_skewing_landing_model() {
    isolated(
        "agents_pilots::pilots_leave_cross_model_retries_unplaced_without_skewing_landing_model",
        || {
            // Subcase A: the exact pair from the defect report — a Low task
            // with $100 on model-a then $1 on model-b, and a Hard task at $3
            // on model-b. Neither task is placed or flipped by model-a spend.
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            seed_pilot_run(
                &fixture,
                "jrun-pilot-pair",
                "pilot-pair",
                "pair-model",
                now - Duration::hours(9),
                now - Duration::hours(8),
            );
            calibrated_with_attempts(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "mixed-low-only",
                    complexity: TaskComplexity::Low,
                    run: "jrun-pilot-pair",
                    files: &["src/mixed-low-only.rs"],
                    cost: None,
                    now,
                },
                &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)],
            );
            calibrated_with_attempts(
                &fixture,
                &repo,
                CalibrationFixture {
                    title: "hard-b-only",
                    complexity: TaskComplexity::Hard,
                    run: "jrun-pilot-pair",
                    files: &["src/hard-b-only.rs"],
                    cost: None,
                    now,
                },
                &[(Some("model-b"), 3.0)],
            );
            let server = fixture.server(false);
            let card = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            let pair = row(&card, "pilot-pair", "pair-model");
            assert_eq!(pair["term_units"]["tier_calibration"], 0, "{pair}");
            assert_eq!(pair["counts"]["tier_calibration"], 0, "{pair}");
            assert_eq!(stat(pair, "tier_matrix")["placed"], 0);
            assert_eq!(stat(pair, "tier_matrix")["not_placed"], 2);
            assert_eq!(
                card["observed_tier"],
                json!({
                    "basis": "cost_relative_to_model_median",
                    "min_model_tasks": 2,
                    "placed_tasks": 0,
                    "unplaced_no_model_or_distribution": 2,
                    "models_with_distribution": 0,
                    "cost_ranking_model_explained": Value::Null,
                }),
                "{card}"
            );

            // Subcase B: a same-model Low/Hard cohort on model-b (with the Low
            // task split across two same-model retry runs totaling $1) keeps
            // its $2 median and 100% calibration alongside both a cross-model
            // retry task and a partially unattributed retry task.
            let fixture = Fixture::new();
            let repo = init_repo(&fixture);
            let now = Utc::now();
            seed_pilot_run(
                &fixture,
                "jrun-pilot-mixed",
                "pilot-mixed",
                "mixed-model",
                now - Duration::hours(9),
                now - Duration::hours(8),
            );
            for (title, complexity, attempts) in [
                (
                    "same-model-low-retry",
                    TaskComplexity::Low,
                    &[(Some("model-b"), 0.4), (Some("model-b"), 0.6)][..],
                ),
                (
                    "same-model-hard",
                    TaskComplexity::Hard,
                    &[(Some("model-b"), 3.0)][..],
                ),
                (
                    "cross-model-low",
                    TaskComplexity::Low,
                    &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)][..],
                ),
                (
                    "missing-earlier-model-low",
                    TaskComplexity::Low,
                    &[(None, 100.0), (Some("model-b"), 1.0)][..],
                ),
            ] {
                calibrated_with_attempts(
                    &fixture,
                    &repo,
                    CalibrationFixture {
                        title,
                        complexity,
                        run: "jrun-pilot-mixed",
                        files: &[&format!("src/{title}.rs")],
                        cost: None,
                        now,
                    },
                    attempts,
                );
            }
            let server = fixture.server(false);
            let card = json_ok(server.get(&format!(
                "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
            )));
            let mixed = row(&card, "pilot-mixed", "mixed-model");
            assert_eq!(mixed["units"], 4, "{mixed}");
            assert_eq!(mixed["term_units"]["tier_calibration"], 2, "{mixed}");
            assert_eq!(mixed["counts"]["tier_calibration"], 2, "{mixed}");
            assert_eq!(mixed["per_100"]["tier_calibration"], 100, "{mixed}");
            assert_eq!(stat(mixed, "within_one_tier_percent"), 100, "{mixed}");
            let matrix = stat(mixed, "tier_matrix");
            assert_eq!(
                (
                    &matrix["placed"],
                    &matrix["not_placed"],
                    &matrix["on_tier"],
                    &matrix["too_easy"],
                    &matrix["too_hard"],
                ),
                (&json!(2), &json!(2), &json!(2), &json!(0), &json!(0)),
                "{matrix}"
            );
            assert_eq!(
                card["observed_tier"],
                json!({
                    "basis": "cost_relative_to_model_median",
                    "min_model_tasks": 2,
                    "placed_tasks": 2,
                    "unplaced_no_model_or_distribution": 2,
                    "models_with_distribution": 1,
                    "cost_ranking_model_explained": 0,
                }),
                "{card}"
            );
        },
    );
}

/// Equal relative costs at a cut cannot support individual tier assignments,
/// regardless of which assessment receives the earlier task ID.
#[test]
fn pilots_leave_boundary_ties_unplaced_regardless_of_task_order() {
    isolated(
        "agents_pilots::pilots_leave_boundary_ties_unplaced_regardless_of_task_order",
        || {
            for reverse in [false, true] {
                let fixture = Fixture::new();
                let repo = init_repo(&fixture);
                let now = Utc::now();
                seed_pilot_run(
                    &fixture,
                    "jrun-pilot-ties",
                    "pilot-ties",
                    "pilot-model",
                    now - Duration::hours(9),
                    now - Duration::hours(8),
                );
                let mut samples = vec![
                    ("low-a", TaskComplexity::Low, "cheap", 1.0),
                    ("low-b", TaskComplexity::Low, "cheap", 1.0),
                    ("hard-a", TaskComplexity::Hard, "expensive", 100.0),
                    ("hard-b", TaskComplexity::Hard, "expensive", 100.0),
                ];
                if reverse {
                    samples.reverse();
                }
                for (title, complexity, model, cost) in samples {
                    calibrated_with_model(
                        &fixture,
                        &repo,
                        CalibrationFixture {
                            title,
                            complexity,
                            run: "jrun-pilot-ties",
                            files: &[&format!("src/{title}.rs")],
                            cost: Some(cost),
                            now,
                        },
                        Some(model),
                    );
                }
                let server = fixture.server(false);
                let card = json_ok(server.get(&format!(
                    "/api/agents/pilots/scorecard?{WS}&window=30d&min_support=1"
                )));
                let pilot = row(&card, "pilot-ties", "pilot-model");
                assert_eq!(pilot["term_units"]["tier_calibration"], 0, "{pilot}");
                assert_eq!(pilot["counts"]["tier_calibration"], 0, "{pilot}");
                assert_eq!(stat(pilot, "tier_matrix")["placed"], 0);
                assert_eq!(stat(pilot, "tier_matrix")["not_placed"], 4);
            }
        },
    );
}
