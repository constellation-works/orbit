//! [ORB-17179] An interrupted run names how its worker process ended.
//!
//! Stale-run reconciliation interrupts a run whose recorded worker is gone
//! (`process_not_found`), but only the worker's launching supervisor can reap
//! its exit status. A signalled worker's run names the signal whichever of
//! the two settles the run first, and a worker nobody reaped says that no
//! exit status was observed, with no scope evidence invented where the worker
//! ran in no systemd scope.
//!
//! [ORB-18166] A worker's run names who sent the signal that killed it when
//! the worker captured the sender, and says the sender is unknown otherwise.

#![cfg(unix)]

use chrono::Utc;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_core::test_support::{
    WorkerReapPhase, install_substitute_pipeline_worker, install_worker_reap_hook,
    pipeline_worker_observer_completed,
};
use orbit_types::workflow::{JobRun, JobRunState};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use super::dispatch_admission::PressureProbe;
use super::dispatch_admission::isolated;

const JOB: &str = "worker_exit_fixture";

const DEADLINE: Duration = Duration::from_secs(30);

/// Where [`signalled_worker`] finds the fixture root and the run it executes.
#[cfg(target_os = "linux")]
const SIGNALLED_WORKER_ROOT: &str = "ORBIT_TEST_SIGNALLED_WORKER_ROOT";

#[cfg(target_os = "linux")]
const SIGNALLED_WORKER_RUN: &str = "ORBIT_TEST_SIGNALLED_WORKER_RUN";

/// Where [`host_manager_named_sender`] finds the worker it signals and the
/// stop evidence it waits for.
#[cfg(target_os = "linux")]
const SENDER_TARGET: &str = "ORBIT_TEST_SENDER_TARGET";

#[cfg(target_os = "linux")]
const SENDER_EVIDENCE: &str = "ORBIT_TEST_SENDER_EVIDENCE";

/// Most bytes of a sender's cgroup path a worker records. Mirrors
/// `SENDER_CGROUP_MAX_BYTES` in `app/run/record/worker_exit/record.rs`, which
/// code outside the crate cannot name.
#[cfg(target_os = "linux")]
const SENDER_CGROUP_MAX_BYTES: usize = 512;

struct Fixture {
    root: TempDir,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let jobs_dir = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::write(
            jobs_dir.join(format!("{JOB}.yaml")),
            format!(
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {JOB}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 60\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"
            ),
        )
        .unwrap();
        let runtime = runtime_at(root.path());
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            root,
            runtime,
            jobs,
        }
    }

    #[cfg(target_os = "linux")]
    fn running_pid(&self, run_id: &str) -> u32 {
        wait_for("the worker to start its run", || {
            let run = self.jobs.get_job_run(run_id).unwrap()?;
            (run.state == JobRunState::Running)
                .then_some(run.pid)
                .flatten()
        })
    }

    /// A real worker for `run_id` that no Orbit supervisor launched, as after
    /// its submitter died: its log is its stderr and nobody records its exit.
    #[cfg(target_os = "linux")]
    fn spawn_unobserved_worker(&self, run_id: &str) -> orbit_common::process::OwnedChild {
        use std::os::unix::process::CommandExt;
        let logs_dir = &self.runtime.base().paths().logs_dir;
        std::fs::create_dir_all(logs_dir).unwrap();
        let log = std::fs::OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(logs_dir.join(format!("{run_id}.worker.log")))
            .unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "worker_exit_diagnostic::signalled_worker",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SIGNALLED_WORKER_ROOT, self.root.path())
            .env(SIGNALLED_WORKER_RUN, run_id)
            .process_group(0)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        orbit_common::process::OwnedChild::from_spawned(child)
    }

    /// Where `run_id`'s worker writes its stop evidence.
    fn stop_evidence(&self, run_id: &str) -> PathBuf {
        self.runtime
            .base()
            .paths()
            .logs_dir
            .join(format!("{run_id}.worker-stop"))
    }

    fn pid_file(&self, run_id: &str) -> PathBuf {
        self.root.path().join(format!("{run_id}.pid"))
    }

    /// The run's terminal diagnostic, as `orbit run show` reads it.
    fn diagnostic(&self, run: &JobRun) -> String {
        run.steps
            .iter()
            .find_map(|step| step.error_message.clone())
            .unwrap_or_else(|| panic!("run {} has no diagnostic: {run:?}", run.run_id))
    }
}

/// The fixture's runtime over the roots under `root`.
fn runtime_at(root: &Path) -> Run {
    orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&root.join("home/.orbit"), &root.join("repo/.orbit"))
            .unwrap(),
        PressureProbe::calm(),
    )
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn kill(pid: u32) {
    // SAFETY: the fixture owns `pid`; SIGKILL only ends that process.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) }, 0);
}

