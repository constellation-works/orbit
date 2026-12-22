//! Provider failures through the public worker and its real run finalizer.
//! A scripted CLI makes capacity, refusals, usage limits and the negative control
//! deterministic without consuming provider quota or relying on host load.
#![cfg(unix)]

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::run::ReliabilityWindow;
use orbit_core::app::run::{JobRunListParams, job_run_to_json};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_tools::ToolContext;
use orbit_types::resource::ExecutorResource;
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::{
    ExecutorSandboxKind, HeldFailure, IMPLEMENT_ONE_STEP_ID, JobRunState,
    PROVIDER_MODEL_ACCESS_OUTPUT_KEY, PipelineState, ProviderFailureClass, ProviderModelAccess,
    TASK_LOCAL_PIPELINE_JOB,
};
use serde_json::json;

use super::provider_failure_hold::{FakeCodex, fixture, fixture_in, implementation_job};

#[test]
fn muse_model_refusal_routes_the_requeued_task_around_its_recorded_pool_assignment() {
    const TEST: &str = "local_provider_holds::muse_model_refusal_routes_the_requeued_task_around_its_recorded_pool_assignment";
    if !super::dispatch_admission::isolated(TEST) {
        return;
    }
    if let Ok(run) = std::env::var("ORBIT_TEST_MUSE_MODEL_ACCESS_RUN") {
        let global = std::env::var_os("ORBIT_TEST_MUSE_MODEL_ACCESS_GLOBAL").unwrap();
        let workspace = std::env::var_os("ORBIT_TEST_MUSE_MODEL_ACCESS_WORKSPACE").unwrap();
        let runtime =
            orbit_core::composition::from_roots(global.as_ref(), workspace.as_ref()).unwrap();
        orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run).unwrap();
        return;
    }
    let fx = fixture(
        r#"[workflow]
default_crew = "wonder"
medium_complexity_crews = ["wonder@high"]
crew_selection = "static"

[crews.wonder]
provider = "muse"
model = "muse-wonder-full-1.0"

[crews.wonder-alias]
provider = "muse"
model = "muse-wonder-full-1.0"

[crews.spark]
provider = "muse"
model = "muse-spark-1.3"
"#,
    );
    let reason = "model `muse-wonder-full-1.0` does not exist or you lack access [request_id=12345678-1234-1234-1234-123456789abc]";
    let failed = json!({
        "payload_type": "run.terminal.completed",
        "payload": {"terminal": "failed", "text": reason, "status": 403}
    });
    let completed = json!({
        "payload_type": "run.terminal.completed",
        "payload": {"terminal": "completed", "text": json!({
            "schemaVersion": 1, "status": "success", "result": {"note": reason}, "error": null
        }).to_string()}
    });
    let cli = FakeCodex::named(&fx.repo, "muse", "");
    let launches = fx.repo.join("muse-launches");
    let recovered = fx.repo.join("muse-access-restored");
    std::fs::write(
        &cli.path,
        format!(
            "#!/bin/sh\nwhile [ \"$1\" != --model ]; do [ \"$#\" -gt 0 ] || exit 2; shift; done\n\
             printf '%s\\n' \"$2\" >> '{}'\n\
             if [ \"$2\" = muse-wonder-full-1.0 ] && [ ! -e '{}' ]; then printf '%s\\n' '{failed}'; exit 1; fi\n\
             printf '%s\\n' '{completed}'\n",
            launches.display(),
            recovered.display(),
        ),
    )
    .unwrap();
    let mut executor: ExecutorResource =
        serde_yaml::from_str(include_str!("../../assets/executors/muse.yaml")).unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let mut job = implementation_job(Provider::Muse);
    job.steps.remove(0);
    job.steps[0].recovery_activity = None;
    job.steps[0].resolved_recovery_activity = None;
    job.failure_activity = None;
    job.resolved_failure_activity = None;
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    let claimed_job_path = jobs.join("task_claimed_local_pipeline.yaml");
    std::fs::write(
        &claimed_job_path,
        json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_claimed_local_pipeline"},
            "spec": job,
        })
        .to_string(),
    )
    .unwrap();
    let mut owner_job = json!(job);
    owner_job["steps"] = json!([{
        "id": "implement_bundle",
        "loop": {"items": "{{ input.task_ids }}", "max_iterations": 1, "steps": job.steps},
    }]);
    std::fs::write(
        jobs.join("task_local_pipeline.yaml"),
        json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_local_pipeline"},
            "spec": owner_job,
        })
        .to_string(),
    )
    .unwrap();

    let task = fx.tagged_task(&[], None);
    assert_eq!(task.crew.as_deref(), Some("wonder@high"));
    assert_eq!(task.crew_source.unwrap().to_string(), "pool:medium");
    let input = json!({
        "task_ids": [task.id],
        "crew": "wonder@high",
        "medium_complexity_crews": ["wonder@high:1", "wonder-alias:3", "spark:1"],
        "crew_selection": {"task_id": task.id, "source": "pool:medium", "crew": "wonder@high"},
    });
    let run = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run(
            "task_local_pipeline",
            1,
            Utc::now(),
            Some(input.clone()),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, input),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    // Requeue waits for the recorded run owner to exit. Run this worker in
    // its own joined child so the fixture follows the same handoff.
    let mut worker = std::process::Command::new(std::env::current_exe().unwrap());
    worker
        .args(["--exact", TEST, "--nocapture"])
        .env("ORBIT_TEST_MUSE_MODEL_ACCESS_RUN", &run.run_id)
        .env(
            "ORBIT_TEST_MUSE_MODEL_ACCESS_GLOBAL",
            fx.runtime.base().global_root(),
        )
        .env(
            "ORBIT_TEST_MUSE_MODEL_ACCESS_WORKSPACE",
            fx.repo.join(".orbit"),
        );
    let output = orbit_common::test_env::run_child_test(&mut worker, TEST, &fx.repo);
    orbit_common::test_env::assert_child_test_passed(
        TEST,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &run.run_id).unwrap();
    assert_eq!(stored.state, JobRunState::Failed, "{:?}", stored.steps);
    assert_eq!(
        stored.steps.last().unwrap().error_code.as_deref(),
        Some("muse_model_access_refused"),
    );
    let message = stored
        .steps
        .last()
        .unwrap()
        .error_message
        .as_deref()
        .unwrap();
    assert!(message.contains(reason), "{message}");
    assert!(!message.contains("muse login"), "{message}");
    task::requeue_task_as_operator(
        &fx.runtime,
        &task.id,
        "retry",
        task::OperatorRequeueDisposition::Resume,
        Some("human:test"),
    )
    .unwrap();

    let hold = fx.exclusion(&task.id, &[]);
    assert_eq!(hold["reason"], "provider_model_access_hold", "{hold}");
    let detail = hold["detail"].as_str().unwrap();
    assert!(detail.contains("muse-wonder-full-1.0"), "{detail}");
    assert!(detail.contains("successful invocation"), "{detail}");
    assert_eq!(
        std::fs::read_to_string(&launches).unwrap(),
        "muse-wonder-full-1.0\n"
    );

    let different_host = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &fx.runtime.base().global_root(),
            &fx.repo.join(".orbit"),
        )
        .unwrap(),
        Some("hm_model_access_fixture".into()),
    );
    let backlog = orbit_core::test_support::EngineHost::new(&different_host)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        backlog["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task.id)),
        "{backlog}"
    );

    let replay = orbit_core::app::run::replay_job_run(&fx.runtime, &run.run_id).unwrap();
    assert!(replay.success, "{replay:?}");
    let admitted = orbit_core::app::run::show_job_run(&fx.runtime, &replay.run_id)
        .unwrap()
        .input
        .unwrap();
    assert_eq!(
        admitted["crew_selection"]["eligible_pool"],
        json!([{"name": "spark", "weight": 1}]),
    );
    assert_eq!(
        std::fs::read_to_string(&launches).unwrap(),
        "muse-wonder-full-1.0\nmuse-spark-1.3\n",
    );
    assert_eq!(
        fx.exclusion(&task.id, &[])["reason"],
        "provider_model_access_hold"
    );
    let replay = orbit_core::app::run::replay_job_run(&fx.runtime, &run.run_id).unwrap();
    assert!(
        replay.success,
        "the completed answer cannot exclude Spark: {replay:?}"
    );

    // A deliberate task pin can verify access on the original account.
    task::update_task_as_human(
        &fx.runtime,
        &task.id,
        TaskUpdateParams {
            crew: Some(Some("wonder@high".into())),
            ..Default::default()
        },
        "human:test".into(),
    )
    .unwrap();
    std::fs::write(&recovered, "").unwrap();
    let replay = orbit_core::app::run::replay_job_run(&fx.runtime, &run.run_id).unwrap();
    assert!(replay.success, "{replay:?}");
    assert_eq!(
        std::fs::read_to_string(launches).unwrap(),
        "muse-wonder-full-1.0\nmuse-spark-1.3\nmuse-spark-1.3\nmuse-wonder-full-1.0\n",
    );
    task::update_task_as_human(
        &fx.runtime,
        &task.id,
        TaskUpdateParams {
            crew: Some(None),
            ..Default::default()
        },
        "human:test".into(),
    )
    .unwrap();
    assert!(
        fx.admitted(&task.id, &[]),
        "the newer same-model success clears the hold"
    );

    // The claimed delivery has the same provider diagnostic and failed run
    // outcome. Even on this fixture's host, it is a separate routing surface.
    std::fs::remove_file(recovered).unwrap();
    let claimed = orbit_core::app::run::run_job_v2_from_yaml(
        &fx.runtime,
        &claimed_job_path,
        json!({"task_ids": [task.id], "crew": "wonder@high"}),
    )
    .unwrap();
    let recorded = orbit_core::app::run::show_job_run(&fx.runtime, &claimed.run_id).unwrap();
    assert_eq!(recorded.state, JobRunState::Failed);
    assert_eq!(
        recorded.steps.last().unwrap().error_code.as_deref(),
        Some("muse_model_access_refused"),
    );
    assert!(claimed.message.unwrap().contains(reason));
    assert!(
        fx.admitted(&task.id, &[]),
        "claimed evidence cannot hold local admission"
    );
}

