//! The drain card's live-agent figures count alive provider processes on
//! running and retrying runs, by the activity that started them.

use chrono::Utc;
use orbit_core::runtime::OrbitRuntime;
use orbit_store::contract::V2AuditEventInsertParams;
use orbit_store::maintenance::task_registry::{WorkspaceConfig, write_workspace_config};
use serde_json::{Value, json};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn readiness_counts_live_agents_by_activity() {
    let temp = tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    write_workspace_config(
        &root,
        &WorkspaceConfig {
            schema_version: 1,
            workspace_id: "ws_live_agents".into(),
        },
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&root, &root).unwrap();

    let idle = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        runtime.run(),
        &[],
        Some(1),
        1,
        &[],
    )
    .unwrap();
    assert_eq!(
        idle["live_agents"],
        json!({"pilots": 0, "recovery": 0, "reviewers": 0}),
        "an idle workspace still reports all three figures at zero"
    );

    let alive = u64::from(std::process::id());
    // Keep the exited child unreaped through readiness. Its zombie PID stays
    // owned by this fixture and cannot be reused during the liveness probe.
    let mut exited = ExitedChild::spawn();
    let dead = u64::from(exited.id());
    exited.wait_until_exited();
    assert!(
        !orbit_common::process::identity::process_is_alive(exited.id()),
        "the exited child's PID must read as dead before it is recorded"
    );
    // Running leaf: two pilots, one recovery, one reviewer, plus an
    // implementer and a finished reviewer that must not count.
    let running = start_run(&runtime, "task_pr_pipeline");
    spawn(&runtime, &running, "pilot-a", "pilot", alive, false);
    spawn(&runtime, &running, "pilot-b", "triager", alive, false);
    spawn(
        &runtime,
        &running,
        "recover-a",
        "step_failure_recovery",
        alive,
        false,
    );
    spawn(&runtime, &running, "review-a", "review", alive, false);
    spawn(
        &runtime,
        &running,
        "implement",
        "implement_one",
        alive,
        false,
    );
    spawn(&runtime, &running, "review-done", "re_review", alive, true);
    // A retrying run, so the figures sum across live run states. `recover` is the
    // blocked-recovery step id; `final_recovery` is the job-level activity.
    let other = start_run(&runtime, "blocked_task_recovery_pipeline");
    let changed = runtime
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_runs SET state = 'retrying' WHERE run_id = ?1",
            [&other],
        )
        .unwrap();
    assert_eq!(changed, 1);
    spawn(&runtime, &other, "pilot-c", "repair_pilot", alive, false);
    spawn(
        &runtime,
        &other,
        "recover-b",
        "final_recovery",
        alive,
        false,
    );
    spawn(&runtime, &other, "recover-c", "recover", alive, false);
    spawn(&runtime, &other, "review-b", "landing_review", alive, false);
    spawn(
        &runtime,
        &other,
        "recover-dead",
        "pr_conflict_recovery",
        dead,
        false,
    );
    // Queued work is not live, even when its recorded process is this one.
    let pending = insert_run(&runtime, "task_pilot_pipeline");
    spawn(
        &runtime,
        &pending,
        "pilot-queued",
        "task_pilot",
        alive,
        false,
    );

    let payload = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        runtime.run(),
        &[],
        Some(1),
        1,
        &[],
    )
    .unwrap();
    assert_eq!(
        payload["live_agents"],
        json!({"pilots": 3, "recovery": 3, "reviewers": 2}),
        "pilots are pilot, repair_pilot, triager and task_pilot; recovery is \
         step_failure_recovery, pr_conflict_recovery, final_recovery and recover; \
         reviewers are review, landing_review, re_review and re_review_2. \
         implement_one, a finished re_review, an exited pr_conflict_recovery \
         and a pending task_pilot do not count"
    );
    assert!(
        payload["capacity"]["running_admitted_workers"].is_number(),
        "the admitted-worker field the header still reads stays on the payload"
    );
    assert!(
        exited.wait().success(),
        "the fixture child exits successfully"
    );
}

const EXITED_CHILD_DEADLINE: Duration = Duration::from_secs(10);

const EXITED_CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Owns the fixture child until it is reaped, including while readiness reads
/// its exited PID. On drop, terminate a still-running child and always reap it.
struct ExitedChild {
    child: Child,
    #[cfg(windows)]
    exit_status: Option<ExitStatus>,
}