/// A wait owned by the submitter must not return while its cancelled worker's
/// observer is still recording the exit, even after cancellation completes.
#[test]
fn cancelled_wait_keeps_the_submitter_alive_until_exit_is_recorded() {
    if !isolated(
        "worker_exit_diagnostic::cancelled_wait_keeps_the_submitter_alive_until_exit_is_recorded",
    ) {
        return;
    }
    let fixture = Fixture::new();
    install_substitute_pipeline_worker([
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(
            "echo $$ > '{}'; exec sleep 60",
            fixture
                .pid_file(orbit_core::test_support::RUN_ID_PLACEHOLDER)
                .display()
        ),
    ]);
    let (reaped, at_reap) = mpsc::sync_channel(1);
    let (resume, proceed) = mpsc::sync_channel(1);
    install_worker_reap_hook(WorkerReapPhase::AfterExitRecorded, move |_| {
        reaped.send(()).unwrap();
        let _ = proceed.recv_timeout(DEADLINE);
    });
    let run_id =
        orbit_core::app::run::submit_job_run(&fixture.runtime, JOB, json!({}), Some("test"))
            .unwrap()
            .run_id;
    let pid: u32 = wait_for("worker pid", || {
        std::fs::read_to_string(fixture.pid_file(&run_id))
            .ok()?
            .trim()
            .parse()
            .ok()
    });
    fixture
        .jobs
        .mark_job_run_running(&run_id, Utc::now(), pid)
        .unwrap();
    let cancelled = orbit_core::app::run::cancel_job_run(&fixture.runtime, &run_id).unwrap();
    assert_eq!(cancelled.final_state, "cancelled");
    at_reap.recv_timeout(DEADLINE).unwrap();
    let (finished, result) = mpsc::sync_channel(1);
    let runtime = fixture.runtime.clone();
    let awaited = run_id.clone();
    let waiter = std::thread::spawn(move || {
        let wait = orbit_core::app::run::wait_pipeline_runs(&runtime, &[awaited], 20, 1, None);
        finished.send(wait).unwrap();
    });
    let premature = result.recv_timeout(Duration::from_secs(2));
    resume.send(()).unwrap();
    let waited = match premature {
        Ok(waited) => {
            waiter.join().unwrap();
            panic!("wait returned before observer settlement: {waited:?}");
        }
        Err(mpsc::RecvTimeoutError::Timeout) => result.recv_timeout(DEADLINE).unwrap().unwrap(),
        Err(error) => panic!("waiter disconnected: {error}"),
    };
    waiter.join().unwrap();
    assert_eq!(waited.results[0].status.as_str(), "cancelled");
    let rows = orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        None,
        None,
        None,
        200,
    )
    .unwrap();
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| row.target_id.as_deref() == Some(&run_id))
        .collect();
    let args = |raw: &str| -> serde_json::Value { serde_json::from_str(raw).unwrap() };
    let request = rows
        .iter()
        .find(|row| row.tool_name.as_deref() == Some("pipeline.run.cancel.requested"))
        .unwrap();
    let exits: Vec<_> = rows
        .iter()
        .filter(|row| row.tool_name.as_deref() == Some("pipeline.run.cancel.worker_exit"))
        .collect();
    assert_eq!(exits.len(), 1);
    let exit = args(exits[0].arguments_json.as_deref().unwrap());
    assert_eq!(
        exit["request_id"],
        args(request.arguments_json.as_deref().unwrap())["request_id"]
    );
    assert_eq!(exit["owner_pid"], pid);
    assert_eq!(exit["signal"], libc::SIGTERM);
    assert!(
        exit["exit_status"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
}

/// Submit a run whose substitute worker claims it, kill the worker with
/// SIGKILL, and let reconciliation interrupt the run while the supervisor is
/// held at `phase` just after reaping. Returns the run's final diagnostic.
fn killed_worker_reconciled_at(phase: WorkerReapPhase) -> String {
    let fixture = Fixture::new();
    // `exec` keeps the shell's PID, so the recorded PID is the worker the
    // supervisor spawned and reaps.
    install_substitute_pipeline_worker([
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(
            "echo $$ > '{}'; exec sleep 60",
            fixture
                .pid_file(orbit_core::test_support::RUN_ID_PLACEHOLDER)
                .display()
        ),
    ]);
    let run_id =
        orbit_core::app::run::submit_job_run(&fixture.runtime, JOB, json!({}), Some("test"))
            .unwrap()
            .run_id;
    let pid: u32 = wait_for("the worker's pid", || {
        std::fs::read_to_string(fixture.pid_file(&run_id))
            .ok()
            .and_then(|pid| pid.trim().parse().ok())
    });
    // The worker owns a running run, past the owner startup grace.
    fixture
        .jobs
        .mark_job_run_running(&run_id, Utc::now() - chrono::Duration::minutes(1), pid)
        .unwrap();

    let (reaped, at_phase) = mpsc::sync_channel::<String>(1);
    let (settled, resume) = mpsc::sync_channel::<()>(1);
    install_worker_reap_hook(phase, move |run_id| {
        reaped.send(run_id.to_string()).unwrap();
        resume.recv_timeout(DEADLINE).unwrap();
    });
    kill(pid);
    assert_eq!(at_phase.recv_timeout(DEADLINE).unwrap(), run_id);

    // Reconciliation, as any reader of the run performs it, wins the race.
    let reconciled = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
    assert_eq!(reconciled.state, JobRunState::Interrupted, "{reconciled:?}");
    settled.send(()).unwrap();

    let workspace: &Path = &fixture.runtime.base().paths().repo_root;
    wait_for("the supervisor's settlement", || {
        pipeline_worker_observer_completed(workspace, &run_id, pid).then_some(())
    });
    let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
    assert_eq!(run.state, JobRunState::Interrupted, "{run:?}");
    let cancellations = orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        Some("pipeline.run.cancel.worker_exit".into()),
        None,
        None,
        20,
    )
    .unwrap();
    assert!(
        cancellations
            .iter()
            .all(|row| row.target_id.as_deref() != Some(run_id.as_str()))
    );
    let diagnostic = fixture.diagnostic(&run);
    assert!(
        diagnostic.contains("reason=process_not_found"),
        "reconciliation interrupted the run: {diagnostic}"
    );
    assert!(
        diagnostic.contains(&format!("reaped pid {pid} at"))
            && diagnostic.contains(&format!(
                "killed by signal {} (SIGKILL), sender unknown: the worker captured none",
                libc::SIGKILL
            )),
        "the interrupted run names the signal that ended its worker, and invents no \
         sender for a SIGKILL nothing can catch: {diagnostic}"
    );
    diagnostic
}