#[test]
fn muse_model_refusal_shares_across_automatic_implementation_tasks() {
    const TEST: &str =
        "local_provider_holds::muse_model_refusal_shares_across_automatic_implementation_tasks";
    if !super::dispatch_admission::isolated(TEST) {
        return;
    }
    if let Ok(run) = std::env::var("ORBIT_TEST_MUSE_SHARED_ACCESS_RUN") {
        let global = std::env::var_os("ORBIT_TEST_MUSE_SHARED_ACCESS_GLOBAL").unwrap();
        let workspace = std::env::var_os("ORBIT_TEST_MUSE_SHARED_ACCESS_WORKSPACE").unwrap();
        let host = std::env::var("ORBIT_TEST_MUSE_SHARED_ACCESS_HOST").unwrap();
        let runtime = orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(global.as_ref(), workspace.as_ref()).unwrap(),
            Some(host),
        );
        orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run).unwrap();
        return;
    }
    // Runs alone in its isolated child process.
    unsafe {
        std::env::set_var("LOCAL_MODEL_ACCESS_FIXTURE_KEY", "fixture-value");
    }
    const HOST: &str = "hm_local_shared_model_access";
    const GLOBAL: &str = r#"[crews.wonder-api]
provider = "muse"
model = "muse-wonder-full-1.0"
env = ["MUSE_API_KEY=LOCAL_MODEL_ACCESS_FIXTURE_KEY"]
"#;
    const CONFIG: &str = r#"[workflow]
default_crew = "spark"
low_complexity_crews = ["wonder-api"]
medium_complexity_crews = ["wonder@high:1", "wonder-alias:3", "spark:1"]
hard_complexity_crews = ["wonder@high", "wonder-alias"]
crew_selection = "static"

