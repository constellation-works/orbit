//! Deterministic observer faults against real children and a long-lived parent.
//! Store faults require the private supervision seam (unit admission criterion 2).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_runtime::JobRuns;
use orbit_store::Store;
use orbit_store::contract::*;
use orbit_types::workflow::{JobRun, JobRunState, PipelineState};
use orbit_types::workspace::WorkspacePaths;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Child;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::app::run::SupervisedRuns;
use crate::app::run::pipeline::wait::{sleep_until_worker_exit, worker_exits_seen};
use crate::app::run::pipeline::worker::command::WorkerCommandConfig;
use crate::app::run::pipeline::worker::log::configure_pipeline_worker_stdio;
use crate::app::run::pipeline::worker::supervisor::{PipelineRunHost, PipelineWorkerSupervisor};
use crate::app::run::pipeline::worker::supervisor::{WorkerLaunchError, handoff_worker};
use crate::runtime::event_bus::EventLog;

struct ReadFaultStore {
    inner: Arc<JobRuns>,
    reads: AtomicUsize,
    fail_at: usize,
    missing: bool,
    observed: mpsc::SyncSender<usize>,
    recover: Mutex<mpsc::Receiver<()>>,
}

impl SupervisedRuns for ReadFaultStore {
    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst);
        if read == self.fail_at {
            self.observed.send(read).unwrap();
            return if self.missing {
                Ok(None)
            } else {
                Err(OrbitError::Store(
                    "injected startup observation fault".into(),
                ))
            };
        }
        if read == self.fail_at + 1 {
            self.observed.send(read).unwrap();
            self.recover
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30))
                .unwrap();
        }
        self.inner.get_job_run(run_id)
    }

    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        self.inner.read_run_state(run_id)
    }

    fn complete_job_run_step(
        &self,
        run_id: &str,
        params: &JobRunStepParams,
        held_cause: Option<orbit_types::workflow::HeldStepCause>,
    ) -> Result<bool, OrbitError> {
        self.inner
            .complete_job_run_step_with_cause(run_id, params, held_cause)
    }

    fn record_startup_config_failure(
        &self,
        run: &JobRun,
        failure: &orbit_types::workflow::WorkerStartupConfigFailure,
    ) -> Result<(), OrbitError> {
        SupervisedRuns::record_startup_config_failure(self.inner.as_ref(), run, failure)
    }
}

struct StoreHost(Arc<JobRuns>);

impl PipelineRunHost for StoreHost {
    fn reconciled_run(&self, run_id: &str) -> Result<JobRun, OrbitError> {
        Ok(self.0.get_job_run(run_id)?.unwrap())
    }

    fn providers_stopped(&self, _run_id: &str) -> bool {
        true
    }

    fn terminalize_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        Ok(matches!(
            self.0
                .finalize_job_run_with_outcome(run_id, state, finished_at, Some(0))?,
            JobRunFinalization::Finalized
        ))
    }
}

// Release both rendezvous on assertion unwinds, join the observer, and reap
// even the broken implementation's abandoned child. No signalling or descendants.
struct ObserverCleanup {
    pid: u32,
    child: Option<Child>,
    release: Option<TcpStream>,
    recover: mpsc::SyncSender<()>,
    observer: Option<JoinHandle<()>>,
}

impl Drop for ObserverCleanup {
    fn drop(&mut self) {
        if let Some(stream) = self.release.as_mut() {
            let _ = stream.write_all(b"exit");
        }
        let _ = self.recover.try_send(());
        if let Some(observer) = self.observer.take() {
            let _ = observer.join();
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.wait();
        }
        // ECHILD after a successful observer, otherwise reap its abandoned child.
        unsafe {
            libc::waitpid(self.pid as libc::pid_t, std::ptr::null_mut(), 0);
        }
    }
}

struct RescueHost {
    inner: Arc<JobRuns>,
    preserved: Arc<Mutex<Vec<String>>>,
    provider_probes: Arc<AtomicUsize>,
    defer_provider_probes: usize,
}

