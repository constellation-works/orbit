//! [ORB-20157] Jobs with `auto-task:` steps through the public runtime: a
//! disabled definition loads and explains with its targets resolved and
//! cannot be submitted, so no run is recorded and no task is minted; an
//! ill-typed one is refused at load. [ORB-20237] Such a job declares
//! `schemaVersion: 3`, which survives load and explain even when none of its
//! fields remain; any of the fields under `schemaVersion: 2`, even null, is
//! refused. [ORB-20158] An enabled one loads.

#[path = "auto_task_reuse.rs"]
mod reuse;
#[path = "auto_task_shared_completion.rs"]
mod shared_completion;

use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::test_support::impl_test_host;
use orbit_types::task::{TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::{AutoTaskSchedule, AutoTaskTemplate, DedupePolicy};
use serde_json::{Value, json};

const READINESS: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  expire_when: \"now >= job.started_at + duration('24h')\"
  steps:
    - id: qa
      target: auto-task:full-qa-sweep
      wait_until: board.empty
      require_result: release-readiness/v1
      reuse_when: \"result.status == 'passed' && result.revision == job.source_revision\"
    - id: security
      target: auto-task:security-review
      when: '{{ input.security }}'
      wait_until: \"self.prev.status == 'done' && board.empty\"
      expire_when: \"now >= self.wait_started_at + duration('8h')\"
";

/// An auto-task step nested in a parallel branch.
const NESTED_READINESS: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  expire_when: \"now >= job.started_at + duration('24h')\"
  steps:
    - id: checks
      parallel:
        join: { mode: all }
        branches:
          - id: qa
            target: auto-task:full-qa-sweep
            wait_until: board.empty
          - id: lint
            target: activity:agent_assess_diff
";

/// A schemaVersion 3 job with no auto-task field left.
const ORDINARY_V3: &str = "\
schemaVersion: 3
kind: Job
metadata:
  name: release-readiness
spec:
  state: disabled
  steps:
    - id: only
      target: activity:agent_assess_diff
";

fn runtime_with_job(name: &str, yaml: &str) -> OrbitRuntime {
    let runtime = orbit_core::composition::in_memory().unwrap();
    let jobs_dir = runtime.paths().jobs_dir.clone();
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(jobs_dir.join(format!("{name}.yaml")), yaml).unwrap();
    runtime
}

fn add_auto_task(runtime: &OrbitRuntime, name: &str) {
    orbit_core::app::auto_task::auto_task_add(
        runtime.run(),
        AutoTaskAddParams {
            name: name.into(),
            description: "Full QA sweep".into(),
            schedule: AutoTaskSchedule::every_minutes(60),
            template: AutoTaskTemplate {
                title: "Full QA sweep".into(),
                description: "Sweep".into(),
                acceptance_criteria: vec!["Report findings".into()],
                task_type: TaskType::Chore,
                tags: Vec::new(),
                required_tools: Vec::new(),
                context_files: Vec::new(),
                priority: TaskPriority::Medium,
                complexity: None,
                crew: None,
                status: TaskStatus::Backlog,
            },
            dedupe: DedupePolicy::SkipIfOpen,
        },
    )
    .unwrap();
}

fn a_disabled_auto_task_job_loads_explains_and_is_not_submitted() {
    let runtime = runtime_with_job("release-readiness", READINESS);
    add_auto_task(&runtime, "full-qa-sweep");
    let tasks_before = task::list_tasks(runtime.stored()).unwrap().len();

    let entry =
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness").unwrap();
    assert_eq!(entry.spec.auto_task_steps().len(), 2);
    assert_eq!(
        orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
        3
    );

    let report = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.automation.explain",
        json!({"definition": "job:release-readiness"}),
    )
    .unwrap();
    assert_eq!(report["definition"]["kind"], "job");
    assert_eq!(report["state"], "disabled");
    assert_eq!(report["schema_version"], 3);
    assert_eq!(report["expire_when"]["bound"], "after_start");
    assert_eq!(report["expire_when"]["after_start_seconds"], 24 * 3600);
    assert_eq!(report["pinned_revision"]["pinned"], true);
    assert_eq!(report["runtime"]["executable"], true);
    let steps = report["steps"].as_array().unwrap();
    let qa = &steps[0];
    assert_eq!(qa["target"]["auto_task"], "full-qa-sweep");
    assert_eq!(qa["target"]["resolution"], "resolved");
    assert_eq!(qa["target"]["admission_guard"]["kind"], "none");
    assert_eq!(
        qa["target"]["definition_digest"].as_str().map(str::len),
        Some(64),
        "the resolved definition is frozen by digest: {qa}"
    );
    assert_eq!(qa["require_result"], "release-readiness/v1");
    assert_eq!(qa["reads"]["board"], json!(["empty"]));
    assert_eq!(qa["status"], "not_evaluated");
    assert!(qa.get("prev").is_none(), "a first step has no self.prev");
    let security = &steps[1];
    assert_eq!(security["prev"], "qa");
    assert_eq!(security["when"], "{{ input.security }}");
    assert_eq!(
        security["target"]["resolution"], "missing",
        "an undefined target is reported, not resolved: {security}"
    );
    assert_eq!(
        security["expire_when"],
        "now >= self.wait_started_at + duration('8h')"
    );

    orbit_core::app::run::submit_job_run(runtime.run(), "release-readiness", json!({}), None)
        .expect_err("a disabled job must not be submitted");
    assert!(
        orbit_core::app::run::list_job_runs(runtime.run(), JobRunListParams::default())
            .unwrap()
            .is_empty(),
        "a refused submission must record no run"
    );
    assert_eq!(
        task::list_tasks(runtime.stored()).unwrap().len(),
        tasks_before,
        "explain and a refused submission mint no task"
    );
}