[crews.wonder]
provider = "muse"
model = "muse-wonder-full-1.0"

[crews.wonder-alias]
provider = "muse"
model = "muse-wonder-full-1.0"

[crews.spark]
provider = "muse"
model = "muse-spark-1.3"
"#;
    let fx = fixture_in(Some(GLOBAL), CONFIG, Some(HOST));
    let reason = "model `muse-wonder-full-1.0` does not exist or you lack access [request_id=abcdef01-1234-1234-1234-123456789abc]";
    let failed = json!({
        "payload_type": "run.terminal.completed",
        "payload": {"terminal": "failed", "text": reason, "status": 403}
    });
    let completed = json!({
        "payload_type": "run.terminal.completed",
        "payload": {"terminal": "completed", "text": json!({
            "schemaVersion": 1, "status": "success", "result": {}, "error": null
        }).to_string()}
    });
    let cli = FakeCodex::named(&fx.repo, "muse", "");
    let launches = fx.repo.join("muse-launches");
    let recovered = fx.repo.join("muse-access-restored");
    std::fs::write(
        &cli.path,
        format!(
            "#!/bin/sh\nwhile [ \"$1\" != --model ]; do [ \"$#\" -gt 0 ] || exit 2; shift; done\n\
             printf '%s\\n' \"$2\" >> '{}'\n\
             if [ \"$2\" = muse-wonder-full-1.0 ] && [ ! -e '{}' ]; then printf '%s\\n' '{failed}'; exit 1; fi\n\
             printf '%s\\n' '{completed}'\n",
            launches.display(),
            recovered.display(),
        ),
    )
    .unwrap();
    let mut executor: ExecutorResource =
        serde_yaml::from_str(include_str!("../../assets/executors/muse.yaml")).unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let mut job = implementation_job(Provider::Muse);
    job.steps.remove(0);
    job.steps[0].recovery_activity = None;
    job.steps[0].resolved_recovery_activity = None;
    job.failure_activity = None;
    job.resolved_failure_activity = None;
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    let mut owner_job = json!(job);
    owner_job["steps"] = json!([{
        "id": "implement_bundle",
        "loop": {"items": "{{ input.task_ids }}", "max_iterations": 1, "steps": job.steps},
    }]);
    std::fs::write(
        jobs.join("task_local_pipeline.yaml"),
        json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": TASK_LOCAL_PIPELINE_JOB},
            "spec": owner_job,
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(fx.repo.join("feature.txt"), "feature\n").unwrap();
    let add_task = |title: &str, complexity: TaskComplexity, crew: Option<&str>| {
        task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: title.to_string(),
                description: "Shared Muse model-access fixture.".to_string(),
                acceptance_criteria: vec!["Delivered.".to_string()],
                plan: "1. Deliver it.".to_string(),
                context_files: vec!["file:feature.txt".to_string()],
                complexity,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                crew: crew.map(ToOwned::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let run_worker = |run_id: &str| {
        let mut worker = std::process::Command::new(std::env::current_exe().unwrap());
        worker
            .args(["--exact", TEST, "--nocapture"])
            .env("ORBIT_TEST_MUSE_SHARED_ACCESS_RUN", run_id)
            .env(
                "ORBIT_TEST_MUSE_SHARED_ACCESS_GLOBAL",
                fx.runtime.base().global_root(),
            )
            .env(
                "ORBIT_TEST_MUSE_SHARED_ACCESS_WORKSPACE",
                fx.repo.join(".orbit"),
            )
            .env("ORBIT_TEST_MUSE_SHARED_ACCESS_HOST", HOST);
        let output = orbit_common::test_env::run_child_test(&mut worker, TEST, &fx.repo);
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
    };

    // Task A is admitted on wonder@high and fails on Muse model access.
    let task_a = add_task("Refusal origin", TaskComplexity::Medium, None);
    let input_a = json!({
        "task_ids": [task_a.id],
        "crew": "wonder@high",
        "medium_complexity_crews": ["wonder@high:1", "wonder-alias:3", "spark:1"],
        "crew_selection": {"task_id": task_a.id, "source": "pool:medium", "crew": "wonder@high"},
    });
    let run_a = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run(
            TASK_LOCAL_PIPELINE_JOB,
            1,
            Utc::now(),
            Some(input_a.clone()),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &run_a.run_id,
        &PipelineState::new(run_a.run_id.clone(), run_a.job_id, input_a),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_a.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run_a.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    run_worker(&run_a.run_id);
    let stored_a = orbit_core::app::run::show_job_run(&fx.runtime, &run_a.run_id).unwrap();
    assert_eq!(stored_a.state, JobRunState::Failed);
    assert_eq!(
        stored_a.steps.last().unwrap().error_code.as_deref(),
        Some("muse_model_access_refused"),
    );

    // Fresh tasks created before or after the refusal: Task B has an eligible
    // alternative (`spark`), Task C has only the refused model's aliases,
    // Task API uses a different provider account, and Task Explicit is pinned.
    let task_b = add_task("Alternative pool task", TaskComplexity::Medium, None);
    let task_c = add_task("Exhausted pool task", TaskComplexity::Hard, None);
    let task_api = add_task("Different account task", TaskComplexity::Low, None);
    let task_explicit = add_task(
        "Explicit pin task",
        TaskComplexity::Hard,
        Some("wonder@high"),
    );
    assert!(task_b.job_run_id.is_none());
    assert!(task_c.job_run_id.is_none());

    // Backlog discovery/readiness sees the shared refusal immediately on fresh tasks.
    assert!(
        !fx.admitted(&task_b.id, &["wonder@high"]),
        "fresh task must not select refused model wonder@high"
    );
    assert_eq!(
        fx.exclusion(&task_b.id, &["wonder@high"])["reason"],
        "provider_model_access_hold"
    );
    assert!(
        !fx.admitted(&task_b.id, &["wonder-alias"]),
        "fresh task must not select refused model alias wonder-alias"
    );
    assert!(
        fx.admitted(&task_b.id, &["spark"]),
        "fresh task selects eligible alternative spark"
    );
    assert!(fx.admitted(&task_b.id, &[]));

    let hold_c = fx.exclusion(&task_c.id, &[]);
    assert_eq!(hold_c["reason"], "provider_model_access_hold", "{hold_c}");
    assert!(
        hold_c["detail"]
            .as_str()
            .unwrap()
            .contains("muse-wonder-full-1.0"),
        "{hold_c}"
    );

    // Different host, different account, and explicit task pin are unaffected.
    let other_host = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &fx.runtime.base().global_root(),
            &fx.repo.join(".orbit"),
        )
        .unwrap(),
        Some("hm_local_shared_model_access_other".into()),
    );
    let other_backlog = orbit_core::test_support::EngineHost::new(&other_host)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        other_backlog["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task_c.id)),
        "{other_backlog}"
    );
    assert!(
        fx.admitted(&task_api.id, &[]),
        "different account on the same model stays eligible"
    );
    assert!(
        fx.admitted(&task_explicit.id, &[]),
        "explicit crew task keeps its routing"
    );

    // Public pipeline admission boundary: exhausted fresh task returns a typed hold,
    // alternative-bearing fresh task draws `spark`, and explicit run crew stays `wonder@high`.
    match orbit_core::app::run::submit_pipeline_run(
        &fx.runtime,
        TASK_LOCAL_PIPELINE_JOB,
        json!({"task_ids": [task_c.id]}),
        None,
        None,
    ) {
        Err(OrbitError::ProviderModelAccessHold(detail)) => {
            assert!(detail.contains("muse-wonder-full-1.0"), "{detail}");
        }
        other => panic!("expected ProviderModelAccessHold for exhausted fresh task, got {other:?}"),
    }

    let release = fx.repo.join("release-workers");
    let mut owned_workers = super::worker_fixture::install_owned_workers(&release, fx.repo.clone());
    let admitted_b = orbit_core::app::run::submit_pipeline_run(
        &fx.runtime,
        TASK_LOCAL_PIPELINE_JOB,
        json!({"task_ids": [task_b.id]}),
        None,
        None,
    )
    .unwrap();
    let run_b = orbit_core::app::run::show_job_run(&fx.runtime, &admitted_b.run_id).unwrap();
    let input_b = run_b.input.unwrap();
    assert_eq!(input_b["crew"], "spark", "{input_b}");
    assert_eq!(
        input_b["crew_selection"]["eligible_pool"],
        json!([{"name": "spark", "weight": 1}]),
        "{input_b}"
    );

    let admitted_explicit = orbit_core::app::run::submit_pipeline_run(
        &fx.runtime,
        TASK_LOCAL_PIPELINE_JOB,
        json!({"task_ids": [task_c.id], "crew": "wonder@high"}),
        None,
        None,
    )
    .unwrap();
    let run_explicit_input =
        orbit_core::app::run::show_job_run(&fx.runtime, &admitted_explicit.run_id).unwrap();
    assert_eq!(run_explicit_input.input.unwrap()["crew"], "wonder@high");

    // A newer verified success on the same host and account clears the refusal across tasks.
    std::fs::write(&recovered, "").unwrap();
    let verify_input = json!({"task_ids": [task_explicit.id], "crew": "wonder@high"});
    let verify_run = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run(
            TASK_LOCAL_PIPELINE_JOB,
            1,
            Utc::now(),
            Some(verify_input.clone()),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &verify_run.run_id,
        &PipelineState::new(verify_run.run_id.clone(), verify_run.job_id, verify_input),
    )
    .unwrap();
    // The substitute workers hold the single max_active_runs slot until they
    // are released; settle them before verify_run so it does not wait out the
    // 120-second release timeout.
    owned_workers.release_and_wait(&[admitted_b.run_id.clone(), admitted_explicit.run_id.clone()]);
    run_worker(&verify_run.run_id);
    assert_eq!(
        orbit_core::app::run::show_job_run(&fx.runtime, &verify_run.run_id)
            .unwrap()
            .state,
        JobRunState::Success
    );
    assert!(
        fx.admitted(&task_c.id, &[]),
        "newer verified success clears the shared refusal"
    );

    // Expiry (12-hour window): a fresh fixture with a 13-hour-old refusal is clear,
    // while an 11-hour-old refusal holds another task until it lapses.
    let expiry_fx = fixture_in(Some(GLOBAL), CONFIG, Some(HOST));
    std::fs::write(expiry_fx.repo.join("feature.txt"), "feature\n").unwrap();
    let seed_refusal_at = |task_id: &str, ago: Duration| {
        let at = Utc::now() - ago;
        let input = json!({"task_ids": [task_id]});
        let run = orbit_core::test_support::EngineHost::new(&expiry_fx.runtime)
            .insert_job_run(TASK_LOCAL_PIPELINE_JOB, 1, at, Some(input.clone()), None)
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id, input);
        state.pipeline = json!({
                   IMPLEMENT_ONE_STEP_ID: {
                       PROVIDER_MODEL_ACCESS_OUTPUT_KEY: serde_json::to_value(ProviderModelAccess {
        provider: Provider::Muse,
                           model: "muse-wonder-full-1.0".into(),
                           crew_account: None,
                           started_at: at,
                           finished_at: at,
                           refused: true,
                       })
                       .unwrap(),
                   },
               });
        orbit_core::app::run::write_run_state(expiry_fx.runtime.stored(), &run.run_id, &state)
            .unwrap();
        orbit_core::test_support::EngineHost::new(&expiry_fx.runtime)
            .mark_job_run_running(&run.run_id, at, std::process::id())
            .unwrap();
        orbit_core::test_support::EngineHost::new(&expiry_fx.runtime)
            .finalize_job_run(&run.run_id, JobRunState::Failed, at, None)
            .unwrap();
    };
    let fresh_hard = task::add_task(
        &expiry_fx.runtime,
        TaskAddParams {
            title: "Expiry check task".to_string(),
            description: "Checks 12h expiry.".to_string(),
            acceptance_criteria: vec!["Delivered.".to_string()],
            plan: "1. Deliver it.".to_string(),
            context_files: vec!["file:feature.txt".to_string()],
            complexity: TaskComplexity::Hard,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    seed_refusal_at("ORB-99001", Duration::hours(13));
    assert!(
        expiry_fx.admitted(&fresh_hard.id, &[]),
        "refusal older than 12h must lapse"
    );
    seed_refusal_at("ORB-99002", Duration::hours(11));
    assert_eq!(
        expiry_fx.exclusion(&fresh_hard.id, &[])["reason"],
        "provider_model_access_hold",
        "refusal within 12h holds another task"
    );
}

fn local_provider_outcome(detail: &str, class: Option<ProviderFailureClass>) {
    let mut config = String::from(
        "[workflow]\ndefault_crew = \"fixture\"\n\n\
         [crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n",
    );
    if class == Some(ProviderFailureClass::Refusal) {
        config.push_str("\n[crews.other]\nprovider = \"codex\"\nmodel = \"other-model\"\n");
    }
    let fx = fixture(&config);
    let frame = json!({"type": "turn.failed", "error": {"message": detail}});
    let cli = FakeCodex::named(&fx.repo, "codex", &frame.to_string());
    if class.is_none() {
        std::fs::write(
            &cli.path,
            format!("#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{detail}' >&2\nexit 1\n"),
        )
        .unwrap();
    }
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut executor: ExecutorResource = serde_yaml::from_str(
        &std::fs::read_to_string(assets.join("executors/codex.yaml")).unwrap(),
    )
    .unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    // This fixture exercises finalization; OS confinement is covered separately.
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let jobs_dir = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    let mut job = implementation_job(Provider::Codex);
    job.steps.remove(0);
    job.steps[0].recovery_activity = None;
    job.steps[0].resolved_recovery_activity = None;
    job.failure_activity = None;
    job.resolved_failure_activity = None;
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    std::fs::write(jobs_dir.join("task_pr_pipeline.yaml"), serde_json::to_string(&json!({
        "schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_pr_pipeline"}, "spec": job,
    })).unwrap()).unwrap();

    let task = fx.task("fixture");
    let input = json!({"task_ids": [task], "crew": "fixture"});
    let run = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input.clone()), None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, input),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();

    let _ = orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run.run_id);
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &run.run_id).unwrap();
    let expected = if class.is_some() {
        JobRunState::Held
    } else {
        JobRunState::Failed
    };
    assert_eq!(stored.state, expected, "{detail}: {:?}", stored.steps);
    let diagnostic = stored.steps.last().expect("run diagnostic");
    assert_eq!(
        diagnostic.error_code.as_deref(),
        class.map(|class| class.as_str())
    );
    assert!(
        diagnostic
            .error_message
            .as_deref()
            .unwrap()
            .contains(detail)
    );
    assert_eq!(
        fx.status(&task),
        if class.is_some() {
            TaskStatus::Backlog
        } else {
            TaskStatus::Blocked
        }
    );
    if let Some(class) = class {
        let hold = fx.last_hold(&task);
        assert_eq!(hold.class, class);
        if class == ProviderFailureClass::Refusal {
            assert_eq!(hold.excluded_crews, ["fixture", "other"]);
            assert!(
                diagnostic
                    .error_message
                    .as_deref()
                    .unwrap()
                    .contains("[provider_refusal] provider=codex")
            );
        } else {
            assert_eq!(hold.excluded_crews, ["fixture"]);
        }
        assert_eq!(hold.run_id, run.run_id);
        assert!(hold.not_before > stored.finished_at.unwrap());
        let deferred = orbit_core::app::audit::audit_failure_incidents(
            fx.runtime.stored(),
            &orbit_store::contract::FailureIncidentQuery::default(),
        )
        .unwrap()
        .incidents
        .into_iter()
        .filter(|incident| {
            incident.surface == orbit_store::contract::RUN_DEFERRED_SURFACE
                && incident.run_ids.contains(&run.run_id)
        })
        .map(|incident| incident.class)
        .collect::<Vec<_>>();
        assert_eq!(deferred, [orbit_store::contract::FailureClass::Deferred]);
        let replay_count = task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .len();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .finalize_job_run(&run.run_id, JobRunState::Held, Utc::now(), Some(1))
            .unwrap();
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &task)
                .unwrap()
                .len(),
            replay_count,
            "held cleanup is idempotent"
        );

        let waited = orbit_core::app::run::wait_pipeline_runs(
            &fx.runtime,
            std::slice::from_ref(&run.run_id),
            1,
            1,
            None,
        )
        .unwrap();
        assert_eq!(
            waited.results[0].status,
            orbit_core::app::run::PipelineWaitStatus::Held
        );
        assert!(waited.results[0].error.is_none());
        let parent_path = jobs_dir.join("provider_hold_parent.yaml");
        std::fs::write(&parent_path, serde_json::to_string(&json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "provider_hold_parent"},
            "spec": {"state": "enabled", "steps": [{
                "id": "require_child_success", "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}},
                "default_input": {"result": "{{ input.result }}"},
            }]},
        })).unwrap()).unwrap();
        let mut child = serde_json::to_value(&waited.results[0]).unwrap();
        for _ in 0..2 {
            let parent = orbit_core::app::run::run_job_v2_from_yaml(
                &fx.runtime,
                &parent_path,
                json!({"result": child}),
            )
            .unwrap();
            assert!(parent.success, "{:?}", parent.message);
            assert_eq!(
                orbit_core::app::run::show_job_run(&fx.runtime, &parent.run_id)
                    .unwrap()
                    .state,
                JobRunState::Success
            );
            child = json!({"status": "success", "run_id": parent.run_id});
        }
    }
    let history = orbit_core::app::run::list_job_runs(
        &fx.runtime,
        JobRunListParams {
            state: Some(expected),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(history.iter().any(|row| row.run_id == run.run_id));
    let state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        job_run_to_json(&stored, Some(&state))["state"],
        expected.to_string()
    );
    let reliability = orbit_core::app::run::pipeline_reliability(
        fx.runtime.host(),
        &ReliabilityWindow::ending_at(
            "fixture",
            Utc::now() + Duration::seconds(1),
            Duration::minutes(10),
        ),
    )
    .unwrap();
    assert_eq!(
        reliability.job_runs.overall.held,
        u64::from(class.is_some())
    );
    assert_eq!(
        reliability.job_runs.overall.failed,
        u64::from(class.is_none())
    );
}

