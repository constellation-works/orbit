#[cfg(unix)]
use crate::app;
#[cfg(unix)]
use crate::app::run::read_run_definition_snapshot;
#[cfg(unix)]
use crate::app::run::record_run_trigger;
use crate::app::run::run_definition_snapshot_path;
#[cfg(unix)]
use crate::app::run::run_job_v2_from_yaml;
use crate::app::run::submit_automation_pipeline_run;
#[cfg(unix)]
use crate::app::run::submit_child_pipeline_run;
#[cfg(unix)]
use crate::app::run::submit_job_run;
#[cfg(unix)]
use crate::app::run::submit_pipeline_run;
#[cfg(unix)]
use crate::app::run::submit_resume_run;
#[cfg(unix)]
use crate::app::run::write_run_state;
use crate::app::task;
use crate::runtime::Run;

const SNAPSHOT_YAML: &str = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: snapshot_fixture\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: pinned_step\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n";

#[cfg(unix)]
fn test_runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().expect("create tempdir");
    let global_root = root.path().join("global");
    let workspace_root = root.path().join("repo").join(".orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime =
        crate::composition::from_roots(&global_root, &workspace_root).expect("build test runtime");
    (root, runtime)
}

#[cfg(unix)]
#[test]
fn definition_snapshot_refuses_external_internal_and_dangling_symlinks() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &definition_snapshot_refuses_external_internal_and_dangling_symlinks,
    )) {
        return;
    }
    let (root, runtime) = test_runtime();
    let dir = &runtime.base().paths().job_runs_dir;
    std::fs::create_dir_all(dir).unwrap();
    let outside = root.path().join("outside.yaml");
    let inside = dir.join("other.job.yaml");
    let missing = root.path().join("absent.yaml");
    std::fs::write(&outside, SNAPSHOT_YAML).unwrap();
    std::fs::write(&inside, SNAPSHOT_YAML).unwrap();
    let run_id = "snapshot_link";
    let path = run_definition_snapshot_path(dir, run_id).unwrap();

    for target in [&outside, &inside, &missing] {
        std::os::unix::fs::symlink(target, &path).unwrap();
        read_run_definition_snapshot(runtime.base(), run_id)
            .expect_err("a snapshot symlink must never supply a definition or catalog fallback");
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        std::fs::remove_file(&path).unwrap();
    }
    assert_eq!(std::fs::read_to_string(outside).unwrap(), SNAPSHOT_YAML);
    assert_eq!(std::fs::read_to_string(inside).unwrap(), SNAPSHOT_YAML);
    assert!(!missing.exists());
}