impl PipelineRunHost for RescueHost {
    fn reconciled_run(&self, run_id: &str) -> Result<JobRun, OrbitError> {
        Ok(self.inner.get_job_run(run_id)?.unwrap())
    }

    fn providers_stopped(&self, _run_id: &str) -> bool {
        self.provider_probes.fetch_add(1, Ordering::SeqCst) >= self.defer_provider_probes
    }

    fn preserve_rescue_candidate(&self, run_id: &str) -> Option<String> {
        self.preserved.lock().unwrap().push(run_id.to_string());
        Some(format!(
            "rescue candidate kept at `refs/orbit/rescue/{run_id}` (commit `abc123`)"
        ))
    }

    fn terminalize_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        Ok(matches!(
            self.inner
                .finalize_job_run_with_outcome(run_id, state, finished_at, Some(0))?,
            orbit_store::contract::JobRunFinalization::Finalized
        ))
    }
}

#[test]
fn a_closed_observer_channel_stops_and_reaps_the_spawned_child() {
    let (sender, receiver) = mpsc::sync_channel(1);
    drop(receiver);
    // Exec sleep directly: this fixture has no descendants to leak.
    let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let error = handoff_worker(sender, child).unwrap_err();
    assert!(
        matches!(error, WorkerLaunchError::Uncertain(_)),
        "a spawned worker must never be reported as not started"
    );
    // Reaping matters: an unreaped killed child still has a process identity.
    // SAFETY: signal 0 sends nothing and only probes whether `pid`, the child spawned
    // above, still exists; its arguments are plain integers, so no pointer precondition applies.
    assert_eq!(
        unsafe { libc::kill(pid as libc::pid_t, 0) },
        -1,
        "observer handoff failure must stop and reap its worker"
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn store_read_faults_retain_supervision_and_reap_in_a_live_parent() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &store_read_faults_retain_supervision_and_reap_in_a_live_parent,
    )) {
        return;
    }

    // Startup errors, missing startup records, and a fresh-state read fault
    // after a claimed child exits exercise both sides of child.wait.
    for (fail_at, missing) in [(0, false), (0, true), (1, false)] {
        let root = tempfile::tempdir().unwrap();
        let paths = WorkspacePaths::new(
            root.path().to_path_buf(),
            root.path().join(".orbit"),
            root.path().join("global"),
        );
        let database = Store::open_in_memory().unwrap();
        let runs = orbit_runtime::JobRuns::shared(database.clone(), "observer-fixture");
        let run = runs
            .insert_job_run("observer-fixture", 1, Utc::now(), None, None)
            .unwrap();
        let (observed, reads) = mpsc::sync_channel(2);
        let (recover, recovery) = mpsc::sync_channel(1);
        let faults = Arc::new(ReadFaultStore {
            inner: runs.clone(),
            reads: AtomicUsize::new(0),
            fail_at,
            missing,
            observed,
            recover: Mutex::new(recovery),
        });
        let supervisor = PipelineWorkerSupervisor::new(
            faults,
            database,
            paths.clone(),
            EventLog::default(),
            WorkerCommandConfig::for_paths(&paths, &orbit_common::Env::capture()),
            Arc::new(StoreHost(runs.clone())),
        );
        let log_path = root.path().join("worker.log");
        std::fs::File::create(&log_path).unwrap();
        let log_reader = std::fs::File::open(&log_path).unwrap();
        // The socket timeout is only a failure bound; release determines exit.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let child = Command::new("/usr/bin/python3")
            .args([
                "-c",
                r#"
import socket, sys
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=30)
s.sendall(b"ready")
assert s.recv(4) == b"exit"
sys.exit(7)
"#,
                &listener.local_addr().unwrap().port().to_string(),
            ])
            .spawn()
            .unwrap();
        let pid = child.id();
        let mut cleanup = ObserverCleanup {
            pid,
            child: Some(child),
            release: None,
            recover,
            observer: None,
        };
        let (connected, connection) = mpsc::sync_channel(1);
        let accept = thread::spawn(move || {
            connected.send(listener.accept()).unwrap();
        });
        let (mut stream, _) = connection
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();
        accept.join().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut ready = [0; 5];
        stream.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"ready");
        cleanup.release = Some(stream);
        if fail_at == 1 {
            runs.mark_job_run_running(&run.run_id, Utc::now(), pid)
                .unwrap();
        }
        let (finished, completion) = mpsc::sync_channel(1);
        let child = cleanup.child.take().unwrap();
        let run_id = run.run_id.clone();
        let exits = worker_exits_seen();
        cleanup.observer = Some(thread::spawn(move || {
            finished
                .send(supervisor.monitor_startup(&run_id, child, &log_path, log_reader, None))
                .unwrap();
        }));
        if fail_at == 1 {
            cleanup
                .release
                .as_mut()
                .unwrap()
                .write_all(b"exit")
                .unwrap();
        }
        assert_eq!(
            reads.recv_timeout(Duration::from_secs(30)).unwrap(),
            fail_at
        );
        assert_eq!(
            reads.recv_timeout(Duration::from_secs(30)).unwrap(),
            fail_at + 1,
            "a startup read fault must retain an observer that retries"
        );
        if fail_at == 0 {
            // SAFETY: signal 0 sends nothing and only checks that `pid` is still alive; the
            // child is blocked on the release byte this test has not sent, so it has not
            // exited, and its arguments are plain integers, so no pointer precondition applies.
            assert_eq!(
                unsafe { libc::kill(pid as libc::pid_t, 0) },
                0,
                "a read fault must not stop a potentially claimed worker"
            );
            assert_eq!(
                runs.get_job_run(&run.run_id).unwrap().unwrap().state,
                JobRunState::Pending
            );
            cleanup
                .release
                .as_mut()
                .unwrap()
                .write_all(b"exit")
                .unwrap();
        } else {
            assert_reaped(pid);
            assert_eq!(
                runs.get_job_run(&run.run_id).unwrap().unwrap().state,
                JobRunState::Running,
                "settlement needs fresh state even after the child is reaped"
            );
        }
        assert_eq!(
            worker_exits_seen(),
            exits,
            "a wait must not be woken before the observer reaps and settles its worker"
        );
        cleanup.recover.send(()).unwrap();
        completion
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();
        cleanup.observer.take().unwrap().join().unwrap();
        // A wait that read the count before this exit, even one whose sleep
        // starts only now, returns at once; the interval only bounds failure.
        sleep_until_worker_exit(exits, Duration::from_secs(30));
        assert_eq!(
            worker_exits_seen(),
            exits + 1,
            "one reaped worker, one wake"
        );
        let settled = runs.get_job_run(&run.run_id).unwrap().unwrap();
        assert_eq!(
            settled.state,
            if fail_at == 0 {
                JobRunState::Interrupted
            } else {
                JobRunState::Failed
            }
        );
        assert_eq!(
            settled.steps.len(),
            1,
            "abnormal exit must retain its diagnostic"
        );
        assert_reaped(pid);
        // These assertions run while this isolated parent remains alive;
        // parent-process exit cannot accidentally provide the missing reaper.
    }
}

