use orbit_core::app::task;
use orbit_types::resource::ExecutorResource;
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::GIT_OBJECT_LINK_ESCAPE_ERROR_CODE;
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{ChildDispatch, ExecutorSandboxKind, JobRun};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

use super::*;

fn git_object_link_escape_holds_the_pilot_until_the_operator_repairs_it() {
    let workspace = Workspace::new_for_broker_socket();
    workspace.install_pilot_job();
    let task = workspace.task("inspect README");
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    // The bwrap sandbox mounts a fresh /dev and a private /tmp, and the bulk
    // write root may be /dev/shm, so the provider lives under the target dir.
    let provider_parent = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(provider_parent).unwrap();
    let provider_root = tempfile::tempdir_in(provider_parent).unwrap();
    let provider = provider_root.path().join("codex");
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
    fs::write(
        &provider,
        format!("#!/bin/sh\n/bin/cat >/dev/null\n/bin/cat <<'PAYLOAD'\n{payload}\nPAYLOAD\n"),
    )
    .unwrap();
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
    let mut executor: ExecutorResource =
        serde_yaml::from_str(&fs::read_to_string(assets.join("executors/codex.yaml")).unwrap())
            .unwrap();
    executor.spec.command = Some(provider.display().to_string());
    executor.spec.sandbox = Some(if cfg!(target_os = "linux") {
        ExecutorSandboxKind::LinuxBwrap
    } else {
        ExecutorSandboxKind::MacosSandboxExec
    });
    // The fake provider can answer on hosts without a usable OS sandbox.
    // The real Git protection scan still runs before any fallback decision.
    executor.spec.allow_fallback = true;
    workspace
        .runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let run_worker = |run_id: &str| {
        let _ = orbit_core::app::run::execute_pipeline_run_worker(&workspace.runtime, run_id);
        orbit_core::app::run::show_job_run(&workspace.runtime, run_id).unwrap()
    };
    let run_explicit_pilot = || {
        let input =
            json!({"task_ids": [task.id], "workspace_path": workspace.repo, "base_branch": "main"});
        let run = workspace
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
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id, input),
        )
        .unwrap();
        run_worker(&run.run_id)
    };
    mixed_crews::install_routine(&workspace);
    let routine = pilot_routine();
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let (run_id, _) = mixed_crews::claimed_preparation_run(&workspace, &[&task]);
    let object_id = workspace.object("HEAD:README.md");
    let git_dir = workspace.repo.join(".git");
    let head = fs::read(git_dir.join("HEAD")).unwrap();
    let index = fs::read(git_dir.join("index")).unwrap();
    let object = git_dir
        .join("objects")
        .join(&object_id[..2])
        .join(&object_id[2..]);
    let bytes = fs::read(&object).unwrap();
    let outside = workspace.root.path().join("outside-object");
    fs::hard_link(&object, &outside).unwrap();
    let inode = fs::metadata(&object).unwrap().ino();

    let worker = "task_pilot::git_protection::held_pilot_fixture_worker";
    orbit_common::test_env::assert_child_test_exists(worker);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", worker, "--nocapture"])
        .env(
            "ORBIT_TEST_GIT_HOLD_GLOBAL",
            workspace.runtime.base().global_root(),
        )
        .env(
            "ORBIT_TEST_GIT_HOLD_WORKSPACE",
            workspace.repo.join(".orbit"),
        )
        .env("ORBIT_TEST_GIT_HOLD_RUN", &run_id);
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
    assert_eq!(
        diagnostic.error_code.as_deref(),
        Some(GIT_OBJECT_LINK_ESCAPE_ERROR_CODE)
    );
    let message = diagnostic.error_message.as_deref().unwrap();
    assert!(
        message.contains(&object_id[2..]) && message.contains("--no-hardlinks"),
        "{message}"
    );
    let held_events = pilot_events(&workspace, &held);
    assert_no_provider(&held_events);
    assert!(held_events.iter().any(|event| matches!(
        event,
        V2AuditEventKind::WorkerState { step_id, state, .. }
            if step_id == "pilot" && state == "held"
    )));
    assert!(held_events.iter().any(|event| matches!(
        event,
        V2AuditEventKind::RunFinished { outcome, .. } if outcome == "held"
    )));
    for path in [&object, &outside] {
        let metadata = fs::metadata(path).unwrap();
        assert_eq!(metadata.ino(), inode);
        assert_eq!(metadata.nlink(), 2);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(fs::read(git_dir.join("HEAD")).unwrap(), head);
    assert_eq!(fs::read(git_dir.join("index")).unwrap(), index);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Proposed
    );

    // Even after the original retry deadline, the scheduler waits on the
    // held run without consuming an attempt or retiring the task as failed.
    let later = now + Duration::hours(2);
    evaluate_routine(&workspace.runtime, &routine, false, later).unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.failed.is_empty());
    let active = members.active.unwrap();
    assert_eq!(active.action_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(active.attempt, 1);

    // The drain's result reader consumes the same durable child outcome.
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
    assert!(recorded["held"].as_array().unwrap().iter().any(|entry| {
        entry["task_id"] == drain_task.id && entry["reason"] == GIT_OBJECT_LINK_ESCAPE_ERROR_CODE
    }));
    assert_eq!(recorded["pilots"][0]["status"], "held");
    assert!(
        task::get_task_history(workspace.runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .all(|entry| { entry.event != "task_pilot_unresolved" })
    );

    // A scan that stops on another refusal never reaches the escape, so it is
    // no clearance: the hold stays and the drain keeps its candidates held.
    let masking = git_dir.join("fixture-masking-symlink");
    symlink(&object, &masking).unwrap();
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        later + Duration::seconds(30),
    )
    .unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.failed.is_empty());
    assert_eq!(
        members.active.unwrap().action_id.as_deref(),
        Some(run_id.as_str())
    );
    let masked = workspace.action(
        "select_proposed_approvals",
        json!({"run_id": drain.run_id, "approve_proposed": true}),
    );
    assert_eq!(masked["task_ids"], json!([]));
    fs::remove_file(&masking).unwrap();

    fs::remove_file(&outside).unwrap();
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        later + Duration::minutes(1),
    )
    .unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.active.is_none());
    assert!(members.failed.is_empty());
    assert!(members.pending.contains_key(&task.id));
    let selected = workspace.action(
        "select_proposed_approvals",
        json!({"run_id": drain.run_id, "approve_proposed": true}),
    );
    assert_eq!(selected["task_ids"], json!([drain_task.id]));

    let unrelated = git_dir.join("fixture-symlink");
    symlink(&object, &unrelated).unwrap();
    let denied = run_explicit_pilot();
    assert_eq!(denied.state, JobRunState::Failed, "{:?}", denied.steps);
    let diagnostic = denied.steps.last().expect("failed pilot diagnostic");
    assert_ne!(
        diagnostic.error_code.as_deref(),
        Some(GIT_OBJECT_LINK_ESCAPE_ERROR_CODE)
    );
    assert!(
        diagnostic
            .error_message
            .as_deref()
            .unwrap()
            .contains("fixture-symlink")
    );
    assert_no_provider(&pilot_events(&workspace, &denied));
    assert_eq!(fs::read_link(&unrelated).unwrap(), object);

    fs::remove_file(&unrelated).unwrap();
    let admitted = run_explicit_pilot();
    assert_eq!(admitted.state, JobRunState::Success, "{:?}", admitted.steps);
    assert!(
        pilot_events(&workspace, &admitted)
            .iter()
            .any(|event| matches!(
                event,
                V2AuditEventKind::CliInvocationProcess { provider, .. } if provider == "codex"
            ))
    );
}

#[test]
#[ignore = "entry point for the scheduled Git protection fixture worker"]
fn held_pilot_fixture_worker() {
    let global = std::env::var_os("ORBIT_TEST_GIT_HOLD_GLOBAL").unwrap();
    let workspace = std::env::var_os("ORBIT_TEST_GIT_HOLD_WORKSPACE").unwrap();
    let run_id = std::env::var("ORBIT_TEST_GIT_HOLD_RUN").unwrap();
    let runtime = runtime_at(Path::new(&global), Path::new(&workspace));
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run_id);
}

fn pilot_events(workspace: &Workspace, run: &JobRun) -> Vec<V2AuditEventKind> {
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

fn assert_no_provider(events: &[V2AuditEventKind]) {
    assert!(events.iter().all(|event| {
        !matches!(
            event,
            V2AuditEventKind::CliInvocationStarted { .. }
                | V2AuditEventKind::CliInvocationProcess { .. }
        )
    }));
}

crate::scenario_table!(
    pilot_git_protection_scenarios,
    git_object_link_escape_holds_the_pilot_until_the_operator_repairs_it,
);