/// Audit failure injection needs the detached-worker seam and crate-private
/// child/automation entry points (unit-test admission criterion 2).
#[cfg(unix)]
#[test]
fn audit_failure_preserves_admitted_runs_and_submission_errors() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &audit_failure_preserves_admitted_runs_and_submission_errors,
    )) {
        return;
    }
    use chrono::Utc;
    use orbit_common::OrbitError;
    use orbit_types::workflow::{JobRunState, JobRunTrigger, PipelineState};
    use serde_json::json;

    use crate::app::run::tests::job::SubmissionAuditFault;
    use crate::app::run::{ChildPipelineAdmission, ChildSubmission};

    for entry in ["catalog", "direct", "automation", "child", "resume"] {
        for enabled in [true, false] {
            let fixture = SubmissionAuditFault::new("audit_fixture", enabled);
            let runtime = &fixture.runtime;
            let mut parent_run_id = None;
            let result = fixture.capture(|| match entry {
                "catalog" => {
                    submit_pipeline_run(runtime, "audit_fixture", json!({}), None, Some("operator"))
                }
                "direct" => submit_job_run(
                    runtime,
                    fixture.job_path.to_str().unwrap(),
                    json!({}),
                    Some("operator"),
                ),
                "automation" => submit_automation_pipeline_run(
                    runtime,
                    "audit_fixture",
                    json!({}),
                    "audit-retry",
                    JobRunTrigger::cli(),
                ),
                "child" => {
                    let parent = runtime
                        .stored()
                        .stores()
                        .jobs()
                        .insert_job_run(
                            "workspace_auto_pipeline",
                            1,
                            Utc::now(),
                            Some(json!({})),
                            None,
                        )
                        .unwrap();
                    runtime
                        .stored()
                        .stores()
                        .jobs()
                        .mark_job_run_running(&parent.run_id, Utc::now(), std::process::id())
                        .unwrap();
                    write_run_state(
                        runtime.stored(),
                        &parent.run_id,
                        &PipelineState::new(parent.run_id.clone(), parent.job_id, json!({})),
                    )
                    .unwrap();
                    parent_run_id = Some(parent.run_id.clone());
                    submit_child_pipeline_run(
                        runtime,
                        "audit_fixture",
                        json!({}),
                        None,
                        Some("operator"),
                        &ChildPipelineAdmission {
                            parent_run_id: parent.run_id,
                            parent_step_id: Some("dispatch".to_string()),
                            action: "invoke_and_wait".to_string(),
                            blocking: true,
                        },
                    )
                    .map(|child| match child {
                        ChildSubmission::Submitted(run) => run,
                        other => panic!("a live parent must admit its child: {other:?}"),
                    })
                }
                "resume" => {
                    let source = runtime
                        .stored()
                        .stores()
                        .jobs()
                        .insert_job_run("audit_fixture", 1, Utc::now(), Some(json!({})), None)
                        .unwrap();
                    runtime
                        .stored()
                        .stores()
                        .jobs()
                        .mark_job_run_running(&source.run_id, Utc::now(), std::process::id())
                        .unwrap();
                    runtime
                        .stored()
                        .stores()
                        .jobs()
                        .finalize_job_run(&source.run_id, JobRunState::Failed, Utc::now(), Some(0))
                        .unwrap();
                    submit_resume_run(runtime, &source.run_id, Some("operator"), None)
                }
                _ => unreachable!(),
            });
            if enabled {
                let result = result.unwrap_or_else(|error| {
                    panic!("{entry}: an audit failure must not hide the admitted run: {error}")
                });
                let run = runtime
                    .stored()
                    .stores()
                    .jobs()
                    .get_job_run(&result.run_id)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    run.job_id, "audit_fixture",
                    "{entry}: return the persisted run"
                );
                if let Some(parent) = parent_run_id {
                    let state = app::run::read_run_state(runtime.stored(), &parent)
                        .unwrap()
                        .unwrap();
                    assert!(
                        state
                            .child_dispatches
                            .iter()
                            .any(|child| child.child_run_id == result.run_id),
                        "a child dispatch must return the run already recorded by its parent"
                    );
                }
                fixture.assert_warning(Some(&result.run_id));
            } else {
                assert!(
                    matches!(result, Err(OrbitError::InvalidInput(_))),
                    "{entry}: preserve the original submission error: {result:?}"
                );
                fixture.assert_warning(None);
            }
        }
    }
}