impl ExitedChild {
    fn spawn() -> Self {
        let mut command = fixture_exit_command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().expect("spawn deterministic fixture child");
        Self {
            child,
            #[cfg(windows)]
            exit_status: None,
        }
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    fn wait_until_exited(&mut self) {
        let deadline = Instant::now() + EXITED_CHILD_DEADLINE;
        loop {
            #[cfg(unix)]
            let exited = !orbit_common::process::identity::process_is_alive(self.id());

            #[cfg(windows)]
            let exited = match self.child.try_wait().expect("poll fixture child") {
                Some(status) => {
                    self.exit_status = Some(status);
                    true
                }
                None => false,
            };

            if exited {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "fixture child {} did not exit within {EXITED_CHILD_DEADLINE:?}",
                self.id()
            );
            std::thread::sleep(EXITED_CHILD_POLL_INTERVAL);
        }
    }

    fn wait(&mut self) -> ExitStatus {
        #[cfg(windows)]
        if let Some(status) = self.exit_status.take() {
            return status;
        }

        self.child.wait().expect("reap fixture child")
    }
}

impl Drop for ExitedChild {
    fn drop(&mut self) {
        #[cfg(windows)]
        let already_exited = self.exit_status.is_some();
        #[cfg(not(windows))]
        let already_exited = false;

        if !already_exited && self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn fixture_exit_command() -> Command {
    use std::os::unix::process::CommandExt;

    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exit 0"]).process_group(0);
    command
}

#[cfg(windows)]
fn fixture_exit_command() -> Command {
    use std::os::windows::process::CommandExt;

    let system_root = std::env::var_os("SystemRoot").expect("Windows system root");
    let mut command = Command::new(std::path::PathBuf::from(system_root).join("System32/cmd.exe"));
    command
        .args(["/D", "/C", "exit 0"])
        .creation_flags(0x0000_0200);
    command
}

fn insert_run(runtime: &OrbitRuntime, job_id: &str) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    );
    jobs.insert_job_run(job_id, 1, Utc::now(), None, None)
        .unwrap()
        .run_id
}

fn start_run(runtime: &OrbitRuntime, job_id: &str) -> String {
    let run_id = insert_run(runtime, job_id);
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    );
    jobs.mark_job_run_running(&run_id, Utc::now(), std::process::id())
        .unwrap();
    run_id
}

fn spawn(
    runtime: &OrbitRuntime,
    run_id: &str,
    label: &str,
    activity_name: &str,
    pid: u64,
    finished: bool,
) {
    let activity_id = format!("{run_id}-{label}-activity");
    let process_id = format!("{run_id}-{label}-process");
    insert(
        runtime,
        run_id,
        &activity_id,
        json!({
            "body_kind": "activity_started",
            "activity_name": activity_name,
        }),
    );
    insert(
        runtime,
        run_id,
        &process_id,
        json!({
            "body_kind": "cli_invocation_process",
            "parent_event_id": activity_id,
            "provider": "codex",
            "pid": pid,
        }),
    );
    if finished {
        insert(
            runtime,
            run_id,
            &format!("{run_id}-{label}-finished"),
            json!({
                "body_kind": "cli_invocation_finished",
                "parent_event_id": activity_id,
                "provider": "codex",
                "exit_code": 0,
            }),
        );
    }
}

fn insert(runtime: &OrbitRuntime, run_id: &str, event_id: &str, body: Value) {
    let mut payload = body;
    payload["event_id"] = json!(event_id);
    payload["run_id"] = json!(run_id);
    payload["ts"] = json!(Utc::now().to_rfc3339());
    runtime
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: runtime.workspace_id().unwrap(),
            event_id: event_id.into(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: payload["body_kind"]
                .as_str()
                .unwrap_or("activity_started")
                .into(),
            ts: Utc::now(),
            run_id: run_id.into(),
            agent_identity: "codex".into(),
            parent_event_id: payload["parent_event_id"].as_str().map(str::to_string),
            workspace_path: None,
            payload_json: payload.to_string(),
        })
        .unwrap();
}

crate::scenario_table!(
    live_agents_scenarios,
    readiness_counts_live_agents_by_activity
);