/// Each case changes one thing in a specimen that loads.
fn ill_typed_auto_task_jobs_do_not_load() {
    for (case, yaml) in [
        ("nested", NESTED_READINESS.to_string()),
        (
            "enabled",
            READINESS.replace("state: disabled", "state: enabled"),
        ),
    ] {
        assert!(
            orbit_core::app::run::show_job_catalog_entry(
                runtime_with_job("release-readiness", &yaml).host(),
                "release-readiness"
            )
            .is_ok(),
            "{case}: the specimen loads under schemaVersion 3"
        );
    }
    for (case, yaml) in [
        (
            "forward reference",
            READINESS.replace(
                "wait_until: board.empty",
                "wait_until: \"steps['security'].status == 'done'\"",
            ),
        ),
        (
            "unbounded",
            READINESS.replace(
                "expire_when: \"now >= job.started_at + duration('24h')\"",
                "expire_when: \"now >= job.started_at + duration('200h')\"",
            ),
        ),
        (
            "unknown step key",
            READINESS.replace("require_result:", "require_results:"),
        ),
        (
            "auto-task fields hidden in schemaVersion 2",
            READINESS.replace("schemaVersion: 3", "schemaVersion: 2"),
        ),
        (
            "nested auto-task fields hidden in schemaVersion 2",
            NESTED_READINESS.replace("schemaVersion: 3", "schemaVersion: 2"),
        ),
        (
            "null step wait field in schemaVersion 2",
            ORDINARY_V3.replace("schemaVersion: 3", "schemaVersion: 2")
                + "      wait_until: null\n",
        ),
        (
            "null job expiry in schemaVersion 2",
            ORDINARY_V3
                .replace("schemaVersion: 3", "schemaVersion: 2")
                .replace("state: disabled", "state: disabled\n  expire_when: null"),
        ),
    ] {
        let runtime = runtime_with_job("release-readiness", &yaml);
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness")
            .expect_err(case);
        let listed = orbit_core::app::run::list_job_catalog_with_last_run(
            runtime.host(),
            true,
            orbit_core::app::run::JobCatalogFilter::All,
        )
        .unwrap();
        assert!(
            listed
                .iter()
                .all(|(entry, _)| entry.job_id != "release-readiness"),
            "{case}: a refused job must not be listed"
        );
        let explained = orbit_core::adapter::tool_execution::run_tool(
            runtime.run(),
            "orbit.automation.explain",
            json!({"definition": "job:release-readiness"}),
        )
        .map(|value: Value| value.to_string());
        assert!(explained.is_err(), "{case}: explained a refused job");
    }
}