#[test]
fn a_sigterm_stopped_worker_keeps_its_rescue_candidate_before_terminalizing() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_sigterm_stopped_worker_keeps_its_rescue_candidate_before_terminalizing,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = WorkspacePaths::new(
        root.path().to_path_buf(),
        root.path().join(".orbit"),
        root.path().join("global"),
    );
    let database = Store::open_in_memory().unwrap();
    let runs = orbit_runtime::JobRuns::shared(database.clone(), "rescue-fixture");
    let run = runs
        .insert_job_run("rescue-fixture", 1, Utc::now(), None, None)
        .unwrap();
    let preserved = Arc::new(Mutex::new(Vec::new()));
    let supervisor = PipelineWorkerSupervisor::new(
        runs.clone(),
        database,
        paths.clone(),
        EventLog::default(),
        WorkerCommandConfig::for_paths(&paths, &orbit_common::Env::capture()),
        Arc::new(RescueHost {
            inner: runs.clone(),
            preserved: preserved.clone(),
            provider_probes: Arc::new(AtomicUsize::new(0)),
            defer_provider_probes: 0,
        }),
    );
    let log_path = root.path().join("worker.log");
    std::fs::File::create(&log_path).unwrap();
    let log_reader = std::fs::File::open(&log_path).unwrap();
    let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    runs.mark_job_run_running(&run.run_id, Utc::now(), pid)
        .unwrap();
    // SAFETY: SIGTERM to the child this test just spawned; plain integers.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) }, 0);
    supervisor
        .monitor_startup(&run.run_id, child, &log_path, log_reader, None)
        .unwrap();
    assert_eq!(
        preserved.lock().unwrap().as_slice(),
        std::slice::from_ref(&run.run_id),
        "an externally stopped worker's candidate is kept once, before terminalizing"
    );
    let settled = runs.get_job_run(&run.run_id).unwrap().unwrap();
    assert_eq!(settled.state, JobRunState::Interrupted);
    let message = settled
        .steps
        .last()
        .and_then(|step| step.error_message.as_deref())
        .unwrap_or("");
    assert!(
        message.contains(&format!(
            "rescue candidate kept at `refs/orbit/rescue/{}`",
            run.run_id
        )),
        "{message}"
    );
}