#[test]
fn local_capacity_is_held_with_its_task_and_parents() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::local_capacity_is_held_with_its_task_and_parents",
    ) {
        return;
    }
    local_provider_outcome(
        "Selected model is at capacity. Please try a different model.",
        Some(ProviderFailureClass::Capacity),
    );
}

#[test]
fn local_authentication_failure_is_held_with_its_task_and_parents() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::local_authentication_failure_is_held_with_its_task_and_parents",
    ) {
        return;
    }
    local_provider_outcome(
        "OAuth session expired",
        Some(ProviderFailureClass::Unavailable),
    );
}

#[test]
fn local_usage_limit_is_held_with_its_task_and_parents() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::local_usage_limit_is_held_with_its_task_and_parents",
    ) {
        return;
    }
    local_provider_outcome(
        "You've hit your usage limit.",
        Some(ProviderFailureClass::Limit),
    );
}

#[test]
fn local_refusal_is_held_with_its_task_and_parents() {
    for (code, message) in [
        (Some("provider_refusal"), None),
        (None, Some("[provider_refusal] provider=codex refused")),
    ] {
        let hold = HeldFailure::of_local(code, message);
        assert_eq!(hold, Some(HeldFailure::ProviderRefusal));
        assert_eq!(hold.map(HeldFailure::error_code), Some("provider_refusal"));
    }
    assert_eq!(HeldFailure::of_local(None, Some("generic failure")), None);
    if !super::dispatch_admission::isolated(
        "local_provider_holds::local_refusal_is_held_with_its_task_and_parents",
    ) {
        return;
    }
    local_provider_outcome(
        "This content was flagged for possible cybersecurity risk.",
        Some(ProviderFailureClass::Refusal),
    );
}