/// The declared version, not the remaining fields, is reported: a
/// schemaVersion 3 job whose fields are gone or null keeps it, and only an
/// explicit downgrade to 2 makes it ordinary.
fn a_schema_version_3_job_keeps_its_version_without_its_fields() {
    for (case, yaml) in [
        ("no auto-task field", ORDINARY_V3.to_string()),
        (
            "a null step wait field",
            ORDINARY_V3.to_string() + "      wait_until: null\n",
        ),
    ] {
        let runtime = runtime_with_job("release-readiness", &yaml);
        let entry =
            orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness")
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(
            orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
            3,
            "{case}"
        );
    }

    let runtime = runtime_with_job(
        "release-readiness",
        &ORDINARY_V3.replace("schemaVersion: 3", "schemaVersion: 2"),
    );
    let entry =
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "release-readiness").unwrap();
    assert!(!entry.spec.is_auto_task_job(), "the downgrade is ordinary");
    assert_eq!(
        orbit_core::app::run::job_catalog_to_json_with_last_run(&entry, None)["schema_version"],
        2
    );
}

// Exercise the owner's observation and engine settlement together, with the
// child already complete when the parked run resumes.
fn receipts_respect_step_expiry_after_downtime() {
    use chrono::{Duration, Utc};
    use orbit_core::app::task::TaskAddParams;
    use orbit_engine::{V2AuditWriter, execute_job_with_resume};
    use orbit_types::workflow::{
        AUTO_TASK_CHECKPOINT_VERSION, AutoTaskRunCheckpoint, AutoTaskStepRecord,
        AutoTaskStepStatus, PipelineState,
    };

    struct ReceiptHost<'a> {
        runtime: &'a OrbitRuntime,
        backdate_hours: i64,
    }

    impl_test_host! { impl Dispatch for ReceiptHost<'_> {} }

    impl_test_host! { impl HostEnvironment for ReceiptHost<'_> {} }

    impl_test_host! { impl RuntimeHostRunSettings for ReceiptHost<'_> {} }

    impl_test_host! { impl RunLifecycle for ReceiptHost<'_> {} }

    impl_test_host! {
        impl Recovery for ReceiptHost<'_> {
            fn observe_auto_task_step(
                &self,
                run: &str,
                request: &orbit_engine::AutoTaskStepRequest,
            ) -> Result<orbit_engine::AutoTaskObservation, orbit_engine::DispatchError> {
                let mut observation = orbit_engine::Recovery::observe_auto_task_step(
                    &orbit_core::test_support::EngineHost::new(self.runtime.run()),
                    run,
                    request,
                )?;
                if let Some(receipt) = &mut observation.receipt {
                    receipt.settled_at -= Duration::hours(self.backdate_hours);
                }
                Ok(observation)
            }

            fn checkpoint_auto_task_step(
                &self,
                run: &str,
                step: &str,
                record: &AutoTaskStepRecord,
            ) -> Result<(), orbit_engine::DispatchError> {
                orbit_engine::Recovery::checkpoint_auto_task_step(
                    &orbit_core::test_support::EngineHost::new(self.runtime.run()),
                    run,
                    step,
                    record,
                )
            }
        }
    }

    impl_test_host! { impl ReviewGate for ReceiptHost<'_> {} }

    impl_test_host! {
        impl RuntimeHostProcessEnvironment for ReceiptHost<'_> {}
    }
    for (expiry, age_hours, backdate_hours, expected) in [
        (
            "now >= self.wait_started_at + duration('8h')",
            10,
            0,
            AutoTaskStepStatus::Timeout,
        ),
        (
            "now >= self.wait_started_at + duration('8h')",
            10,
            3,
            AutoTaskStepStatus::Done,
        ),
        ("board.empty", 10, 3, AutoTaskStepStatus::Timeout),
    ] {
        let runtime = orbit_core::composition::in_memory().unwrap();
        let child = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: "completed child".into(),
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        // The receipt's real timestamp fixes the relative clock without sleeps.
        let started = child.updated_at - Duration::hours(age_hours);
        let yaml = format!(
            "schemaVersion: 3\nkind: Job\nmetadata: {{ name: fixture }}\nspec:\n  state: enabled\n  expire_when: \"now >= job.started_at + duration('24h')\"\n  steps:\n    - id: qa\n      target: auto-task:full-qa-sweep\n      expire_when: \"{expiry}\"\n"
        );
        let job = orbit_engine::activity_job::load_job_asset(&yaml)
            .unwrap()
            .spec;
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.sqlite_store().unwrap(),
            runtime.workspace_id().unwrap(),
        );
        let run = jobs
            .insert_job_run("fixture", 1, started, Some(json!({})), None)
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
        let record = AutoTaskStepRecord {
            auto_task: "full-qa-sweep".into(),
            activated_at: started,
            action_key: "fixture".into(),
            input_digest: "fixture".into(),
            status: AutoTaskStepStatus::Queued,
            reserved_at: Some(started),
            task_id: Some(child.id),
            minted: false,
            receipt: None,
            settled_at: None,
            diagnostic: None,
        };
        state.auto_task = Some(AutoTaskRunCheckpoint {
            version: AUTO_TASK_CHECKPOINT_VERSION,
            frozen_job: yaml,
            frozen_targets: Default::default(),
            started_at: started,
            source_revision: None,
            expires_at: started + Duration::hours(24),
            steps: [("qa".into(), record)].into(),
            branches: Default::default(),
            parked: None,
        });
        jobs.write_run_state(&run.run_id, &state).unwrap();
        let audit_dir =
            tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let audit = V2AuditWriter::with_disk_sinks(
            audit_dir.path(),
            orbit_store::Store::open_in_memory().unwrap(),
            "fixture",
            &run.run_id,
            "fixture",
            None,
        )
        .unwrap();
        let outcome = execute_job_with_resume(
            &job,
            json!({}),
            &run.run_id,
            audit,
            &ReceiptHost {
                runtime: &runtime,
                backdate_hours,
            },
            None,
        )
        .unwrap();
        let result = orbit_core::app::run::read_run_state(runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .auto_task
            .unwrap();
        assert_eq!(
            result.steps["qa"].status, expected,
            "{expiry}, age {age_hours}: {outcome:?}"
        );
        assert_eq!(outcome.success, expected == AutoTaskStepStatus::Done);
    }
}

/// A later auto-task step waiting on an ordinary branch of an earlier
/// completed parallel block reads the branch's durable outcome: a succeeded
/// branch is `done`, a `when:`-skipped branch stays `skipped`, and a branch
/// checkpoint under a still-live block does not masquerade as done.
fn nested_parallel_branch_waits_observe_durable_outcomes() {
    use chrono::{Duration, Utc};
    use orbit_engine::Recovery;
    use orbit_engine::{AutoTaskReadiness, AutoTaskStepRequest};
    use orbit_types::workflow::{
        AUTO_TASK_CHECKPOINT_VERSION, AutoTaskRunCheckpoint, JobRunState, PipelineState,
    };

    fn observe(
        lint_when: &str,
        expected_status: &str,
        branch_output: Value,
        checks_completed: bool,
    ) -> AutoTaskReadiness {
        let runtime = orbit_core::composition::in_memory().unwrap();
        add_auto_task(&runtime, "full-qa-sweep");
        let started = Utc::now() - Duration::hours(1);
        let yaml = format!(
            "schemaVersion: 3\nkind: Job\nmetadata: {{ name: nested-wait }}\nspec:\n  state: enabled\n  expire_when: \"now >= job.started_at + duration('24h')\"\n  steps:\n    - id: checks\n      parallel:\n        join: {{ mode: all }}\n        branches:\n          - id: lint\n            target: activity:agent_assess_diff\n{lint_when}    - id: qa\n      target: auto-task:full-qa-sweep\n      wait_until: \"steps['lint'].status == '{expected_status}'\"\n"
        );
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.sqlite_store().unwrap(),
            runtime.workspace_id().unwrap(),
        );
        let run = jobs
            .insert_job_run("nested-wait", 1, started, Some(json!({})), None)
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
        if checks_completed {
            state.record_step(
                0,
                JobRunState::Success,
                Some(json!([{"branch_id": "lint", "outcome": "success"}])),
                None,
            );
        }
        state.auto_task = Some(AutoTaskRunCheckpoint {
            version: AUTO_TASK_CHECKPOINT_VERSION,
            frozen_job: yaml,
            frozen_targets: Default::default(),
            started_at: started,
            source_revision: None,
            expires_at: started + Duration::hours(24),
            steps: Default::default(),
            branches: [(
                "checks".to_string(),
                [("lint".to_string(), branch_output)].into(),
            )]
            .into(),
            parked: None,
        });
        jobs.write_run_state(&run.run_id, &state).unwrap();
        Recovery::observe_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &run.run_id,
            &AutoTaskStepRequest {
                step_id: "qa".into(),
                auto_task: "full-qa-sweep".into(),
            },
        )
        .unwrap()
        .readiness
    }

    assert_eq!(
        observe("", "done", json!({"lint": "ok"}), true),
        AutoTaskReadiness::Ready,
        "a succeeded ordinary branch of a completed parallel block is done"
    );
    assert_eq!(
        observe(
            "            when: \"{{{{ input.run_lint }}}}\"\n",
            "skipped",
            Value::Null,
            true,
        ),
        AutoTaskReadiness::Ready,
        "a skipped ordinary branch remains skipped, not done"
    );
    assert!(
        matches!(
            observe("", "done", json!({"lint": "ok"}), false),
            AutoTaskReadiness::Waiting(_)
        ),
        "a branch checkpoint under a still-live parallel block is not done"
    );
}

// A real resume seeds the preserved checkpoint before its worker starts.
// Substitute workers keep that interval deterministic; no provider is invoked.
#[cfg(unix)]
fn resumed_children_keep_their_invocation_and_admit_on_both_routes() {
    use chrono::{Duration, Utc};
    use orbit_engine::Recovery;
    use orbit_engine::{AutoTaskAdmission, AutoTaskStepRequest};
    use orbit_store::contract::AdmissionRunContext;
    use orbit_types::tool::{McpTransport, ToolSessionContext};
    use orbit_types::workflow::{
        AUTO_TASK_CHECKPOINT_VERSION, AutoTaskRunCheckpoint, AutoTaskStepRecord,
        AutoTaskStepStatus, JobRunState, PipelineState,
    };
    use std::io::{BufRead, Write};
    use std::time::{Duration as WaitDuration, Instant};

    fn worker_socket(listener: &std::net::TcpListener, run: &str) -> (std::net::TcpStream, u32) {
        let deadline = Instant::now() + WaitDuration::from_secs(10);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "substitute worker did not connect"
                    );
                    std::thread::sleep(WaitDuration::from_millis(10));
                }
                Err(error) => panic!("substitute worker: {error}"),
            }
        };
        socket
            .set_read_timeout(Some(WaitDuration::from_secs(10)))
            .unwrap();
        let mut identity = String::new();
        std::io::BufReader::new(&socket)
            .read_line(&mut identity)
            .unwrap();
        let (actual_run, pid) = identity.trim().split_once(' ').unwrap();
        assert_eq!(actual_run, run);
        (socket, pid.parse().unwrap())
    }

    let workers = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let release = workers.path().join("release");
    let listener = crate::worker_fixture::install_owned(&release);
    let mut owned_workers = Vec::new();
    for route in ["local", "claim"] {
        let yaml = "schemaVersion: 3\nkind: Job\nmetadata: { name: continuation }\nspec:\n  state: enabled\n  expire_when: \"now >= job.started_at + duration('24h')\"\n  steps:\n    - id: qa\n      target: auto-task:full-qa-sweep\n      expire_when: \"now >= self.wait_started_at + duration('8h')\"\n";
        let global = workers.path().join(route).join("home/.orbit");
        let repo = workers.path().join(route).join("repo");
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        orbit_core::bootstrap::init::init_workspace_at_root(
            &global,
            orbit_core::bootstrap::init::InitOptions {
                global_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        let runtime = orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots_with_binding(
                &global,
                &repo.join(".orbit"),
                orbit_core::runtime::WorkspaceRuntimeBinding {
                    logical_workspace_id: "ws_continuation".into(),
                    task_partition_id: "ws_continuation".into(),
                    owner_machine_id: None,
                    checkout_role: None,
                    repo_root: repo,
                    ship_mode: orbit_core::app::run::ShipMode::Pr,
                    base_branch: Some("main".into()),
                },
            )
            .unwrap(),
            super::dispatch_admission::PressureProbe::calm(),
        );
        std::fs::create_dir_all(&runtime.paths().jobs_dir).unwrap();
        std::fs::write(runtime.paths().jobs_dir.join("continuation.yaml"), yaml).unwrap();
        add_auto_task(&runtime, "full-qa-sweep");
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.sqlite_store().unwrap(),
            runtime.workspace_id().unwrap(),
        );
        let started = Utc::now() - Duration::hours(1);
        let source = jobs
            .insert_job_run("continuation", 1, started, Some(json!({})), None)
            .unwrap();
        // Leave the interrupted source without a live process owner.
        let mut state = PipelineState::new(source.run_id.clone(), source.job_id.clone(), json!({}));
        state.auto_task = Some(AutoTaskRunCheckpoint {
            version: AUTO_TASK_CHECKPOINT_VERSION,
            frozen_job: yaml.into(),
            frozen_targets: Default::default(),
            started_at: started,
            source_revision: None,
            expires_at: started + Duration::hours(24),
            steps: Default::default(),
            branches: Default::default(),
            parked: None,
        });
        jobs.write_run_state(&source.run_id, &state).unwrap();
        let observation = Recovery::observe_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &source.run_id,
            &AutoTaskStepRequest {
                step_id: "qa".into(),
                auto_task: "full-qa-sweep".into(),
            },
        )
        .unwrap();
        let mut record = AutoTaskStepRecord {
            auto_task: "full-qa-sweep".into(),
            activated_at: started,
            action_key: observation.action_key,
            input_digest: observation.input_digest,
            status: AutoTaskStepStatus::Waiting,
            reserved_at: Some(started),
            task_id: None,
            minted: false,
            receipt: None,
            settled_at: None,
            diagnostic: None,
        };
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &source.run_id,
            "qa",
            &record,
        )
        .unwrap();
        let AutoTaskAdmission::Bound {
            task_id,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &source.run_id,
            "qa",
        )
        .unwrap()
        else {
            panic!("the reserved step must mint its child")
        };
        record.task_id = Some(task_id.clone());
        record.minted = true;
        record.status = AutoTaskStepStatus::Queued;
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &source.run_id,
            "qa",
            &record,
        )
        .unwrap();
        // Implementation mints now await approval. Keep the continuation
        // admission checks below focused on an approved child.
        assert_eq!(
            task::get_task(runtime.stored(), &task_id).unwrap().status,
            TaskStatus::Proposed
        );
        task::update_task_as_human(
            runtime.run(),
            &task_id,
            orbit_core::app::task::TaskUpdateParams {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
            "fixture-operator".into(),
        )
        .expect("approve the minted child before resume admission");
        let history = task::get_task_history(runtime.stored(), &task_id).unwrap();
        let original = orbit_core::app::run::read_run_state(runtime.stored(), &source.run_id)
            .unwrap()
            .unwrap()
            .auto_task
            .unwrap();
        jobs.finalize_job_run(&source.run_id, JobRunState::Interrupted, Utc::now(), None)
            .unwrap();

        let submit = || {
            orbit_core::app::run::submit_pipeline_run(
                runtime.run(),
                "task_auto_pipeline",
                json!({"task_id": task_id}),
                None,
                Some("fixture"),
            )
        };
        let session = ToolSessionContext {
            caller_machine_id: Some("fixture-follower".into()),
            transport: Some(McpTransport::SshMcp),
            ..Default::default()
        };
        let pull = |request_id: &str| {
            let probe = orbit_core::unit::distributed::drain_probe(
                runtime.run(),
                &session,
                &Default::default(),
            )
            .unwrap();
            let mut request = crate::admission_test_support::admission_request(
                request_id.into(),
                AdmissionRunContext {
                    run_id: "fixture-drain".into(),
                    job_name: "workspace_pull_pipeline".into(),
                    machine_name: None,
                },
                probe.ship,
            );
            request.caller_version = probe.binary_version;
            orbit_core::unit::distributed::serve_task_pull(runtime.run(), &session, &request)
                .unwrap()
        };
        assert!(
            submit()
                .unwrap_err()
                .to_string()
                .contains("job step admission")
        );
        assert!(pull("before-resume").receipt.claim.is_none());
        let resumed = orbit_core::app::run::submit_resume_run(
            runtime.run(),
            &source.run_id,
            Some("fixture"),
            None,
        )
        .unwrap();
        let (socket, pid) = worker_socket(&listener, &resumed.run_id);
        jobs.mark_job_run_running(&resumed.run_id, Utc::now(), pid)
            .unwrap();
        owned_workers.push((runtime.clone(), resumed.run_id.clone(), socket, pid));
        let seeded = orbit_core::app::run::read_run_state(runtime.stored(), &resumed.run_id)
            .unwrap()
            .unwrap()
            .auto_task
            .unwrap();
        assert_eq!(
            seeded, original,
            "resume preserves the binding and both wait clocks"
        );
        assert_eq!(task::list_tasks(runtime.stored()).unwrap().len(), 1);
        let AutoTaskAdmission::Bound {
            task_id: rebound,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            &resumed.run_id,
            "qa",
        )
        .unwrap()
        else {
            panic!("resume must reuse the keyed child")
        };
        assert_eq!(rebound, task_id);
        // A retry link alone cannot authorize a reset obligation.
        let saved = orbit_core::app::run::read_run_state(runtime.stored(), &resumed.run_id)
            .unwrap()
            .unwrap();
        let mut changed = saved.clone();
        changed.auto_task.as_mut().unwrap().expires_at += Duration::hours(1);
        jobs.write_run_state(&resumed.run_id, &changed).unwrap();
        assert!(
            submit()
                .unwrap_err()
                .to_string()
                .contains("original step obligation")
        );
        assert!(pull("changed-deadline").receipt.claim.is_none());
        jobs.write_run_state(&resumed.run_id, &saved).unwrap();
        // Legacy or damaged storage cannot make admission choose a winner.
        let ambiguous = jobs
            .insert_job_run(
                "continuation",
                2,
                Utc::now(),
                Some(json!({})),
                Some(source.run_id.clone()),
            )
            .unwrap();
        let mut duplicate = saved.clone();
        duplicate.run_id = ambiguous.run_id.clone();
        jobs.write_run_state(&ambiguous.run_id, &duplicate).unwrap();
        let refused = submit().unwrap_err().to_string();
        assert!(refused.contains("multiple live continuations"), "{refused}");
        assert!(pull("ambiguous-lineage").receipt.claim.is_none());
        jobs.finalize_job_run(
            &ambiguous.run_id,
            JobRunState::Interrupted,
            Utc::now(),
            None,
        )
        .unwrap();
        match route {
            "local" => {
                let child_run = submit().expect("the resumed parent admits local submission");
                let (socket, pid) = worker_socket(&listener, &child_run.run_id);
                owned_workers.push((runtime.clone(), child_run.run_id.clone(), socket, pid));
                jobs.mark_job_run_running(&child_run.run_id, Utc::now(), pid)
                    .unwrap();
                jobs.finalize_job_run(&child_run.run_id, JobRunState::Success, Utc::now(), None)
                    .unwrap();
            }
            _ => assert_eq!(pull("after-resume").receipt.claim.unwrap().task_id, task_id),
        }
        assert_eq!(task::list_tasks(runtime.stored()).unwrap().len(), 1);
        let after = task::get_task_history(runtime.stored(), &task_id).unwrap();
        assert_eq!(after[0], history[0], "creation provenance stays immutable");
        jobs.finalize_job_run(&resumed.run_id, JobRunState::Failed, Utc::now(), None)
            .unwrap();
        if route == "local" {
            let ended = submit().unwrap_err().to_string();
            assert!(ended.contains("job step admission"), "{ended}");
        }
    }
    // Release every substitute and wait for its supervisor before returning.
    std::fs::write(&release, "release").unwrap();
    for (runtime, run, mut socket, pid) in owned_workers {
        socket.write_all(&[1]).unwrap();
        let deadline = Instant::now() + WaitDuration::from_secs(10);
        while !orbit_core::test_support::pipeline_worker_observer_completed(
            &runtime.paths().repo_root,
            &run,
            pid,
        ) {
            assert!(
                Instant::now() < deadline,
                "substitute worker was not reaped"
            );
            std::thread::sleep(WaitDuration::from_millis(10));
        }
    }
}

#[cfg(unix)]
crate::scenario_table!(
    resumed_child_admission_scenarios,
    resumed_children_keep_their_invocation_and_admit_on_both_routes
);

crate::scenario_table!(
    auto_task_job_steps_scenarios,
    nested_parallel_branch_waits_observe_durable_outcomes,
    receipts_respect_step_expiry_after_downtime,
    a_disabled_auto_task_job_loads_explains_and_is_not_submitted,
    ill_typed_auto_task_jobs_do_not_load,
    a_schema_version_3_job_keeps_its_version_without_its_fields
);