#[test]
fn a_sigkilled_worker_keeps_its_rescue_candidate_before_terminalizing() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_sigkilled_worker_keeps_its_rescue_candidate_before_terminalizing,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = WorkspacePaths::new(
        root.path().to_path_buf(),
        root.path().join(".orbit"),
        root.path().join("global"),
    );
    let database = Store::open_in_memory().unwrap();
    let runs = orbit_runtime::JobRuns::shared(database.clone(), "rescue-fixture");
    let run = runs
        .insert_job_run("rescue-fixture", 1, Utc::now(), None, None)
        .unwrap();
    let preserved = Arc::new(Mutex::new(Vec::new()));
    let provider_probes = Arc::new(AtomicUsize::new(0));
    let supervisor = PipelineWorkerSupervisor::new(
        runs.clone(),
        database,
        paths.clone(),
        EventLog::default(),
        WorkerCommandConfig::for_paths(&paths, &orbit_common::Env::capture()),
        Arc::new(RescueHost {
            inner: runs.clone(),
            preserved: preserved.clone(),
            provider_probes: provider_probes.clone(),
            // The first probe still sees a provider: terminalization, and
            // with it preservation, must wait for liveness to clear.
            defer_provider_probes: 1,
        }),
    );
    let log_path = root.path().join("worker.log");
    std::fs::File::create(&log_path).unwrap();
    let log_reader = std::fs::File::open(&log_path).unwrap();
    let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    runs.mark_job_run_running(&run.run_id, Utc::now(), pid)
        .unwrap();
    // SAFETY: SIGKILL to the child this test just spawned; plain integers.
    // SIGKILL cannot be caught, so no sender is ever captured for it.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) }, 0);
    supervisor
        .monitor_startup(&run.run_id, child, &log_path, log_reader, None)
        .unwrap();
    assert!(
        provider_probes.load(Ordering::SeqCst) > 1,
        "preservation must wait until provider liveness clears"
    );
    assert_eq!(
        preserved.lock().unwrap().as_slice(),
        std::slice::from_ref(&run.run_id),
        "an externally SIGKILLed worker's candidate is kept once, before terminalizing"
    );
    let settled = runs.get_job_run(&run.run_id).unwrap().unwrap();
    assert_eq!(
        settled.state,
        JobRunState::Failed,
        "an unknown-sender SIGKILL must not be reclassified as a host-manager stop"
    );
    let step = settled.steps.last().expect("diagnostic step");
    assert_eq!(
        step.error_code.as_deref(),
        None,
        "an unknown sender keeps its unclassified failure code: {:?}",
        step.error_code
    );
    let message = step.error_message.as_deref().unwrap_or("");
    assert!(
        message.contains("sender unknown: the worker captured none"),
        "{message}"
    );
    assert!(
        !message.contains("held because the host manager stopped the worker"),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "rescue candidate kept at `refs/orbit/rescue/{}`",
            run.run_id
        )),
        "{message}"
    );
}