/// SQLite busy-handler fault injection forces the competing checkpoint/control
/// commit at the trigger writer's lock acquisition (unit admission criterion 2).
#[cfg(unix)]
#[test]
fn trigger_recording_preserves_a_competing_checkpoint_and_drain_controls() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &trigger_recording_preserves_a_competing_checkpoint_and_drain_controls,
    )) {
        return;
    }
    use chrono::Utc;
    use orbit_types::workflow::{DrainAdmissionsStop, DrainCancelRequest, JobRunTrigger};
    use serde_json::json;
    use std::cell::RefCell;
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::time::Duration;

    type UnlockGate = (SyncSender<()>, Receiver<()>);
    thread_local! {
        static UNLOCK: RefCell<Option<UnlockGate>> = const { RefCell::new(None) };
    }

    let (_root, runtime) = test_runtime();
    let jobs = runtime.stored().stores().jobs();
    let orbit_store::contract::KeyedJobRunAdmission::Admitted(run) = jobs
        .insert_automation_job_run("trigger_fixture", json!({}), "action")
        .unwrap()
    else {
        panic!("fresh action must be admitted");
    };
    let mut expected = app::run::read_run_state(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    expected.next_step_index = 1;
    expected.step_outputs.insert(0, json!({"checkpoint": true}));
    expected.pull_drain.drain_admissions_stop = Some(DrainAdmissionsStop {
        actor: "operator".into(),
        reason: Some("stop admissions".into()),
        stopped_at: Utc::now(),
    });
    expected.pull_drain.drain_cancel = Some(DrainCancelRequest {
        actor: "operator".into(),
        source: "fixture".into(),
        reason: None,
        requested_at: Utc::now(),
    });

    let store = runtime.stored().sqlite_store().unwrap();
    let path = store
        .connection()
        .lock()
        .unwrap()
        .path()
        .unwrap()
        .to_owned();
    let mut competing = rusqlite::Connection::open(path).unwrap();
    let transaction = competing
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    transaction
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
            rusqlite::params![
                serde_json::to_string(&expected).unwrap(),
                runtime.base().workspace_id().unwrap(),
                run.run_id
            ],
        )
        .unwrap();
    let (waiting_tx, waiting_rx) = sync_channel(1);
    let (committed_tx, committed_rx) = sync_channel(1);
    store
        .connection()
        .lock()
        .unwrap()
        .busy_handler(Some(|_| {
            UNLOCK.with(|gate| {
                let Some((waiting, committed)) = gate.borrow_mut().take() else {
                    return false;
                };
                waiting.send(()).unwrap();
                committed.recv_timeout(Duration::from_secs(5)).is_ok()
            })
        }))
        .unwrap();
    let worker_runtime = runtime.clone();
    let run_id = run.run_id.clone();
    let writer = std::thread::spawn(move || {
        UNLOCK.with(|gate| *gate.borrow_mut() = Some((waiting_tx, committed_rx)));
        record_run_trigger(worker_runtime.stored(), &run_id, &JobRunTrigger::cli())
    });
    waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("trigger writer reached the competing transaction");
    transaction.commit().unwrap();
    committed_tx.send(()).unwrap();
    writer.join().unwrap().unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .busy_handler(None::<fn(i32) -> bool>)
        .unwrap();

    expected.trigger = Some(JobRunTrigger::cli());
    assert_eq!(
        app::run::read_run_state(runtime.stored(), &run.run_id).unwrap(),
        Some(expected),
        "trigger recording must preserve checkpoints and ORB-11283 operator controls committed before its write"
    );
}

/// A rejecting SQLite trigger detects even an otherwise identical state write
/// through the crate-private automation entry point (unit criterion 2).
#[cfg(unix)]
#[test]
fn repeated_automation_admission_preserves_pending_running_and_terminal_state() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &repeated_automation_admission_preserves_pending_running_and_terminal_state,
    )) {
        return;
    }
    use chrono::Utc;
    use orbit_types::workflow::{JobRunState, JobRunTrigger};
    use serde_json::json;

    let (_root, runtime) = test_runtime();
    let jobs_dir = runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(jobs_dir.join("snapshot_fixture.yaml"), SNAPSHOT_YAML).unwrap();
    crate::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let routine_trigger = JobRunTrigger::routine("snapshot", "2026-11-01T00:00:00Z");
    let admitted = submit_automation_pipeline_run(
        &runtime,
        "snapshot_fixture",
        json!({}),
        "action",
        routine_trigger.clone(),
    )
    .unwrap();
    let trigger = app::run::read_run_state(runtime.stored(), &admitted.run_id)
        .unwrap()
        .unwrap()
        .trigger
        .expect("new automation admission has a trigger");
    assert_eq!(trigger.kind, routine_trigger.kind);
    let actor = trigger.actor.expect("admission must persist its starter");
    assert_eq!(
        actor.actor_kind,
        orbit_types::identity::RecordActorKind::Routine
    );
    assert_eq!(actor.routine.as_deref(), Some("snapshot"));
    let jobs = runtime.stored().stores().jobs();
    let orbit_store::contract::KeyedJobRunAdmission::Admitted(run) = jobs
        .insert_automation_job_run("snapshot_fixture", json!({"guard": true}), "repeat-action")
        .unwrap()
    else {
        panic!("fresh action must be admitted");
    };
    // A live incumbent makes the harmless replacement workers benign
    // duplicate deliveries; they cannot race this fixture's lifecycle changes.
    jobs.claim_pending_job_run_owner(&run.run_id, std::process::id())
        .unwrap();
    let mut expected = app::run::read_run_state(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    expected.trigger = Some(JobRunTrigger::cli());
    expected.next_step_index = 1;
    expected.step_outputs.insert(0, json!({"checkpoint": true}));
    write_run_state(runtime.stored(), &run.run_id, &expected).unwrap();

    for state in [
        JobRunState::Pending,
        JobRunState::Running,
        JobRunState::Success,
    ] {
        match state {
            JobRunState::Running => {
                jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
                    .unwrap();
            }
            JobRunState::Success => {
                jobs.finalize_job_run(&run.run_id, state, Utc::now(), None)
                    .unwrap();
                // Finishing compacts the resume-only checkpoint; repeated
                // admission must then preserve the compacted state.
                expected.compact_for_terminal(state);
            }
            _ => {}
        }
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_pipeline_rewrite BEFORE UPDATE ON job_run_states \
             WHEN (SELECT json_extract(input_json, '$.guard') FROM job_runs \
                   WHERE workspace_id = OLD.workspace_id AND run_id = OLD.run_id) = 1 \
             BEGIN SELECT RAISE(ABORT, 'repeated admission rewrote pipeline state'); END;",
            )
            .unwrap();
        let repeated = submit_automation_pipeline_run(
            &runtime,
            "snapshot_fixture",
            json!({"guard": true}),
            "repeat-action",
            JobRunTrigger::child(),
        )
        .unwrap();
        assert_eq!(repeated.run_id, run.run_id);
        assert_eq!(jobs.get_job_run(&run.run_id).unwrap().unwrap().state, state);
        assert_eq!(
            app::run::read_run_state(runtime.stored(), &run.run_id).unwrap(),
            Some(expected.clone()),
            "repeated {state:?} admission must preserve the original trigger and every checkpoint"
        );
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER refuse_pipeline_rewrite;")
            .unwrap();
    }
    assert_eq!(jobs.list_job_runs("snapshot_fixture").unwrap().len(), 2);
}