#[test]
fn an_unmarked_cli_failure_still_fails_the_local_run() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::an_unmarked_cli_failure_still_fails_the_local_run",
    ) {
        return;
    }
    local_provider_outcome("unrelated fixture stderr tail", None);
}

#[test]
fn declared_blocker_holds_the_local_run_and_passes_parent_guard() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::declared_blocker_holds_the_local_run_and_passes_parent_guard",
    ) {
        return;
    }
    let fx = fixture(
        "[workflow]\ndefault_crew = \"fixture\"\n\n[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n",
    );
    let output = json!({"schemaVersion": 1, "status": "success", "result": {"blocker": {"kind": "operator_approval_required", "evidence": "operator decision required"}}, "error": null});
    let cli = FakeCodex::named(&fx.repo, "codex", "");
    std::fs::write(
        &cli.path,
        format!("#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{}'\n", output),
    )
    .unwrap();
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut executor: ExecutorResource = serde_yaml::from_str(
        &std::fs::read_to_string(assets.join("executors/codex.yaml")).unwrap(),
    )
    .unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();
    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let mut job = implementation_job(Provider::Codex);
    job.steps.remove(0);
    job.steps[0].recovery_activity = None;
    job.steps[0].resolved_recovery_activity = None;
    job.failure_activity = None;
    job.resolved_failure_activity = None;
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    std::fs::write(jobs.join("task_pr_pipeline.yaml"), json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_pr_pipeline"}, "spec": job}).to_string()).unwrap();
    let task = fx.task("fixture");
    let input = json!({"task_ids": [task], "crew": "fixture"});
    let run = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input.clone()), None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, input),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run.run_id);
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &run.run_id).unwrap();
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    assert!(
        history
            .last()
            .unwrap()
            .note
            .as_deref()
            .unwrap()
            .contains("error_code=task_blocked_by_agent"),
        "{history:?}"
    );
    assert_eq!(stored.state, JobRunState::Held, "{:?}", stored.steps);
    let diagnostic = stored.steps.last().unwrap();
    assert_eq!(
        diagnostic.error_code.as_deref(),
        Some("task_blocked_by_agent")
    );
    assert!(
        diagnostic
            .error_message
            .as_deref()
            .unwrap()
            .contains("kind=operator_approval_required")
    );
    let waited = orbit_core::app::run::wait_pipeline_runs(
        &fx.runtime,
        std::slice::from_ref(&run.run_id),
        1,
        1,
        None,
    )
    .unwrap();
    let parent = jobs.join("blocker_parent.yaml");
    std::fs::write(&parent, json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "blocker_parent"}, "spec": {"state": "enabled", "steps": [{"id": "guard", "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}}, "default_input": {"result": "{{ input.result }}"}}]}}).to_string()).unwrap();
    let result = orbit_core::app::run::run_job_v2_from_yaml(
        &fx.runtime,
        &parent,
        json!({"result": waited.results[0]}),
    )
    .unwrap();
    assert!(result.success, "{:?}", result.message);

    let claimed = jobs.join("task_claimed_pr_pipeline.yaml");
    std::fs::write(&claimed, json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_claimed_pr_pipeline"}, "spec": job}).to_string()).unwrap();
    let leaf = orbit_core::app::run::run_job_v2_from_yaml(
        &fx.runtime,
        &claimed,
        json!({"crew": "fixture"}),
    )
    .unwrap();
    let leaf_run = orbit_core::app::run::show_job_run(&fx.runtime, &leaf.run_id).unwrap();
    assert_eq!(leaf_run.state, JobRunState::Held, "{:?}", leaf_run.steps);
    let waited =
        orbit_core::app::run::wait_pipeline_runs(&fx.runtime, &[leaf.run_id], 1, 1, None).unwrap();
    let parent_result = orbit_core::app::run::run_job_v2_from_yaml(
        &fx.runtime,
        &parent,
        json!({"result": waited.results[0]}),
    )
    .unwrap();
    assert!(parent_result.success, "{:?}", parent_result.message);

    for result in [
        json!({}),
        json!({"blocker": {"kind": "", "evidence": "invalid"}}),
    ] {
        let failed = json!({"schemaVersion": 1, "status": "failed", "result": result, "error": {"code": "example_failure", "message": "ordinary failure"}});
        std::fs::write(
            &cli.path,
            format!(
                "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{}'\nexit 1\n",
                failed
            ),
        )
        .unwrap();
        let outcome = orbit_core::app::run::run_job_v2_from_yaml(
            &fx.runtime,
            &claimed,
            json!({"crew": "fixture"}),
        )
        .unwrap();
        let stored = orbit_core::app::run::show_job_run(&fx.runtime, &outcome.run_id).unwrap();
        assert_eq!(
            stored.state,
            JobRunState::Failed,
            "{failed}: {:?}",
            stored.steps
        );
    }
}

#[test]
fn unresolved_policy_decision_holds_the_run_and_keeps_the_candidate() {
    if !super::dispatch_admission::isolated(
        "local_provider_holds::unresolved_policy_decision_holds_the_run_and_keeps_the_candidate",
    ) {
        return;
    }

    const CODE: &str = "unresolved_policy_decision";
    const EVIDENCE: &str = "The fix is prepared, but the required check remains red pending the unresolved operator decision";
    let fx = fixture(
        "[workflow]\ndefault_crew = \"fixture\"\n\n[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n",
    );
    let git = |repo: &std::path::Path, args: &[&str]| {
        let output = crate::git_test_support::run(repo, args).unwrap();
        assert!(output.success, "{args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    git(&fx.repo, &["init", "-b", "main"]);
    git(
        &fx.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let base = git(&fx.repo, &["rev-parse", "HEAD"]);
    let cli = FakeCodex::named(&fx.repo, "codex", "");
    let mut executor: ExecutorResource =
        serde_yaml::from_str(include_str!("../../assets/executors/codex.yaml")).unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let resources = fx.runtime.base().global_root().join("resources");
    let activities = resources.join("activities");
    std::fs::create_dir_all(&activities).unwrap();
    for (name, content) in [
        (
            "worktree_setup.yaml",
            include_str!("../../assets/activities/worktree_setup.yaml"),
        ),
        (
            "pr_failure_handoff.yaml",
            include_str!("../../assets/activities/pr_failure_handoff.yaml"),
        ),
    ] {
        std::fs::write(activities.join(name), content).unwrap();
    }
    let jobs = resources.join("jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let agent = orbit_types::workflow::activity_job::ActivityV2Spec::AgentLoop(
        orbit_types::workflow::activity_job::AgentLoopSpec::for_provider(
            "implement the task".to_string(),
            Provider::Codex,
            30,
        ),
    );
    let job = jobs.join("task_pr_pipeline.yaml");
    std::fs::write(
        &job,
        json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "task_pr_pipeline"},
            "spec": {"state": "enabled", "kind": "workflow", "failure_activity": "pr_failure_handoff",
                "steps": [
                    {"id": "worktree", "target": "activity:worktree_setup",
                     "default_input": {"task_ids": "{{ input.task_ids }}", "base": "main", "base_sync": "local"}},
                    {"id": "implement_one", "spec": agent, "default_input": {
                        "workspace_path": "{{ steps.worktree.output.workspace_path }}",
                        "repo_root": "{{ steps.worktree.output.workspace_path }}"}}
                ]}
        })
        .to_string(),
    )
    .unwrap();

    let run = |reply: serde_json::Value, ending: &str| {
        std::fs::write(
            &cli.path,
            format!("#!/bin/sh\ncat > /dev/null\nprintf 'partial candidate\\n' > candidate.txt\nprintf '%s\\n' '{reply}'\n{ending}\n"),
        )
        .unwrap();
        let task = fx.task("fixture");
        let outcome = orbit_core::app::run::run_job_v2_from_yaml(
            &fx.runtime,
            &job,
            json!({"task_ids": [task], "crew": "fixture"}),
        )
        .unwrap();
        let stored = orbit_core::app::run::show_job_run(&fx.runtime, &outcome.run_id).unwrap();
        (task, stored)
    };

    let error = |code| json!({"code": code, "message": EVIDENCE});
    let failed =
        |error| json!({"schemaVersion": 1, "status": "failed", "result": {}, "error": error});
    let mut incomplete = failed(error("implementation_incomplete"));
    incomplete["result"]["remaining_work"] = json!(["finish the repair"]);
    let mut timeout = failed(error(CODE));
    timeout["status"] = json!("timeout");
    for reply in [
        failed(json!({"code": CODE})),
        failed(json!({"code": CODE, "message": "  "})),
        failed(json!({"code": CODE, "message": 42})),
        failed(error("unresolved_policy_decision_error")),
        timeout,
        incomplete,
    ] {
        let (_, stored) = run(reply.clone(), "exit 0");
        assert_eq!(
            stored.state,
            JobRunState::Failed,
            "{reply}: {:?}",
            stored.steps
        );
        let message = stored
            .steps
            .last()
            .unwrap()
            .error_message
            .as_deref()
            .unwrap();
        assert!(
            message.contains("declared envelope status="),
            "{reply}: {message}"
        );
    }
    let (_, provider) = run(failed(error("provider_unavailable")), "exit 0");
    assert_eq!(provider.state, JobRunState::Held, "{:?}", provider.steps);
    assert_eq!(
        provider.steps.last().unwrap().error_code.as_deref(),
        Some("provider_unavailable")
    );

    let (_, nonzero) = run(failed(error(CODE)), "exit 1");
    assert_eq!(nonzero.state, JobRunState::Failed, "{:?}", nonzero.steps);
    let (_, auth_failure) = run(
        failed(error(CODE)),
        "echo 'OAuth session expired' >&2\nexit 1",
    );
    assert_eq!(
        auth_failure.state,
        JobRunState::Held,
        "{:?}",
        auth_failure.steps
    );
    assert_eq!(
        auth_failure.steps.last().unwrap().error_code.as_deref(),
        Some("provider_unavailable")
    );

    let (task, stored) = run(failed(error(CODE)), "exit 0");
    assert_eq!(stored.state, JobRunState::Held, "{:?}", stored.steps);
    assert_eq!(
        stored.steps.last().unwrap().error_code.as_deref(),
        Some("task_blocked_by_agent")
    );
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    assert!(
        history.iter().any(|entry| matches!(
            &entry.decision,
            Some(orbit_types::task::TaskDecision::AgentBlocked { blocker })
                if blocker.kind == CODE && blocker.evidence == EVIDENCE
        )),
        "{history:?}"
    );
    let state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &stored.run_id)
        .unwrap()
        .unwrap();
    let handoff = state.failure_activity_checkpoint.as_ref().unwrap();
    assert_eq!(handoff.failed_step_id, "implement_one");
    assert_eq!(handoff.output["decision"], "blocked_by_agent");
    assert_eq!(handoff.output["pr_created"], false);
    let worktree = state.pipeline_step_output("worktree").unwrap()["workspace_path"]
        .as_str()
        .unwrap();
    let worktree = std::path::Path::new(worktree);
    assert_eq!(git(worktree, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        git(worktree, &["status", "--short", "--", "candidate.txt"]),
        "?? candidate.txt"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("candidate.txt")).unwrap(),
        "partial candidate\n"
    );

    // The blocker comment points to the run. Its handoff retains the salvage route.
    let branch = handoff.output["branch"].as_str().unwrap().to_string();
    let worktree_text = worktree.display().to_string();
    let retained_worktree = worktree.canonicalize().unwrap();
    assert_eq!(handoff.output["worktree"], json!(retained_worktree));
    assert_eq!(handoff.output["blocker_kind"], CODE);
    let recovery = handoff.output["recovery"].as_str().unwrap();
    let retained_text = retained_worktree.to_str().unwrap();
    for expected in [
        retained_text.to_string(),
        "orbit task artifact put".to_string(),
        "orbit task requeue".to_string(),
        format!("git -C {retained_text} add -A -- <paths>"),
        format!("git -C {retained_text} diff --cached --binary HEAD"),
    ] {
        assert!(
            recovery.contains(&expected),
            "{expected} missing: {recovery}"
        );
    }
    let comment = task::get_task_comments(fx.runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .map(|comment| comment.message)
        .find(|message| message.starts_with("Delivery stopped because an agent reported a blocker"))
        .expect("the blocker comment");
    assert_eq!(comment.lines().count(), 1);
    assert!(comment.contains(&format!("orbit run show {} --json", stored.run_id)));
    assert!(!comment.contains("resume the run"), "{comment}");

    // The operator clears the blocker by returning the task to in-progress.
    // Resume stays refused and names the same worktree, branch and route. It
    // starts no run and leaves the candidate uncommitted and in place.
    let runs_before = orbit_core::app::run::list_job_runs(&fx.runtime, JobRunListParams::default())
        .unwrap()
        .len();
    task::update_task_as_human(
        &fx.runtime,
        &task,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:test".into(),
    )
    .unwrap();
    let Err(refusal) = orbit_core::app::run::submit_resume_run(
        &fx.runtime,
        &stored.run_id,
        Some("operator"),
        None,
    ) else {
        panic!("a run held by an agent blocker must not resume");
    };
    let message = match refusal {
        OrbitError::JobValidation(message) => message,
        other => panic!("{other:?}"),
    };
    for expected in [
        stored.run_id.clone(),
        worktree_text.clone(),
        branch.clone(),
        "agent's blocker".to_string(),
        "orbit task artifact put".to_string(),
        "orbit task requeue".to_string(),
        format!("git -C {worktree_text} add -A -- <paths>"),
        format!("git -C {worktree_text} diff --cached --binary HEAD"),
        "--discard-candidate".to_string(),
    ] {
        assert!(message.contains(&expected), "{expected} missing: {message}");
    }
    assert_eq!(
        orbit_core::app::run::show_job_run(&fx.runtime, &stored.run_id)
            .unwrap()
            .state,
        JobRunState::Held
    );
    assert_eq!(
        orbit_core::app::run::list_job_runs(&fx.runtime, JobRunListParams::default())
            .unwrap()
            .len(),
        runs_before,
        "the refused resume inserts no run"
    );
    assert_eq!(fx.status(&task), TaskStatus::InProgress);
    assert_eq!(
        git(worktree, &["status", "--short", "--", "candidate.txt"]),
        "?? candidate.txt"
    );

    // The recovery and refusal name `git -C <worktree> add -A -- <paths>` and
    // `git -C <worktree> diff --cached --binary HEAD`: run that staged-diff
    // shape with the concrete candidate path and check it captures the file.
    git(worktree, &["add", "-A", "--", "candidate.txt"]);
    let patch = git(worktree, &["diff", "--cached", "--binary", "HEAD"]);
    assert!(
        patch.contains("+++ b/candidate.txt") && patch.contains("+partial candidate"),
        "{patch}"
    );

    // The salvage route ends with a requeue. This test only checks the
    // refused half: the held run's owner (this test process) is still
    // running, so the requeue is refused and the task stays blocked with the
    // candidate in place.
    task::update_task_as_human(
        &fx.runtime,
        &task,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
        "human:test".into(),
    )
    .unwrap();
    let Err(error) = task::requeue_task_as_operator(
        &fx.runtime,
        &task,
        "blocker cleared; candidate saved",
        task::OperatorRequeueDisposition::Resume,
        None,
    ) else {
        panic!("requeue must wait while the held run's owner is still running");
    };
    let refusal = error.to_string();
    assert!(
        refusal.contains("has not conclusively stopped"),
        "{refusal}"
    );
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    assert_eq!(
        std::fs::read_to_string(worktree.join("candidate.txt")).unwrap(),
        "partial candidate\n"
    );
}
