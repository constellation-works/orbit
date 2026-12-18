use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_engine::test_support::impl_test_host;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};

use super::support::add_auto_task;

// Exercise the owner's observation and engine settlement together, with the
// child already complete when the parked run resumes.
pub(super) fn receipts_respect_step_expiry_after_downtime() {
    use chrono::{Duration, Utc};
    use orbit_core::app::task::TaskAddParams;
    use orbit_engine::{V2AuditWriter, execute_job_with_resume};
    use orbit_types::workflow::{
        AUTO_TASK_CHECKPOINT_VERSION, AutoTaskRunCheckpoint, AutoTaskStepRecord,
        AutoTaskStepStatus, PipelineState,
    };

    struct ReceiptHost<'a> {
        runtime: &'a Run,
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
                    &orbit_core::test_support::EngineHost::new(self.runtime),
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
                    &orbit_core::test_support::EngineHost::new(self.runtime),
                    run,
                    step,
                    record,
                )
            }
        }
    }

    impl_test_host! { impl ReviewGate for ReceiptHost<'_> {} }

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
            &runtime,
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
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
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
pub(super) fn nested_parallel_branch_waits_observe_durable_outcomes() {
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
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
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
            &orbit_core::test_support::EngineHost::new(&runtime),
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