/// SQLite trigger fault injection fails the first pipeline-state write after
/// the run row is committed, on every post-insert submission surface
/// (unit admission criterion 2: fault injection at a crate-private seam).
/// A failed submission must leave no pending run without a worker.
#[cfg(unix)]
#[test]
fn failure_after_run_insert_terminalizes_the_run_with_a_startup_diagnostic() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &failure_after_run_insert_terminalizes_the_run_with_a_startup_diagnostic,
    )) {
        return;
    }
    use orbit_common::OrbitError;
    use orbit_types::workflow::{JobRunState, JobRunTrigger};
    use serde_json::json;

    let (_root, runtime) = test_runtime();
    let jobs_dir = runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    let job_path = jobs_dir.join("snapshot_fixture.yaml");
    std::fs::write(&job_path, SNAPSHOT_YAML).unwrap();
    crate::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    // The admission transaction inserts the first state with the starter.
    // Fault its next write while the run is pending, after admission commits.
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_post_insert BEFORE UPDATE ON job_run_states
             WHEN (SELECT json_extract(input_json, '$.fail_after_insert') = 1 AND state = 'pending'
                   FROM job_runs WHERE workspace_id = NEW.workspace_id AND run_id = NEW.run_id)
             BEGIN SELECT RAISE(ABORT, 'injected post-insert failure'); END;",
        )
        .unwrap();
    let input = json!({"fail_after_insert": true});
    let jobs = runtime.stored().stores().jobs();

    let assert_terminalized = |entry: &str, error: OrbitError| {
        assert!(
            error.to_string().contains("injected post-insert failure"),
            "{entry}: the original error must be returned: {error}"
        );
        let runs = jobs.list_job_runs("snapshot_fixture").unwrap();
        assert_eq!(runs.len(), 1, "{entry}: exactly the one inserted run");
        let run = jobs.get_job_run(&runs[0].run_id).unwrap().unwrap();
        assert_eq!(
            run.state,
            JobRunState::Interrupted,
            "{entry}: the inserted run must not stay pending without a worker"
        );
        assert!(
            run.steps.iter().any(|step| step
                .error_message
                .as_deref()
                .is_some_and(|message| message.contains("injected post-insert failure"))),
            "{entry}: the terminal run must carry a startup-failure diagnostic: {:?}",
            run.steps
        );
        reset_runs(&runtime, &run.run_id);
    };
    // Each entry observes only its own run.
    fn reset_runs(runtime: &Run, run_id: &str) {
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute("DELETE FROM job_runs WHERE run_id = ?1", [run_id])
            .unwrap();
    }

    // Seed failure on the plain detached insert.
    let error = submit_pipeline_run(
        &runtime,
        "snapshot_fixture",
        input.clone(),
        None,
        Some("operator"),
    )
    .expect_err("seed failure must fail the submission");
    assert_terminalized("detached", error);

    // Trigger-recording failure on a freshly admitted automation run.
    let error = submit_automation_pipeline_run(
        &runtime,
        "snapshot_fixture",
        input.clone(),
        "fail-action",
        JobRunTrigger::cli(),
    )
    .expect_err("trigger recording failure must fail the submission");
    assert_terminalized("automation", error);

    // The foreground path inserts and seeds in this process, with no worker.
    let error = run_job_v2_from_yaml(&runtime, &job_path, input)
        .expect_err("seed failure must fail the foreground run");
    assert_terminalized("foreground", error);
}