#[test]
fn a_reconciled_run_names_the_signal_that_killed_its_worker() {
    if !isolated("worker_exit_diagnostic::a_reconciled_run_names_the_signal_that_killed_its_worker")
    {
        return;
    }
    // Reconciliation read the exit the supervisor had already recorded.
    let recorded_first = killed_worker_reconciled_at(WorkerReapPhase::AfterExitRecorded);
    assert!(
        recorded_first.contains("worker exit: its supervisor reaped pid")
            && !recorded_first.contains("no supervisor observed"),
        "{recorded_first}"
    );
    // Reconciliation won before the exit was recorded; the supervisor that
    // reaped the worker adds what it observed.
    let reaped_after = killed_worker_reconciled_at(WorkerReapPhase::BeforeExitRecorded);
    assert!(
        reaped_after.contains("worker exit: no supervisor observed or recorded its exit status")
            && reaped_after.contains("afterwards its supervisor reaped pid"),
        "{reaped_after}"
    );
}

#[test]
fn a_reconciled_run_whose_worker_exit_nobody_observed_says_so() {
    if !isolated(
        "worker_exit_diagnostic::a_reconciled_run_whose_worker_exit_nobody_observed_says_so",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let run = fixture
        .jobs
        .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    // A worker no Orbit supervisor launched, reaped by someone else.
    let mut worker = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    fixture
        .jobs
        .mark_job_run_running(
            &run.run_id,
            Utc::now() - chrono::Duration::minutes(1),
            worker.id(),
        )
        .unwrap();
    worker.kill().unwrap();
    worker.wait().unwrap();

    let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run.run_id).unwrap();
    assert_eq!(run.state, JobRunState::Interrupted, "{run:?}");
    let diagnostic = fixture.diagnostic(&run);
    assert!(
        diagnostic.contains("reason=process_not_found")
            && diagnostic.contains(
                "worker exit: no supervisor observed or recorded its exit status; \
                 no worker scope evidence is available"
            ),
        "an unobserved exit says so, and invents no scope evidence: {diagnostic}"
    );
}

