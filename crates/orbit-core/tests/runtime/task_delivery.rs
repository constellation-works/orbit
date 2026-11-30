//! Task delivery selection through the composed runtime, with a bounded,
//! opt-in Linux measurement of the same public operation.

mod local_landing;
mod resume;
#[path = "source_repair.rs"]
mod source_repair;

use chrono::{Duration, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::application::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::RunLifecycle;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{CommitObservationStatus, JobRun, JobRunState};
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;

use local_landing::completion_held_local_merge_is_observed_as_no_landing;
use resume::{
    already_resolved_checkpoint_is_observed_as_no_change,
    inherited_commit_refuses_invalid_parent_evidence,
    legacy_checkpoint_and_wire_shape_remain_readable_after_resume,
    public_resume_retains_commit_producer_and_reads_current_landing,
    repeated_resume_authenticates_each_parent_and_requires_current_landing,
};

struct Fixture {
    _root: TempDir,
    runtime: OrbitRuntime,
    task: String,
    other_task: String,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let jobs = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        let mut git = crate::git_test_support::command();
        assert!(
            git.args(["init", "-q"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        for (name, delivery) in [
            ("fixture_delivery", "  task_delivery: {}\n"),
            ("fixture_check", ""),
        ] {
            std::fs::write(jobs.join(format!("{name}.yaml")), format!(
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n{delivery}  steps: []\n"
            )).unwrap();
        }
        crate::fixture_template::seed_store(&global);
        let runtime = OrbitRuntime::from_roots(&global, &repo.join(".orbit")).unwrap();
        let task = |title: &str| {
            task::add_task(
                &runtime,
                TaskAddParams {
                    title: title.into(),
                    description: "Delivery lookup fixture.".into(),
                    acceptance_criteria: vec!["Observe the matching delivery run.".into()],
                    plan: "Read delivery history.".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string()
        };
        let selected = task("Selected task");
        let other_task = task("Other task");
        Self {
            _root: root,
            runtime,
            task: selected,
            other_task,
        }
    }

    fn run(&self, name: &str, job: &str, time: i64, input: Option<Value>) -> JobRun {
        let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::seconds(time);
        let mut run = orbit_core::test_support::EngineHost::new(&self.runtime)
            .insert_job_run(job, 1, at, input, None)
            .unwrap();
        let original_id = run.run_id.clone();
        // Explicit creation times make ordering deterministic without sleeps.
        run.run_id = name.into();
        run.created_at = at;
        let store = self.runtime.sqlite_store().unwrap();
        let workspace = self.runtime.workspace_id().unwrap();
        // The inserted template is not part of the fixture's history.
        store
            .write(|tx| tx.job_run().delete(&workspace, &original_id))
            .unwrap();
        store
            .write(|tx| tx.job_run().put(&workspace, &run, None))
            .unwrap();
        run
    }

    fn selected(&self) -> String {
        orbit_core::app::run::observe_task_delivery(&self.runtime, &self.task, None)
            .unwrap()
            .run_id
    }
}

fn newest_delivery_uses_submitted_task_bindings() {
    let fixture = Fixture::new();
    assert!(matches!(
        orbit_core::app::run::observe_task_delivery(&fixture.runtime, &fixture.task, None),
        Err(OrbitError::TaskDeliveryUnavailable(_))
    ));
    fixture.run(
        "older",
        "fixture_delivery",
        1,
        Some(json!({"task_ids": [fixture.task]})),
    );
    // Multi-task submissions and duplicate bindings must behave like membership.
    fixture.run(
        "newest",
        "fixture_delivery",
        2,
        Some(json!({"task_ids": [fixture.other_task, fixture.task, fixture.task, 7]})),
    );
    fixture.run(
        "other",
        "fixture_delivery",
        3,
        Some(json!({"task_ids": [fixture.other_task]})),
    );
    fixture.run(
        "check",
        "fixture_check",
        4,
        Some(json!({"task_ids": [fixture.task]})),
    );
    fixture.run(
        "missing-job",
        "missing_job",
        5,
        Some(json!({"task_ids": [fixture.task]})),
    );
    // Creation time, not completion activity, defines "newest". Equal times
    // keep the store's deterministic run-id ordering.
    let mut tie = fixture.run(
        "z-tied",
        "fixture_delivery",
        2,
        Some(json!({"task_ids": [fixture.task]})),
    );
    tie.finished_at = Some(tie.created_at + Duration::days(1));
    let store = fixture.runtime.sqlite_store().unwrap();
    store
        .write(|tx| {
            tx.job_run()
                .put(&fixture.runtime.workspace_id().unwrap(), &tie, None)
        })
        .unwrap();
    tie.run_id = "foreign".into();
    tie.created_at += Duration::days(2);
    store
        .write(|tx| tx.job_run().put("foreign-workspace", &tie, None))
        .unwrap();
    // None of these shapes is a submitted task_ids array.
    for (index, input) in [
        None,
        Some(json!({})),
        Some(json!({"task_ids": fixture.task})),
        Some(json!({"task_ids": {"key": fixture.task}})),
        Some(json!({"nested": {"task_ids": [fixture.task]}})),
        Some(json!({"task_ids": [format!("{}-suffix", fixture.task)]})),
    ]
    .into_iter()
    .enumerate()
    {
        fixture.run(
            &format!("unbound-{index}"),
            "fixture_delivery",
            6 + index as i64,
            input,
        );
    }
    assert_eq!(fixture.selected(), "newest");
    assert_eq!(
        orbit_core::app::run::observe_task_delivery(&fixture.runtime, &fixture.other_task, None)
            .unwrap()
            .run_id,
        "other"
    );
    assert_eq!(
        orbit_core::app::run::observe_task_delivery(&fixture.runtime, &fixture.task, Some("older"))
            .unwrap()
            .run_id,
        "older"
    );
    assert!(
        orbit_core::app::run::observe_task_delivery(&fixture.runtime, &fixture.task, Some("other"))
            .is_err()
    );

    // An unrelated row that cannot be hydrated proves selection does not
    // deserialize every workspace run before applying task membership.
    let store = fixture.runtime.sqlite_store().unwrap();
    store
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET knowledge_metrics_json = '{' WHERE run_id = 'other'",
                    [],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture.selected(), "newest");
}

#[test]
fn task_show_delivery_refuses_mixed_fields_and_returns_the_delivery_observation() {
    let fixture = Fixture::new();
    let refusal = fixture.runtime.run_tool(
        "orbit.task.show",
        json!({
            "id": fixture.task,
            "fields": ["delivery", "status"],
            "model": "codex"
        }),
    );
    const DELIVERY_MIXED_FIELDS_ERROR: &str = concat!(
        "`delivery` cannot be combined with other fields; ",
        "pass `field: \"delivery\"` alone. ",
        "Optional `run_id` is allowed only with this selection."
    );
    assert!(matches!(
        refusal,
        Err(OrbitError::InvalidInput(message)) if message == DELIVERY_MIXED_FIELDS_ERROR
    ));

    fixture.run(
        "selected",
        "fixture_delivery",
        1,
        Some(json!({"task_ids": [fixture.task]})),
    );
    let shown = fixture
        .runtime
        .run_tool(
            "orbit.task.show",
            json!({"id": fixture.task, "field": "delivery", "model": "codex"}),
        )
        .expect("the delivery-only projection returns its observation");
    assert_eq!(shown["run_id"], "selected");
}

/// A direct-path submission pins its YAML next to the run, and that pinned
/// definition is what the run executes. The observation reads the same one:
/// the catalog asset of the same name lists the steps in another order, so its
/// indexes would name other steps.
fn direct_path_run_is_observed_through_its_pinned_definition() {
    // The detached worker is substituted, so nothing beyond admission runs.
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let fixture = Fixture::new();
    let steps = |order: [&str; 2]| {
        order
            .iter()
            .map(|id| {
                let activity = if *id == "commit" {
                    "git_commit"
                } else {
                    "release_locks"
                };
                format!("    - id: {id}\n      target: activity:{activity}\n")
            })
            .collect::<String>()
    };
    let job = |order: [&str; 2]| {
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: shifted_delivery\nspec:\n  \
             state: enabled\n  task_delivery: {{}}\n  steps:\n{}",
            steps(order)
        )
    };
    let resources = fixture._root.path().join("home/.orbit/resources");
    let activities = resources.join("activities");
    std::fs::create_dir_all(&activities).unwrap();
    for name in ["git_commit", "release_locks"] {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/activities/{name}.yaml")),
            activities.join(format!("{name}.yaml")),
        )
        .unwrap();
    }
    let jobs = resources.join("jobs");
    std::fs::write(jobs.join("shifted_delivery.yaml"), job(["commit", "locks"])).unwrap();
    let direct = fixture._root.path().join("shifted_delivery.yaml");
    std::fs::write(&direct, job(["locks", "commit"])).unwrap();

    let submitted = orbit_core::app::run::submit_job_run(
        &fixture.runtime,
        direct.to_str().unwrap(),
        json!({"task_ids": [fixture.task]}),
        Some("test"),
    )
    .unwrap();
    let run_id = submitted.run_id;

    // The commit step is the second step of the pinned definition and the
    // first of the catalog asset.
    let mut state = orbit_core::app::run::read_run_state(&fixture.runtime, &run_id)
        .unwrap()
        .unwrap();
    let output = json!({
        "phase": "commit",
        "task_id": fixture.task,
        "job_run_id": run_id,
        "decision": "performed",
        "committed": true,
        "base_sha": "a".repeat(40),
        "commit_sha": "b".repeat(40),
    });
    state.step_states.insert(1, JobRunState::Success);
    state.step_outputs.insert(1, output.clone());
    state.pipeline = json!({"commit": output});
    orbit_core::app::run::write_run_state(&fixture.runtime, &run_id, &state).unwrap();

    for run in [Some(run_id.as_str()), None] {
        let observed =
            orbit_core::app::run::observe_task_delivery(&fixture.runtime, &fixture.task, run)
                .unwrap();
        assert_eq!(observed.run_id, run_id);
        assert_eq!(
            observed.commit.status,
            CommitObservationStatus::Committed,
            "{:?}",
            observed.commit
        );
        let provenance = observed.commit.provenance.expect("commit provenance");
        assert_eq!(provenance.step_id, "commit");
        assert_eq!(provenance.step_index, 1);
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "bounded Linux measurement; run explicitly with --ignored --nocapture"]
fn measure_delivery_lookup() {
    if !super::dispatch_admission::isolated_ignored("task_delivery::measure_delivery_lookup") {
        return;
    }
    let fixture = Fixture::new();
    // Keep this fixture and profile identical between baseline and candidate.
    const RUNS: usize = 4096;
    const SAMPLES: usize = 31;
    let payload = "x".repeat(384);
    let store = fixture.runtime.sqlite_store().unwrap();
    let workspace = fixture.runtime.workspace_id().unwrap();
    let mut template = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run("fixture_delivery", 1, Utc::now(), None, None)
        .unwrap();
    store
        .write(|tx| tx.job_run().delete(&workspace, &template.run_id))
        .unwrap();
    let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for index in 0..RUNS {
        template.run_id = format!("fixture-{index:05}");
        template.created_at = start + Duration::seconds(index as i64);
        template.scheduled_at = template.created_at;
        template.job_id = if index == 2 {
            "fixture_check"
        } else {
            "fixture_delivery"
        }
        .into();
        template.input = Some(json!({
            "task_ids": [if index < 3 { &fixture.task } else { &fixture.other_task }],
            "payload": payload,
        }));
        store
            .write(|tx| tx.job_run().put(&workspace, &template, None))
            .unwrap();
    }
    // Measure the serialized bytes actually persisted in this fixture.
    let (all_runs, all_bytes, matching_runs, matching_bytes): (usize, usize, usize, usize) = store.with_read_connection(|conn| {
        let all = conn.query_row(
            "SELECT COUNT(*), SUM(length(CAST(input_json AS BLOB))) FROM job_runs WHERE workspace_id = ?1",
            [&workspace], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        let matching = conn.query_row(
            "SELECT COUNT(*), SUM(length(CAST(input_json AS BLOB))) FROM job_runs \
             WHERE workspace_id = ?1 AND json_type(input_json, '$.task_ids') = 'array' \
             AND EXISTS (SELECT 1 FROM json_each(input_json, '$.task_ids') AS binding \
                         WHERE binding.type = 'text' AND binding.value = ?2)",
            [&workspace, &fixture.task], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        Ok((all.0, all.1, matching.0, matching.1))
    }).unwrap();
    assert_eq!(all_runs, RUNS);
    assert_eq!(matching_runs, 3);
    for _ in 0..5 {
        assert_eq!(fixture.selected(), "fixture-00001");
    }
    let mut latency_us = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = std::time::Instant::now();
        assert_eq!(fixture.selected(), "fixture-00001");
        latency_us.push(started.elapsed().as_micros());
    }
    latency_us.sort_unstable();
    // This is serialized input volume, not allocator/RSS usage, with hydration
    // independently guarded by newest_delivery_uses_submitted_task_bindings.
    let report = json!({
        "arm": option_env!("ORBIT_DELIVERY_MEASUREMENT_ARM").unwrap_or("candidate"),
        "source_root": env!("CARGO_MANIFEST_DIR"),
        "profile": "Cargo test (dev defaults)", "fixture_runs": RUNS,
        "matching_runs": matching_runs, "all_input_json_bytes": all_bytes,
        "matching_input_json_bytes": matching_bytes,
        "samples": SAMPLES, "warmups": 5, "latency_us": latency_us,
        "median_us": latency_us[SAMPLES / 2], "p95_us": latency_us[SAMPLES * 95 / 100],
        "selected_run": "fixture-00001",
    });
    use std::io::Write;
    writeln!(std::io::stdout(), "DELIVERY_MEASUREMENT {report}").unwrap();
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    newest_delivery_uses_submitted_task_bindings_scenarios,
    newest_delivery_uses_submitted_task_bindings,
    direct_path_run_is_observed_through_its_pinned_definition,
    public_resume_retains_commit_producer_and_reads_current_landing,
    inherited_commit_refuses_invalid_parent_evidence,
    repeated_resume_authenticates_each_parent_and_requires_current_landing,
    legacy_checkpoint_and_wire_shape_remain_readable_after_resume,
    already_resolved_checkpoint_is_observed_as_no_change,
    completion_held_local_merge_is_observed_as_no_landing
);