/// [ORB-19485] A redrawn keyed resubmission never rewrites its task's crew
/// before it is refused (unit admission criterion 3: a fail-closed invariant
/// the public boundary reaches only through automation claims). A delivery
/// pipeline resolves an automation key only when the stored input matches
/// exactly, and admission stamps fresh timestamps into that input, so the
/// resubmission is refused as a changed key. The refusal must leave the task
/// as its admitted run left it.
#[test]
fn a_redrawn_keyed_resubmission_is_refused_without_rewriting_the_task_crew() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_redrawn_keyed_resubmission_is_refused_without_rewriting_the_task_crew,
    )) {
        return;
    }
    use orbit_types::task::TaskComplexity;
    use orbit_types::workflow::JobRunTrigger;
    use serde_json::json;

    use crate::app::task::TaskAddParams;

    let root = tempfile::tempdir().expect("create tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).expect("create global root");
    std::fs::create_dir_all(&workspace).expect("create workspace root");
    let crews = "[crews.sol]\nprovider = \"codex\"\nmodel = \"sol-model\"\n\n\
                 [crews.luna]\nprovider = \"codex\"\nmodel = \"luna-model\"\n";
    let write_pool = |pool: &str| {
        std::fs::write(
            workspace.join("config.toml"),
            format!("[workflow]\ndefault_crew = \"sol\"\n{pool}\n{crews}"),
        )
        .expect("write crew config");
    };
    let jobs_dir = global.join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).expect("create job catalog");
    std::fs::write(
        jobs_dir.join("task_local_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_local_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .expect("write delivery job");
    crate::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);

    write_pool("medium_complexity_crews = [\"luna\"]");
    let runtime = crate::composition::from_roots(&global, &workspace).expect("build runtime");
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Keyed delivery crew fixture".into(),
            complexity: TaskComplexity::Medium,
            status: Some(orbit_types::task::TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add task")
    .id;
    let keyed = |runtime: &Run| {
        submit_automation_pipeline_run(
            runtime,
            "task_local_pipeline",
            json!({ "task_id": task }),
            "delivery-key",
            JobRunTrigger::cli(),
        )
    };
    let crew_of = |runtime: &Run| {
        let task = task::get_task(runtime.stored(), &task).expect("read task");
        (task.crew, task.crew_source)
    };
    let assigned = |runtime: &Run| {
        task::get_task_history(runtime.stored(), &task)
            .expect("read task history")
            .iter()
            .filter(|entry| entry.event == "crew_assigned")
            .count()
    };

    keyed(&runtime).expect("admit keyed delivery");
    assert_eq!(
        crew_of(&runtime),
        (Some("luna".into()), Some("pool:medium".into()))
    );
    let assigned_before = assigned(&runtime);

    // The pool now draws sol, which the admitted run did not record.
    write_pool("medium_complexity_crews = [\"sol\"]");
    let runtime = crate::composition::from_roots(&global, &workspace).expect("build runtime");
    let error = keyed(&runtime).expect_err("a redrawn resubmission is refused");
    assert!(error.to_string().contains("key input changed"), "{error}");
    assert_eq!(
        crew_of(&runtime),
        (Some("luna".into()), Some("pool:medium".into()))
    );
    assert_eq!(assigned(&runtime), assigned_before);
}