fn assert_reaped(pid: u32) {
    // SAFETY: WNOHANG makes waitpid return at once instead of blocking, and a null status
    // pointer is allowed (waitpid(2) writes status only when it is non-null), so this only
    // queries whether `pid` is still our child.
    assert_eq!(
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) },
        -1,
        "the observer must already have reaped its exact child"
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    // SAFETY: signal 0 sends nothing and only probes existence; the preceding waitpid found no
    // child to reap, so ESRCH is the expected result, and its arguments are plain integers.
    assert_eq!(
        unsafe { libc::kill(pid as libc::pid_t, 0) },
        -1,
        "no live or zombie worker may remain in the long-lived parent"
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

/// Inside a reserved call, a worker's start is a step of that call named by
/// its run id: recorded before the spawn and settled by whether a process
/// started. The worker's own work is its run's, not the call's.
#[test]
fn a_reserved_calls_worker_start_is_its_step_named_by_the_run() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_reserved_calls_worker_start_is_its_step_named_by_the_run,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = WorkspacePaths::new(
        root.path().to_path_buf(),
        root.path().join(".orbit"),
        root.path().join("global"),
    );
    let database = Store::open_in_memory().unwrap();
    database
        .write(|tx| {
            tx.audit_reservation().insert(&AuditReservationParams {
                execution_id: "call".to_string(),
                tool_name: "orbit.run.ship".to_string(),
                entry_point: "mcp".to_string(),
                role: "codex".to_string(),
                workspace_id: None,
                task_id: None,
                job_run_id: None,
                activity_id: None,
                pid: std::process::id(),
                pid_start_time: None,
                peer_pid: None,
                host: None,
                target: Some(AUDIT_RESERVATION_NO_TARGET.to_string()),
                destination_workspace_id: None,
            })
        })
        .unwrap();
    let runs = orbit_runtime::JobRuns::shared(database.clone(), "worker-step-fixture");
    let supervisor = PipelineWorkerSupervisor::new(
        runs.clone(),
        database.clone(),
        paths.clone(),
        EventLog::default(),
        WorkerCommandConfig::for_paths(&paths, &orbit_common::Env::capture()),
        Arc::new(StoreHost(runs.clone())),
    );
    let logs = root.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let start = |program: &str| {
        let run = runs
            .insert_job_run("worker-step-fixture", 1, Utc::now(), None, None)
            .unwrap();
        let mut command = Command::new(program);
        let log = configure_pipeline_worker_stdio(
            &mut command,
            &logs,
            &run.run_id,
            &orbit_common::Env::capture(),
        )
        .unwrap();
        let exits = worker_exits_seen();
        let _steps = orbit_store::AuditStepScope::record_for("call");
        let started = supervisor.spawn_process(&run.run_id, None, command, log);
        if started.is_ok() {
            sleep_until_worker_exit(exits, Duration::from_secs(30));
        }
        (run.run_id, started.map_err(|error| format!("{error:?}")))
    };

    let (started_run, started) = start("/usr/bin/true");
    let pid = started.expect("the worker starts");
    let (refused_run, refused) = start("/nonexistent/orbit-worker-for-steps");
    refused.expect_err("a missing worker program does not start");

    let steps = database.read().unwrap().audit_step().list("call").unwrap();
    let recorded: Vec<_> = steps
        .iter()
        .map(|step| {
            (
                step.kind.as_str(),
                step.target.clone().unwrap_or_default(),
                step.outcome,
            )
        })
        .collect();
    assert_eq!(
        recorded,
        [
            (
                "worker_run",
                format!("run {started_run}"),
                AuditStepOutcome::Committed
            ),
            (
                "worker_run",
                format!("run {refused_run}"),
                AuditStepOutcome::Aborted
            ),
        ],
        "{steps:?}"
    );
    assert_eq!(
        steps[0].receipt.as_deref(),
        Some(format!("started as pid {pid}").as_str())
    );
    assert!(
        steps[1]
            .receipt
            .as_deref()
            .is_some_and(|receipt| receipt.starts_with("not started")),
        "{steps:?}"
    );
}