/// [ORB-32007] The lost-audit boundary with no live worker, supervisor or
/// scope: only the worker's stop-evidence file can decide. Valid evidence
/// holds the run under `operator_stopped`, its exit time still unobserved. A
/// missing file (any run from before workers wrote one), another run's file,
/// a shared file or a symlink leaves the interrupted failure with an explicit
/// unknown disposition, and evidence that appears after the run settled
/// rewrites nothing.
#[test]
fn reconciliation_without_an_exit_row_holds_only_on_valid_stop_evidence() {
    if !isolated(
        "worker_exit_diagnostic::reconciliation_without_an_exit_row_holds_only_on_valid_stop_evidence",
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    enum Evidence {
        Valid,
        Missing,
        WrongRun,
        Shared,
        Symlink,
        Oversized,
    }
    let header = |run: &JobRun, run_id: &str| {
        format!(
            "orbit pipeline worker stop evidence: {}\n\norbit pipeline worker terminating signal: \
             signal=15 worker_pid={} sender_pid=1 sender_uid=0 sender_comm=systemd\n",
            json!({
                "run_id": run_id,
                "worker_pid": run.pid,
                "pid_start_time": run.pid_start_time,
            }),
            run.pid.unwrap()
        )
    };
    let private = |path: &Path, text: &str| {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    for (label, evidence) in [
        ("valid", Evidence::Valid),
        ("missing", Evidence::Missing),
        ("wrong run", Evidence::WrongRun),
        ("group-readable", Evidence::Shared),
        ("symlink", Evidence::Symlink),
        ("oversized", Evidence::Oversized),
    ] {
        let fixture = Fixture::new();
        let run_id = fixture
            .jobs
            .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
            .unwrap()
            .run_id;
        let mut worker = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        fixture
            .jobs
            .mark_job_run_running(
                &run_id,
                Utc::now() - chrono::Duration::minutes(1),
                worker.id(),
            )
            .unwrap();
        let running = fixture.jobs.get_job_run(&run_id).unwrap().unwrap();
        assert!(running.pid_start_time.is_some(), "{label}");
        worker.kill().unwrap();
        worker.wait().unwrap();

        let path = fixture.stop_evidence(&run_id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        match evidence {
            Evidence::Valid => private(&path, &header(&running, &run_id)),
            Evidence::Missing => {}
            Evidence::WrongRun => private(&path, &header(&running, "jrun-other")),
            Evidence::Shared => {
                private(&path, &header(&running, &run_id));
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            Evidence::Symlink => {
                let target = fixture.root.path().join("elsewhere");
                private(&target, &header(&running, &run_id));
                std::os::unix::fs::symlink(&target, &path).unwrap();
            }
            Evidence::Oversized => {
                let mut text = header(&running, &run_id);
                text.push_str(&"x".repeat(5000));
                private(&path, &text);
            }
        }

        let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
        let diagnostic = fixture.diagnostic(&run);
        let code = run
            .steps
            .iter()
            .find_map(|step| step.error_code.clone())
            .unwrap_or_default();
        assert!(
            diagnostic.contains("no supervisor observed or recorded its exit status")
                && diagnostic.contains("worker exit time unobserved"),
            "{label}: the finish time stays an upper bound: {diagnostic}"
        );
        if matches!(evidence, Evidence::Valid) {
            assert_eq!(run.state, JobRunState::Held, "{label}: {diagnostic}");
            assert_eq!(code, "operator_stopped", "{label}");
            assert!(
                diagnostic.contains("marked held because the host manager stopped its worker")
                    && diagnostic.contains(
                        "stop evidence: host manager sent signal 15, sent by pid 1 (uid 0, \
                         command 'systemd'), cgroup not recorded"
                    )
                    && !diagnostic.contains("cgroup '/"),
                "{label}: {diagnostic}"
            );
            continue;
        }
        assert_eq!(run.state, JobRunState::Interrupted, "{label}: {diagnostic}");
        assert_eq!(code, "worker_terminated", "{label}");
        assert!(
            diagnostic.contains("stop disposition unknown: "),
            "{label}: {diagnostic}"
        );
        if matches!(evidence, Evidence::Missing) {
            assert!(
                diagnostic
                    .contains("stop disposition unknown: the worker recorded no stop evidence"),
                "{diagnostic}"
            );
            // Valid evidence that arrives after settlement rewrites nothing.
            private(&path, &header(&running, &run_id));
            let again = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
            assert_eq!(again.state, JobRunState::Interrupted);
            assert_eq!(fixture.diagnostic(&again), diagnostic);
        }
    }
}

/// Not a check on its own: the substitute pipeline worker of
/// [`a_terminated_run_names_who_sent_the_signal`] re-executes this binary
/// here, so the worker runs Orbit's own worker entry point.
#[cfg(target_os = "linux")]
#[test]
fn signalled_worker() {
    let (Ok(root), Ok(run_id)) = (
        std::env::var(SIGNALLED_WORKER_ROOT),
        std::env::var(SIGNALLED_WORKER_RUN),
    ) else {
        return;
    };
    let _ =
        orbit_core::app::run::execute_pipeline_run_worker(&runtime_at(Path::new(&root)), &run_id);
}

/// The sender cgroup a worker records for the calling process: its unified
/// (`0::`) path with each byte outside printable non-space ASCII replaced by
/// `_`, at most [`SENDER_CGROUP_MAX_BYTES`] bytes. `None` when the host's
/// `/proc/self/cgroup` has no unified entry (a cgroup v1 host): the worker then
/// records an empty `sender_cgroup=`, and the run says `cgroup not recorded`.
#[cfg(target_os = "linux")]
fn recorded_sender_cgroup() -> Option<String> {
    let proc_cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let path = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?;
    (!path.is_empty()).then(|| {
        path.bytes()
            .take(SENDER_CGROUP_MAX_BYTES)
            .map(|byte| match byte {
                0x21..=0x7e => char::from(byte),
                _ => '_',
            })
            .collect()
    })
}

/// How a run or an exit row names the sender's cgroup.
#[cfg(target_os = "linux")]
fn cgroup_clause(cgroup: Option<&str>) -> String {
    cgroup.map_or_else(
        || "cgroup not recorded".to_string(),
        |cgroup| format!("cgroup '{cgroup}'"),
    )
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminated_run_names_who_sent_the_signal() {
    if !isolated("worker_exit_diagnostic::a_terminated_run_names_who_sent_the_signal") {
        return;
    }
    let fixture = Fixture::new();
    // `env` execs, so the recorded PID is the worker the supervisor reaps.
    install_substitute_pipeline_worker([
        "/usr/bin/env".to_string(),
        format!("{SIGNALLED_WORKER_ROOT}={}", fixture.root.path().display()),
        format!(
            "{SIGNALLED_WORKER_RUN}={}",
            orbit_core::test_support::RUN_ID_PLACEHOLDER
        ),
        std::env::current_exe().unwrap().display().to_string(),
        "--exact".to_string(),
        "worker_exit_diagnostic::signalled_worker".to_string(),
        "--nocapture".to_string(),
        "--test-threads=1".to_string(),
    ]);
    let run_id =
        orbit_core::app::run::submit_job_run(&fixture.runtime, JOB, json!({}), Some("test"))
            .unwrap()
            .run_id;
    let pid = fixture.running_pid(&run_id);

    // No cancellation request: this process is the unexplained sender.
    // SAFETY: the fixture owns `pid`; SIGTERM only ends that process.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) }, 0);
    let workspace: &Path = &fixture.runtime.base().paths().repo_root;
    wait_for("the supervisor's settlement", || {
        pipeline_worker_observer_completed(workspace, &run_id, pid).then_some(())
    });

    let sender = std::process::id();
    // SAFETY: `getuid` only reads this process's credentials.
    let uid = unsafe { libc::getuid() };
    let command = std::fs::read_to_string("/proc/self/comm").unwrap();
    let command = command.trim();
    let cgroup = recorded_sender_cgroup();
    let expected_cgroup_field = format!(
        "sender_cgroup={} sender_comm={command}",
        cgroup.as_deref().unwrap_or_default()
    );
    let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
    assert_eq!(run.state, JobRunState::Interrupted, "{run:?}");
    let step = run
        .steps
        .iter()
        .find(|step| step.error_message.is_some())
        .unwrap_or_else(|| panic!("run {run_id} has no diagnostic: {run:?}"));
    assert_eq!(
        step.error_code.as_deref(),
        Some("worker_terminated"),
        "{run:?}"
    );
    let diagnostic = step.error_message.as_deref().unwrap();
    assert!(
        diagnostic.contains(&format!(
            "exited with status signal: {} (SIGTERM) (sent by pid {sender} (uid {uid}, command \
             '{command}'), {})",
            libc::SIGTERM,
            cgroup_clause(cgroup.as_deref())
        )),
        "the run names the SIGTERM's sender and cgroup: {diagnostic}"
    );

    let worker_log = std::fs::read_to_string(
        fixture
            .runtime
            .base()
            .paths()
            .logs_dir
            .join(format!("{run_id}.worker.log")),
    )
    .unwrap();
    assert!(
        worker_log.contains(&expected_cgroup_field),
        "worker log records sender cgroup before comm: {worker_log}"
    );
    let stop_evidence = std::fs::read_to_string(fixture.stop_evidence(&run_id)).unwrap();
    assert!(
        stop_evidence.contains(&expected_cgroup_field),
        "stop evidence records sender cgroup before comm: {stop_evidence}"
    );

    let exit = orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        Some("pipeline.worker.exited".into()),
        None,
        None,
        20,
    )
    .unwrap()
    .into_iter()
    .find(|row| row.target_id.as_deref() == Some(run_id.as_str()))
    .expect("the supervisor recorded the worker's exit");
    let exit: serde_json::Value =
        serde_json::from_str(exit.arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(exit["worker_pid"], pid, "{exit}");
    assert_eq!(
        exit["signal"],
        libc::SIGTERM,
        "the worker still died from the signal: {exit}"
    );
    assert_eq!(exit["signal_sender"]["pid"], sender, "{exit}");
    assert_eq!(exit["signal_sender"]["uid"], uid, "{exit}");
    assert_eq!(exit["signal_sender"]["command"], command, "{exit}");
    // The exit row keeps the cgroup as `null` when the host records none.
    let expected_cgroup = cgroup
        .as_deref()
        .map_or(serde_json::Value::Null, |cgroup| json!(cgroup));
    assert_eq!(exit["signal_sender"]["cgroup"], expected_cgroup, "{exit}");
}

/// The submitting process need not survive a detached worker. Reconcile a
/// real worker reaped outside Orbit, after its scope and supervisor evidence
/// are unavailable, using the worker's own durable lifecycle and signal log.
#[cfg(target_os = "linux")]
#[test]
fn reconciliation_keeps_worker_provenance_without_a_supervisor_exit_row() {
    if !isolated(
        "worker_exit_diagnostic::reconciliation_keeps_worker_provenance_without_a_supervisor_exit_row",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let run_id = fixture
        .jobs
        .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
        .unwrap()
        .run_id;
    let mut worker = fixture.spawn_unobserved_worker(&run_id);
    let pid = fixture.running_pid(&run_id);
    assert_eq!(worker.pid(), pid);
    // The entry record should not be lost behind a large log either.
    use std::io::Write;
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(
            fixture
                .runtime
                .base()
                .paths()
                .logs_dir
                .join(format!("{run_id}.worker.log")),
        )
        .unwrap();
    log.write_all(&vec![b' '; 32 * 1024]).unwrap();
    log.write_all(b"\n").unwrap();
    worker.signal_group(libc::SIGTERM).unwrap();
    let status = wait_for("the unobserved worker's exit", || {
        worker.child_mut().try_wait().unwrap()
    });
    assert!(!status.success());
    worker.mark_reaped();
    let run = wait_for("orphan reconciliation after startup grace", || {
        let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
        run.state.is_terminal().then_some(run)
    });
    assert_eq!(run.state, JobRunState::Interrupted);
    let diagnostic = fixture.diagnostic(&run);
    assert!(
        diagnostic.contains("no supervisor observed or recorded its exit status"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains(&format!("worker pid {pid} entered at")),
        "worker lifetime must survive loss of its reaper: {diagnostic}"
    );
    assert!(
        diagnostic.contains(&format!("parent pid {}", std::process::id())),
        "{diagnostic}"
    );
    let cgroup = recorded_sender_cgroup();
    assert!(
        diagnostic.contains(&format!(
            "signal=15 worker_pid={pid} sender_pid={}",
            std::process::id()
        )) && diagnostic.contains(&format!(
            "sender_cgroup={} sender_comm=",
            cgroup.as_deref().unwrap_or_default()
        )),
        "captured signal provenance and cgroup must reach the run failure: {diagnostic}"
    );
    assert!(
        diagnostic.contains(&format!(
            "stop disposition unknown: signal 15 was sent by pid {}",
            std::process::id()
        )) && diagnostic.contains(&cgroup_clause(cgroup.as_deref()))
            && diagnostic.contains("not the host manager"),
        "a generic SIGTERM is no host-manager stop: {diagnostic}"
    );
    assert_eq!(
        run.steps.iter().find_map(|step| step.error_code.as_deref()),
        Some("worker_terminated")
    );
}

/// Not a check on its own: a process whose kernel `comm` is `systemd` sends
/// SIGTERM, then stays alive until the worker's handler has written its
/// stop evidence, so the handler reads that `comm`.
#[cfg(target_os = "linux")]
#[test]
fn host_manager_named_sender() {
    let (Ok(target), Ok(evidence)) = (std::env::var(SENDER_TARGET), std::env::var(SENDER_EVIDENCE))
    else {
        return;
    };
    let target: libc::pid_t = target.parse().unwrap();
    // The process comm is the thread-group leader's, not this test thread's.
    std::fs::write(
        format!("/proc/self/task/{}/comm", std::process::id()),
        "systemd",
    )
    .unwrap();
    // SAFETY: the fixture owns `target`; SIGTERM only ends that worker.
    assert_eq!(unsafe { libc::kill(target, libc::SIGTERM) }, 0);
    wait_for("the worker's stop evidence", || {
        std::fs::read_to_string(&evidence)
            .ok()
            .filter(|text| text.contains("orbit pipeline worker terminating signal:"))
    });
}

/// [ORB-32007] A reboot stops the submitter with its worker: no supervisor
/// reaps the worker or records its exit, and its scope is gone. A real
/// worker signalled by a `systemd`-named process leaves its own bound stop
/// evidence, and reconciliation holds the run under `operator_stopped`
/// without reading the journal, its exit time still unobserved.
#[cfg(target_os = "linux")]
#[test]
fn reconciliation_holds_a_host_stopped_worker_whose_exit_audit_was_lost() {
    if !isolated(
        "worker_exit_diagnostic::reconciliation_holds_a_host_stopped_worker_whose_exit_audit_was_lost",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let run_id = fixture
        .jobs
        .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
        .unwrap()
        .run_id;
    let mut worker = fixture.spawn_unobserved_worker(&run_id);
    let pid = fixture.running_pid(&run_id);
    assert_eq!(worker.pid(), pid);

    let evidence = fixture.stop_evidence(&run_id);
    let sender_output = fixture.root.path().join("sender");
    std::fs::create_dir_all(&sender_output).unwrap();
    let mut sender = std::process::Command::new(std::env::current_exe().unwrap());
    sender
        .args([
            "--exact",
            "worker_exit_diagnostic::host_manager_named_sender",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(SENDER_TARGET, pid.to_string())
        .env(SENDER_EVIDENCE, &evidence);
    let sent = orbit_common::test_env::run_child_test(
        &mut sender,
        "worker_exit_diagnostic::host_manager_named_sender",
        &sender_output,
    );
    orbit_common::test_env::assert_child_test_passed(
        "worker_exit_diagnostic::host_manager_named_sender",
        sent.status,
        &sent.stdout,
        &sent.stderr,
    );
    let status = wait_for("the host-stopped worker's exit", || {
        worker.child_mut().try_wait().unwrap()
    });
    worker.mark_reaped();
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(libc::SIGTERM),
            "it died from the signal"
        );
    }
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(&evidence).unwrap();
        assert!(metadata.is_file());
        assert_eq!(
            metadata.mode() & 0o777,
            0o600,
            "the evidence file is private"
        );
    }

    let run = wait_for("orphan reconciliation after startup grace", || {
        let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
        run.state.is_terminal().then_some(run)
    });
    let diagnostic = fixture.diagnostic(&run);
    assert_eq!(run.state, JobRunState::Held, "{diagnostic}");
    assert_eq!(
        run.steps.iter().find_map(|step| step.error_code.as_deref()),
        Some("operator_stopped")
    );
    // The sender is a child of this process, so it shares this process's
    // cgroup and uid.
    let cgroup = recorded_sender_cgroup();
    // SAFETY: `getuid` only reads this process's credentials.
    let uid = unsafe { libc::getuid() };
    assert!(
        diagnostic.contains("no supervisor observed or recorded its exit status")
            && diagnostic.contains("stop evidence: host manager sent signal 15")
            && diagnostic.contains(&format!("(uid {uid}, command 'systemd')"))
            && diagnostic.contains(&cgroup_clause(cgroup.as_deref())),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("worker exit time unobserved"),
        "stop evidence is no exit timing authority: {diagnostic}"
    );
}

/// An exit audit is best-effort during a store outage. Remove the isolated
/// fixture's audit after the reap, before reconciliation, to reproduce the
/// same missing-row boundary without creating host load or lock contention.
#[cfg(target_os = "linux")]
#[test]
fn reconciliation_recovers_a_reaped_status_when_the_exit_audit_is_missing() {
    if !isolated(
        "worker_exit_diagnostic::reconciliation_recovers_a_reaped_status_when_the_exit_audit_is_missing",
    ) {
        return;
    }
    let fixture = Fixture::new();
    install_substitute_pipeline_worker([
        "/usr/bin/env".to_string(),
        format!("{SIGNALLED_WORKER_ROOT}={}", fixture.root.path().display()),
        format!(
            "{SIGNALLED_WORKER_RUN}={}",
            orbit_core::test_support::RUN_ID_PLACEHOLDER
        ),
        std::env::current_exe().unwrap().display().to_string(),
        "--exact".to_string(),
        "worker_exit_diagnostic::signalled_worker".to_string(),
        "--nocapture".to_string(),
        "--test-threads=1".to_string(),
    ]);
    let (at_reap, reaped) = mpsc::sync_channel(1);
    let (resume, continue_observer) = mpsc::sync_channel(1);
    install_worker_reap_hook(WorkerReapPhase::AfterExitRecorded, move |_| {
        at_reap.send(()).unwrap();
        let _ = continue_observer.recv_timeout(DEADLINE);
    });
    let run_id = orbit_core::app::run::submit_job_run(&fixture.runtime, JOB, json!({}), None)
        .unwrap()
        .run_id;
    let pid = fixture.running_pid(&run_id);
    kill(pid);
    reaped.recv_timeout(DEADLINE).unwrap();
    assert!(
        fixture
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.audit_event()
                    .prune(&(Utc::now() + chrono::Duration::seconds(1)))
            })
            .unwrap()
            > 0
    );
    let reconciled = wait_for("reconciliation with a missing exit audit", || {
        let run = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
        run.state.is_terminal().then_some(run)
    });
    resume.send(()).unwrap();
    wait_for("the supervisor's settlement", || {
        pipeline_worker_observer_completed(&fixture.runtime.base().paths().repo_root, &run_id, pid)
            .then_some(())
    });
    let diagnostic = fixture.diagnostic(&reconciled);
    assert!(
        diagnostic.contains("recovered from worker log; exit audit unavailable"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains(&format!("reaped pid {pid} at")) && diagnostic.contains("SIGKILL"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("no supervisor observed or recorded its exit status"),
        "{diagnostic}"
    );
    assert_eq!(reconciled.state, JobRunState::Interrupted);
    assert_eq!(
        reconciled
            .steps
            .iter()
            .find_map(|step| step.error_code.as_deref()),
        Some("worker_terminated")
    );
}

/// The supervisor must wait until the child enters its own scope before
/// persisting scope evidence, even when its parent is another worker.
#[cfg(target_os = "linux")]
#[test]
fn worker_claim_records_only_its_own_scope_after_scope_changes() {
    if !isolated(
        "worker_exit_diagnostic::worker_claim_records_only_its_own_scope_after_scope_changes",
    ) {
        return;
    }
    use orbit_core::test_support::install_worker_scope_hook;
    use orbit_store::contract::AuditEventFilter;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fixture = Fixture::new();
    let (entered, started) = mpsc::sync_channel(1);
    let (resume, proceed) = mpsc::sync_channel(1);
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    install_worker_scope_hook(move |run_id| {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            entered.send(()).unwrap();
            proceed.recv_timeout(DEADLINE).unwrap();
        }
        let unit = match call {
            0 => "orbit-worker-sibling-abcdef12.scope".to_string(),
            1 => format!("orbit-script-{run_id}-abcdef12.scope"),
            2 => "other.service".to_string(),
            _ => format!("orbit-worker-{run_id}-abcdef12.scope"),
        };
        format!("0::/user.slice/{unit}\n")
    });
    install_substitute_pipeline_worker([
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(
            "echo $$ > '{}'; exec sleep 60",
            fixture
                .pid_file(orbit_core::test_support::RUN_ID_PLACEHOLDER)
                .display()
        ),
    ]);
    let run_id = orbit_core::app::run::submit_job_run(&fixture.runtime, JOB, json!({}), None)
        .unwrap()
        .run_id;
    let pid = wait_for("worker pid", || {
        std::fs::read_to_string(fixture.pid_file(&run_id))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
    });
    fixture
        .jobs
        .mark_job_run_running(&run_id, Utc::now(), pid)
        .unwrap();
    started.recv_timeout(DEADLINE).unwrap();
    resume.send(()).unwrap();
    let unit = format!("orbit-worker-{run_id}-abcdef12.scope");
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    wait_for("own worker scope audit", || {
        let rows = store
            .read()
            .unwrap()
            .audit_event()
            .list(&AuditEventFilter {
                tool_name: Some("pipeline.worker.claimed".into()),
                job_run_id: Some(run_id.clone()),
                ..Default::default()
            })
            .unwrap();
        rows.iter()
            .any(|row| {
                row.arguments_json
                    .as_deref()
                    .is_some_and(|args| args.contains(&unit))
            })
            .then_some(())
    });
    assert!(count.load(Ordering::SeqCst) >= 4);
    kill(pid);
    let workspace = &fixture.runtime.base().paths().repo_root;
    wait_for("worker observer", || {
        pipeline_worker_observer_completed(workspace, &run_id, pid).then_some(())
    });
}
