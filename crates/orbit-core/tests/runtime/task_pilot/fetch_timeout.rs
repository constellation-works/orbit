//! End-to-end pilot regression checks for bounded source-inspection fetch
//! timeouts: a 120s copy timeout holds the pilot run and releases its slot and
//! member for later admission, while an invalid revision remains permanent.

use orbit_common::process::shell::quote_posix_arg;
use orbit_common::test_env::scoped;
use orbit_core::app::task;
use orbit_engine::test_support::with_source_inspection_fetch_deadline;
use orbit_store::contract::RUN_DEFERRED_SURFACE;
use orbit_types::resource::ExecutorResource;
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{
    ChildDispatch, ExecutorSandboxKind, SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration as StdDuration;

use super::*;

fn real_git_path() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn set_fetch_delay(stub_dir: &Path, seconds: u64) {
    fs::write(stub_dir.join("fetch-delay"), seconds.to_string()).unwrap();
}

fn pilot_events(
    workspace: &Workspace,
    run: &orbit_types::workflow::JobRun,
) -> Vec<V2AuditEventKind> {
    orbit_core::runtime::list_v2_audit_events(
        workspace.runtime.stored(),
        orbit_store::V2AuditEventFilter {
            workspace_id: workspace.runtime.base().workspace_id().unwrap(),
            run_id: Some(run.run_id.clone()),
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .map(|row| {
        serde_json::from_str::<V2AuditEvent>(&row.payload_json)
            .unwrap()
            .kind
    })
    .collect()
}

fn source_inspection_fetch_timeout_holds_pilot_for_retry() {
    let stub_dir = tempfile::TempDir::new().unwrap();
    let delay = stub_dir.path().join("fetch-delay");
    set_fetch_delay(stub_dir.path(), 0);
    let git_path = quote_posix_arg(&real_git_path().display().to_string());
    let delay_arg = quote_posix_arg(&delay.display().to_string());
    write_executable(
        &stub_dir.path().join("git"),
        &format!(
            concat!(
                "#!/bin/sh\n",
                "case \" $* \" in\n",
                "  *\" fetch \"*) sleep \"$(cat {delay_arg})\" ;;\n",
                "esac\n",
                "exec {git_path} \"$@\"\n",
            ),
            delay_arg = delay_arg,
            git_path = git_path,
        ),
    );
    let mut paths = vec![stub_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let stub_path = std::env::join_paths(paths).unwrap();
    let _path_guard = scoped([("PATH", Some(stub_path.to_str().unwrap()))]);

    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let task = workspace.task("inspect README under fetch timeout");

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let provider_parent = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(provider_parent).unwrap();
    let provider_root = tempfile::tempdir_in(provider_parent).unwrap();
    let provider = provider_root.path().join("codex");
    let provider_calls = provider_root.path().join("provider-calls");
    let payload = json!({
        "schemaVersion": 1, "status": "success", "error": null,
        "result": {
            "partition_index": 0,
            "observed_revision": workspace.object("HEAD"),
            "observed_tree": workspace.object("HEAD^{tree}"),
            "task_ids": [task.id],
            "tasks": [{
                "task_id": task.id,
                "context_files_after": ["file:README.md"],
                "disposition": "selectors",
                "recommended_crew": "fixture",
                "recommended_complexity": "low",
                "confidence": "high",
                "assessment_rationale": "README.md contains the affected material.",
                "validation_approach": "Inspect the persisted scope.",
                "evidence_gaps": [],
                "reassessment_triggers": [],
                "blocked_by": [],
                "adr_conflicts": [],
                "utility_warnings": [],
                "surface_warnings": [],
                "duplicate_of": null,
                "already_landed": null
            }]
        }
    });
    write_executable(
        &provider,
        &format!(
            "#!/bin/sh\nprintf x >> '{}'\n/bin/cat >/dev/null\n/bin/cat <<'PAYLOAD'\n{payload}\nPAYLOAD\n",
            provider_calls.display()
        ),
    );
    let mut executor: ExecutorResource =
        serde_yaml::from_str(&fs::read_to_string(assets.join("executors/codex.yaml")).unwrap())
            .unwrap();
    executor.spec.command = Some(provider.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    workspace
        .runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    mixed_crews::install_routine(&workspace);
    let routine = pilot_routine();
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let (run_id, _) = mixed_crews::claimed_preparation_run(&workspace, &[&task]);

    // 1. Inject a bounded fetch timeout in a worker child so the owner
    //    process exits when held, without waiting 120s.
    set_fetch_delay(stub_dir.path(), 10);
    let worker = "task_pilot::fetch_timeout::fetch_timeout_fixture_worker";
    orbit_common::test_env::assert_child_test_exists(worker);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", worker, "--nocapture"])
        .env(
            "ORBIT_TEST_FETCH_TIMEOUT_GLOBAL",
            workspace.runtime.base().global_root(),
        )
        .env(
            "ORBIT_TEST_FETCH_TIMEOUT_WORKSPACE",
            workspace.repo.join(".orbit"),
        )
        .env("ORBIT_TEST_FETCH_TIMEOUT_RUN", &run_id);
    let child = orbit_common::test_env::run_child_test(&mut command, worker, workspace.root.path());
    orbit_common::test_env::assert_child_test_passed(
        worker,
        child.status,
        &child.stdout,
        &child.stderr,
    );

    let held = orbit_core::app::run::show_job_run(&workspace.runtime, &run_id).unwrap();
    assert_eq!(held.state, JobRunState::Held, "{:?}", held.steps);
    let diagnostic = held.steps.last().expect("held pilot diagnostic");
    assert_eq!(diagnostic.state, JobRunState::Held);
    assert_eq!(
        diagnostic.error_code.as_deref(),
        Some(SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE)
    );
    let message = diagnostic.error_message.as_deref().unwrap();
    assert!(
        message.contains("process timed out") && message.contains("fetch"),
        "{message}"
    );
    assert!(
        !provider_calls.exists(),
        "provider must not start when source-inspection fetch times out"
    );
    let held_events = pilot_events(&workspace, &held);
    assert!(held_events.iter().any(|event| matches!(
        event,
        V2AuditEventKind::WorkerState { step_id, state, .. }
            if step_id == "pilot" && state == "held"
    )));
    assert!(held_events.iter().any(|event| matches!(
        event,
        V2AuditEventKind::RunFinished { outcome, .. } if outcome == "held"
    )));
    let deferred = orbit_core::app::audit::audit_failure_incidents(
        workspace.runtime.stored(),
        &orbit_store::contract::FailureIncidentQuery::default(),
    )
    .unwrap()
    .incidents
    .into_iter()
    .filter(|incident| {
        incident.surface == RUN_DEFERRED_SURFACE && incident.run_ids.contains(&run_id)
    })
    .map(|incident| incident.class)
    .collect::<Vec<_>>();
    assert_eq!(deferred, [orbit_store::contract::FailureClass::Deferred]);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Proposed
    );

    // 2. Drain approval coordination treats the held child as task-independent
    //    (does not mark `task_pilot_unresolved` and keeps the task selectable).
    let drain_task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "another proposal ready for a pilot".into(),
            description: "Prepare the README change.".into(),
            acceptance_criteria: vec!["The README change is in place.".into()],
            plan: "Edit README.md.".into(),
            context_files: vec!["file:README.md".into()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let drain = workspace
        .jobs
        .insert_job_run("workspace_auto_pipeline", 1, now, None, None)
        .unwrap();
    let mut drain_state = PipelineState::new(drain.run_id.clone(), drain.job_id, json!({}));
    drain_state.record_child_dispatch(ChildDispatch::submitted(
        run_id.clone(),
        "task_pilot_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        now,
    ));
    orbit_core::app::run::write_run_state(workspace.runtime.stored(), &drain.run_id, &drain_state)
        .unwrap();
    let recorded = workspace.action("record_proposed_approvals", json!({"run_id": drain.run_id}));
    assert_eq!(recorded["pilots"][0]["status"], "held");
    assert!(
        task::get_task_history(workspace.runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != "task_pilot_unresolved")
    );
    let selected = workspace.action(
        "select_proposed_approvals",
        json!({"run_id": drain.run_id, "approve_proposed": true}),
    );
    let selected_ids = selected["task_ids"].as_array().unwrap();
    assert!(
        selected_ids.iter().any(|id| id == &drain_task.id),
        "drain must keep candidates eligible after a held fetch timeout: {selected}"
    );

    let run_explicit_pilot = |input: Value| {
        let retry_run = workspace
            .jobs
            .insert_job_run(
                "task_pilot_pipeline",
                1,
                Utc::now(),
                Some(input.clone()),
                None,
            )
            .unwrap();
        orbit_core::app::run::write_run_state(
            workspace.runtime.stored(),
            &retry_run.run_id,
            &PipelineState::new(retry_run.run_id.clone(), retry_run.job_id, input),
        )
        .unwrap();
        let _ = orbit_core::app::run::execute_pipeline_run_worker(
            &workspace.runtime,
            &retry_run.run_id,
        );
        orbit_core::app::run::show_job_run(&workspace.runtime, &retry_run.run_id).unwrap()
    };

    // 3. Routine evaluation releases the held attempt without burning a failure
    //    record, keeps the task eligible, and once the fetch recovers, a fresh
    //    admission reuses the slot and succeeds.
    set_fetch_delay(stub_dir.path(), 0);
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(1),
    )
    .unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.active.is_none(), "{:?}", members.active);
    assert!(members.failed.is_empty(), "{:?}", members.failed);
    assert!(members.pending.contains_key(&task.id));
    let due = evaluate_routine(
        &workspace.runtime,
        &routine,
        true,
        now + Duration::minutes(4),
    )
    .unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert!(
        due.batch
            .iter()
            .any(|member| member.task_ids.contains(&task.id)),
        "{due:?}"
    );
    let succeeded = run_explicit_pilot(json!({
        "task_ids": [task.id],
        "workspace_path": workspace.repo,
        "base_branch": "main",
    }));
    assert_ne!(succeeded.run_id, run_id);
    assert_eq!(
        succeeded.state,
        JobRunState::Success,
        "{:?}",
        succeeded.steps
    );
    assert!(
        provider_calls.exists(),
        "recovered retry must launch provider"
    );

    // 4. A permanent invalid revision stays a failed refusal, not a hold.
    let invalid = run_explicit_pilot(json!({
        "task_ids": [task.id],
        "workspace_path": workspace.repo,
        "base_branch": "main",
        "source_revision": "abcdef0",
    }));
    assert_eq!(invalid.state, JobRunState::Failed, "{:?}", invalid.steps);
}

#[test]
#[ignore = "entry point for the scheduled fetch timeout fixture worker"]
fn fetch_timeout_fixture_worker() {
    let global = std::env::var_os("ORBIT_TEST_FETCH_TIMEOUT_GLOBAL").unwrap();
    let workspace = std::env::var_os("ORBIT_TEST_FETCH_TIMEOUT_WORKSPACE").unwrap();
    let run_id = std::env::var("ORBIT_TEST_FETCH_TIMEOUT_RUN").unwrap();
    let runtime = runtime_at(Path::new(&global), Path::new(&workspace));
    with_source_inspection_fetch_deadline(StdDuration::from_millis(200), || {
        let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run_id);
    });
}

crate::scenario_table!(
    pilot_fetch_timeout_scenarios,
    source_inspection_fetch_timeout_holds_pilot_for_retry,
);
