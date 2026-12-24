use orbit_core::app::task;
use orbit_types::task::TaskStatus;
use serde_json::json;

use super::support::add_auto_task;
use crate::dispatch_admission::PressureProbe;

// A real resume seeds the preserved checkpoint before its worker starts.
// Substitute workers keep that interval deterministic; no provider is invoked.
pub(super) fn resumed_children_keep_their_invocation_and_admit_on_both_routes() {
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
        // macOS accepted sockets inherit the listener's non-blocking mode.
        socket.set_nonblocking(false).unwrap();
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
        let yaml = concat!(
            "schemaVersion: 3\n",
            "kind: Job\n",
            "metadata: { name: continuation }\n",
            "spec:\n",
            "  state: enabled\n",
            "  expire_when: \"now >= job.started_at + duration('24h')\"\n",
            "  steps:\n",
            "    - id: qa\n",
            "      target: auto-task:full-qa-sweep\n",
            "      expire_when: \"now >= self.wait_started_at + duration('8h')\"\n",
        );
        let global = workers.path().join(route).join("home/.orbit");
        let repo = workers.path().join(route).join("repo");
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        orbit_core::bootstrap::init::init_workspace_at_root(
            &orbit_common::EnvSnapshot::capture(),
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
            PressureProbe::calm(),
        );
        std::fs::create_dir_all(&runtime.base().paths().jobs_dir).unwrap();
        std::fs::write(
            runtime.base().paths().jobs_dir.join("continuation.yaml"),
            yaml,
        )
        .unwrap();
        add_auto_task(&runtime, "full-qa-sweep");
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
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
            &orbit_core::test_support::EngineHost::new(&runtime),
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
            &orbit_core::test_support::EngineHost::new(&runtime),
            &source.run_id,
            "qa",
            &record,
        )
        .unwrap();
        let AutoTaskAdmission::Bound {
            task_id,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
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
            &orbit_core::test_support::EngineHost::new(&runtime),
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
            &runtime,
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
                &runtime,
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
            let probe =
                orbit_core::unit::distributed::drain_probe(&runtime, &session, &Default::default())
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
            orbit_core::unit::distributed::serve_task_pull(&runtime, &session, &request).unwrap()
        };
        assert!(
            submit()
                .unwrap_err()
                .to_string()
                .contains("job step admission")
        );
        assert!(pull("before-resume").receipt.claim.is_none());
        let resumed = orbit_core::app::run::submit_resume_run(
            &runtime,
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
            &orbit_core::test_support::EngineHost::new(&runtime),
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
            &runtime.base().paths().repo_root,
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
