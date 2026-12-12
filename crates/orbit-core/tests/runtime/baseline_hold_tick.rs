//! [ORB-14823] The owner's clock tick never runs a baseline-red hold's
//! required command under the host's sweep lock. It judges each hold from
//! recorded base results and leaves a base tip nobody has checked to one
//! detached `baseline_hold_refresh_pipeline` run, which records the verdict.
//! Ticks while that run's check is in flight still fire routines and
//! auto-tasks.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{RoutineMachineIdentity, SweepOptions, SweepOutcome};
use orbit_core::app::task;
use orbit_core::app::task::BASELINE_HOLD_REFRESH_JOB;
use orbit_core::runtime::OrbitRuntime;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::JobRunState;
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::review_baseline_hold::{git, held_on_red_base};
use super::review_gate_audit::Fixture;

const SHIPPED_JOB: &str = include_str!("../../assets/jobs/baseline_hold_refresh_pipeline.yaml");

const SHIPPED_ACTIVITY: &str = include_str!("../../assets/activities/refresh_baseline_holds.yaml");

const ROUTINE: &str = "every-minute";

const AUTO_TASK: &str = "every-minute-duty";

/// The marker the base check writes and the FIFO it blocks reading, in the
/// Git common directory, which every checkout of the repository shares.
const STARTED: &str = "base-check-started";

const RELEASE: &str = "base-check-release";

const RUNS: &str = "base-check-runs.log";

struct SingleWorkspace(OrbitRuntime);

impl RoutineWorkspaceProvider for SingleWorkspace {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.0.workspace_id()?,
            name: "hold-workspace".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            entries: vec![(workspace, self.0.run().clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

fn common_dir(fixture: &Fixture) -> PathBuf {
    fixture.repo.join(".git").canonicalize().unwrap()
}

/// Move `main` to a check that logs each run, then runs `body`.
fn move_base(fixture: &Fixture, body: &str) {
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(
        fixture.repo.join("check.sh"),
        format!(
            "#!/bin/sh\ncommon=\"$(git rev-parse --path-format=absolute --git-common-dir)\"\n\
             echo run >> \"$common/{RUNS}\"\n{body}"
        ),
    )
    .unwrap();
    git(
        &fixture.repo,
        &["commit", "--quiet", "-am", "move the base"],
    );
    git(&fixture.repo, &["checkout", "--quiet", "candidate"]);
}

fn base_check_runs(fixture: &Fixture) -> usize {
    std::fs::read_to_string(common_dir(fixture).join(RUNS))
        .map(|log| log.lines().count())
        .unwrap_or(0)
}

#[cfg(unix)]
struct OwnedSubstitute {
    run: String,
    pid: u32,
    control: std::net::TcpStream,
    released: bool,
}

/// Owns every substitute worker dispatched for a fixture. On Unix the
/// workers use the owned handshake: each connects, reports `run pid`, and
/// blocks on a release byte before polling its marker. A worker is only
/// released after the test writes its marker, and release waits until the
/// startup observer has reaped it, so no worker can outlive its marker or
/// the fixture root. Drop releases any worker left behind by a failed
/// assertion on a best-effort basis without masking the original panic.
struct WorkerGuard {
    #[cfg(unix)]
    listener: std::net::TcpListener,
    #[cfg(unix)]
    workers: std::sync::Mutex<Vec<OwnedSubstitute>>,
    #[cfg(unix)]
    accept_lock: std::sync::Mutex<()>,
    root: PathBuf,
    #[cfg(unix)]
    repo_root: PathBuf,
}

impl WorkerGuard {
    fn install(fixture: &Fixture) -> Self {
        #[cfg(unix)]
        {
            let listener =
                crate::worker_fixture::install_owned(&fixture._root.path().join("ran-{run_id}"));
            Self {
                listener,
                workers: std::sync::Mutex::new(Vec::new()),
                accept_lock: std::sync::Mutex::new(()),
                root: fixture._root.path().to_path_buf(),
                repo_root: fixture.runtime.paths().repo_root.clone(),
            }
        }
        #[cfg(not(unix))]
        {
            crate::worker_fixture::install(
                fixture._root.path().join("ran-{run_id}").as_path(),
                "created",
            );
            Self {
                root: fixture._root.path().to_path_buf(),
            }
        }
    }

    #[cfg(unix)]
    fn accept_one(&self) -> bool {
        use std::io::{BufRead, BufReader};
        let _accepting = self.accept_lock.lock().unwrap();
        let (socket, _) = match self.listener.accept() {
            Ok(accepted) => accepted,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
                return false;
            }
            Err(error) => panic!("substitute worker accept: {error}"),
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut identity = String::new();
        reader.read_line(&mut identity).unwrap();
        let (run, pid) = identity
            .trim()
            .split_once(' ')
            .unwrap_or_else(|| panic!("substitute worker identity: {identity:?}"));
        let pid: u32 = pid.parse().unwrap();
        self.workers.lock().unwrap().push(OwnedSubstitute {
            run: run.to_string(),
            pid,
            control: reader.into_inner(),
            released: false,
        });
        true
    }

    fn own(&self, run: &str) {
        #[cfg(unix)]
        {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !self
                .workers
                .lock()
                .unwrap()
                .iter()
                .any(|worker| worker.run == run)
            {
                assert!(
                    Instant::now() < deadline,
                    "substitute worker for {run} did not connect"
                );
                self.accept_one();
            }
        }
        #[cfg(not(unix))]
        let _ = run;
    }

    #[cfg(unix)]
    fn release_owned(&self, run: &str) -> Result<(), String> {
        use std::io::Write;
        let pid = {
            let mut workers = self.workers.lock().unwrap();
            let worker = workers
                .iter_mut()
                .find(|worker| worker.run == run)
                .ok_or_else(|| format!("substitute worker for {run} is not owned"))?;
            if !worker.released {
                std::fs::write(self.root.join(format!("ran-{run}")), "")
                    .map_err(|error| format!("write release marker for {run}: {error}"))?;
                worker
                    .control
                    .write_all(&[1])
                    .map_err(|error| format!("release substitute worker {run}: {error}"))?;
                worker.released = true;
            }
            worker.pid
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !orbit_core::test_support::pipeline_worker_observer_completed(
            &self.repo_root,
            run,
            pid,
        ) {
            if Instant::now() >= deadline {
                return Err(format!("substitute worker {run} pid={pid} was not reaped"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn release(&self, run: &str) {
        #[cfg(unix)]
        {
            self.own(run);
            self.release_owned(run).unwrap();
        }
        #[cfg(not(unix))]
        {
            // Without the Unix handshake the marker is the only release
            // channel; this platform is not exercised by the macOS check.
            std::fs::write(self.root.join(format!("ran-{run}")), "").unwrap();
        }
    }
}

#[cfg(unix)]
impl WorkerGuard {
    fn accept_one_best_effort(&self) -> bool {
        use std::io::{BufRead, BufReader};
        let Ok(_accepting) = self.accept_lock.try_lock() else {
            return false;
        };
        let (socket, _) = match self.listener.accept() {
            Ok(accepted) => accepted,
            Err(_) => return false,
        };
        if socket.set_nonblocking(false).is_err()
            || socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .is_err()
        {
            return false;
        }
        let mut reader = BufReader::new(socket);
        let mut identity = String::new();
        if reader.read_line(&mut identity).is_err() {
            return false;
        }
        let Some((run, pid)) = identity.trim().split_once(' ') else {
            return false;
        };
        let Ok(pid) = pid.parse() else { return false };
        self.workers.lock().unwrap().push(OwnedSubstitute {
            run: run.to_string(),
            pid,
            control: reader.into_inner(),
            released: false,
        });
        true
    }
}

#[cfg(unix)]
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        // Drain any worker that connected but was never owned, then release
        // every owned worker before the fixture root is deleted.
        let drain_deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < drain_deadline {
            if !self.accept_one_best_effort() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let runs: Vec<String> = self
            .workers
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|worker| !worker.released)
            .map(|worker| worker.run.clone())
            .collect();
        for run in runs {
            let _ = self.release_owned(&run);
        }
    }
}

/// The shipped refresh job and activity, resolvable from the fixture's
/// global catalog. Each dispatched run's substitute worker stays alive until
/// the test has executed the run in process.
fn install_refresh_job(fixture: &Fixture) -> WorkerGuard {
    let guard = WorkerGuard::install(fixture);
    let resources = fixture.runtime.paths().global_dir.join("resources");
    std::fs::create_dir_all(resources.join("activities")).unwrap();
    std::fs::create_dir_all(resources.join("jobs")).unwrap();
    std::fs::write(
        resources.join("activities/refresh_baseline_holds.yaml"),
        SHIPPED_ACTIVITY,
    )
    .unwrap();
    std::fs::write(
        resources.join(format!("jobs/{BASELINE_HOLD_REFRESH_JOB}.yaml")),
        SHIPPED_JOB,
    )
    .unwrap();
    guard
}

/// An every-minute routine and a one-minute auto-task, the clock's own work.
fn install_clock_work(fixture: &Fixture) {
    let resources = fixture.runtime.paths().global_dir.join("resources");
    std::fs::write(
        resources.join("jobs/fixture_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: fixture_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .unwrap();
    let routines = fixture.runtime.shared_root().join("routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join(format!("{ROUTINE}.yaml")),
        format!(
            "schemaVersion: 1\nname: {ROUTINE}\nenabled: true\ntrigger:\n  cron: '* * * * *'\n  \
             missed_run: skip\ntarget: job:fixture_pipeline\npolicy:\n  overlap: allow\n  \
             timeout_minutes: 30\n"
        ),
    )
    .unwrap();
    let auto_tasks = fixture.runtime.paths().local_dir.join("auto_tasks");
    std::fs::create_dir_all(&auto_tasks).unwrap();
    std::fs::write(
        auto_tasks.join(format!("{AUTO_TASK}.yaml")),
        format!(
            "schemaVersion: 1\nname: {AUTO_TASK}\nenabled: true\nschedule:\n  every_minutes: 1\n\
             dedupe: always\ntemplate:\n  title: Fixture duty\n  description: A recurring fixture \
             duty.\n  acceptance_criteria:\n  - The duty is done.\n"
        ),
    )
    .unwrap();
}

fn tick(fixture: &Fixture, now: DateTime<Utc>) -> SweepOutcome {
    orbit_core::test_support::run_sweep_at(
        &fixture.runtime.paths().global_dir,
        SweepOptions::default(),
        RoutineMachineIdentity {
            machine_id: "hold-machine".into(),
            machine_name: "hold-host".into(),
        },
        &SingleWorkspace(fixture.runtime.clone()),
        now,
    )
    .expect("the tick runs")
}

/// Every refresh run, read from the store without reconciling any.
fn refresh_runs(fixture: &Fixture) -> Vec<String> {
    orbit_core::runtime::JobRuns::shared(
        fixture.runtime.sqlite_store().unwrap(),
        fixture.runtime.workspace_id().unwrap(),
    )
    .list_job_runs_filtered(&JobRunQuery {
        job_id: Some(BASELINE_HOLD_REFRESH_JOB.to_string()),
        include_steps: false,
        ..JobRunQuery::default()
    })
    .unwrap()
    .into_iter()
    .map(|run| run.run_id)
    .collect()
}

/// Every verdict recorded on the task since its hold, oldest first.
fn verdicts(fixture: &Fixture) -> Vec<Value> {
    task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == "baseline_red_hold_verdict")
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

/// Run a dispatched refresh run's worker in process, then release its
/// substitute.
fn execute(fixture: &Fixture, workers: &WorkerGuard, run_id: &str) {
    workers.own(run_id);
    let executed = orbit_core::app::run::execute_pipeline_run_worker(fixture.runtime.run(), run_id);
    // Release and reap the substitute even when execution failed, before
    // propagating the failure or checking the run state.
    workers.release(run_id);
    executed.unwrap();
    assert_eq!(
        orbit_core::app::run::show_job_run(fixture.runtime.run(), run_id)
            .unwrap()
            .state,
        JobRunState::Success
    );
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn a_hold_check_runs_off_the_tick_and_ticks_meanwhile_fire_routines_and_auto_tasks() {
    let (fixture, _) = held_on_red_base();
    let workers = install_refresh_job(&fixture);
    install_clock_work(&fixture);
    let common = common_dir(&fixture);
    // The new base passes once it reads a line from a FIFO the test holds
    // open. The test writes that line to release the check. A watchdog
    // writes it after two minutes, so a tick that ran the check inline
    // returns and fails its timing assertion instead of hanging.
    let fifo = common.join(RELEASE);
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo: {made}");
    let mut release = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let (_test_done, test_finished) = std::sync::mpsc::channel::<()>();
    let mut watchdog_end = release.try_clone().unwrap();
    std::thread::spawn(move || {
        if test_finished.recv_timeout(Duration::from_secs(120))
            == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        {
            let _ = std::io::Write::write_all(&mut watchdog_end, b"go\n");
        }
    });
    move_base(
        &fixture,
        &format!("touch \"$common/{STARTED}\"\nread go < \"$common/{RELEASE}\"\nexit 0\n"),
    );
    let slot = Utc::now();

    // The tick reads no recorded result for the new tip, so it dispatches
    // one refresh run and returns without starting the check.
    let started = Instant::now();
    let first = tick(&fixture, slot);
    let elapsed = started.elapsed();
    assert!(!first.lock_busy);
    assert!(
        elapsed < Duration::from_secs(60),
        "the tick waited {elapsed:?} on the held check"
    );
    assert!(
        !common.join(STARTED).exists(),
        "the tick ran the required command"
    );
    let runs = refresh_runs(&fixture);
    assert_eq!(runs.len(), 1, "one refresh run: {runs:?}");
    let run_id = runs[0].clone();
    assert!(verdicts(&fixture).is_empty(), "nothing is judged yet");

    std::thread::scope(|scope| {
        let worker = scope.spawn(|| execute(&fixture, &workers, &run_id));
        wait_for(&common.join(STARTED));

        // While the check runs, the next minute's tick is not lock-busy:
        // the routine fires, the auto-task mints, and no second refresh run
        // starts.
        let busy = tick(&fixture, slot + chrono::Duration::minutes(1));
        assert!(!busy.lock_busy, "{busy:?}");
        let routine = busy
            .reports
            .iter()
            .find(|report| report.routine == ROUTINE)
            .unwrap_or_else(|| panic!("routine not evaluated: {busy:?}"));
        assert_eq!(routine.action, "fired", "{routine:?}");
        let duty = busy
            .auto_task_reports
            .iter()
            .find(|report| report.name == AUTO_TASK)
            .unwrap_or_else(|| panic!("auto-task not evaluated: {busy:?}"));
        assert_eq!(duty.action, "minted", "{duty:?}");
        assert_eq!(refresh_runs(&fixture), vec![run_id.clone()]);
        if let Some(fired) = &routine.run_id {
            workers.release(fired);
        }

        std::io::Write::write_all(&mut release, b"go\n").unwrap();
        worker.join().unwrap();
    });

    // The refresh run recorded the lifting verdict.
    let recorded = verdicts(&fixture);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0]["lifted"], true, "{recorded:?}");
    assert_eq!(base_check_runs(&fixture), 1);

    // A lifted hold needs no more checks.
    tick(&fixture, slot + chrono::Duration::minutes(2));
    assert_eq!(refresh_runs(&fixture), vec![run_id]);
    assert_eq!(verdicts(&fixture).len(), 1);
}

fn a_checked_tip_is_judged_from_its_recorded_result_without_another_run() {
    let (fixture, _) = held_on_red_base();
    let workers = install_refresh_job(&fixture);
    move_base(&fixture, "echo 'test suite::other ... FAILED'\nexit 1\n");
    let deadline = || Instant::now() + Duration::from_secs(60);

    let first = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert_eq!(first.unchecked, vec![fixture.task_id.clone()], "{first:?}");
    let run_id = first.dispatched.clone().expect("a refresh run");
    assert_eq!(base_check_runs(&fixture), 0, "the tick ran the command");
    execute(&fixture, &workers, &run_id);
    let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run_id)
        .unwrap()
        .unwrap()
        .pipeline["refresh"]
        .clone();
    assert_eq!(output["held"][0], fixture.task_id.as_str(), "{output}");
    let recorded = verdicts(&fixture);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0]["lifted"], false, "the new tip still fails");

    // The tip's result is recorded now: the tick judges it the same way,
    // records nothing new and starts no run.
    let next = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert!(next.unchecked.is_empty(), "{next:?}");
    assert_eq!(next.dispatched, None, "{next:?}");
    assert!(
        next.held.is_empty(),
        "an unchanged verdict is not re-recorded"
    );
    assert_eq!(verdicts(&fixture).len(), 1);
    assert_eq!(base_check_runs(&fixture), 1, "the tip ran once");
    assert_eq!(refresh_runs(&fixture), vec![run_id]);
}

/// An inconclusive attempt is distinct from an unattempted tip: repeated
/// sweeps keep the hold without submitting jobs until back-off or a new tip.
fn an_inconclusive_tip_waits_for_backoff_or_a_new_tip_before_another_refresh() {
    let (fixture, _) = held_on_red_base();
    let workers = install_refresh_job(&fixture);
    move_base(&fixture, "exit 127\n");
    let deadline = || Instant::now() + Duration::from_secs(60);

    let first = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert_eq!(first.unchecked, vec![fixture.task_id.clone()], "{first:?}");
    let first_run = first.dispatched.expect("an unattempted tip gets a refresh");
    let live = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert_eq!(live.dispatched, None, "one refresh at a time: {live:?}");
    execute(&fixture, &workers, &first_run);
    assert_eq!(base_check_runs(&fixture), 1);
    let recorded = verdicts(&fixture);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0]["lifted"], false, "inconclusive keeps the hold");

    for _ in 0..3 {
        let next = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
        assert!(
            next.unchecked.is_empty(),
            "attempt already recorded: {next:?}"
        );
        assert_eq!(next.dispatched, None, "inconclusive back-off: {next:?}");
    }
    // A refresh submitted for another hold must respect the same back-off.
    task::refresh_baseline_holds(fixture.runtime.run(), None).unwrap();
    assert_eq!(base_check_runs(&fixture), 1);
    assert_eq!(refresh_runs(&fixture), vec![first_run]);
    assert_eq!(verdicts(&fixture), recorded);

    // Age the persisted attempt instead of sleeping through the back-off.
    let marker = std::fs::read_dir(common_dir(&fixture).join("orbit-baseline"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".hold-inconclusive.json"))
        .expect("the inconclusive hold attempt is persisted");
    let mut attempt: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    attempt["recorded_at"] = serde_json::to_value(Utc::now() - chrono::Duration::days(1)).unwrap();
    std::fs::write(&marker, serde_json::to_vec(&attempt).unwrap()).unwrap();
    let expired = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert_eq!(
        expired.unchecked,
        vec![fixture.task_id.clone()],
        "{expired:?}"
    );
    let retry = expired
        .dispatched
        .expect("expired back-off permits a retry");
    execute(&fixture, &workers, &retry);
    assert_eq!(base_check_runs(&fixture), 2);
    assert_eq!(verdicts(&fixture), recorded, "the verdict stays unchanged");
    let after_retry = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    assert_eq!(after_retry.dispatched, None, "retry renews back-off");
    assert_eq!(refresh_runs(&fixture).len(), 2);

    // A different tip bypasses the recent inconclusive marker immediately.
    move_base(&fixture, "exit 0\n");
    let moved = task::run_baseline_hold_tick(fixture.runtime.run(), deadline()).unwrap();
    let new_tip = moved.dispatched.expect("a new tip is checked immediately");
    execute(&fixture, &workers, &new_tip);
    assert_eq!(base_check_runs(&fixture), 3);
    assert_eq!(refresh_runs(&fixture).len(), 3);
    let recorded = verdicts(&fixture);
    assert_eq!(recorded.last().unwrap()["lifted"], true);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_hold_check_runs_off_the_tick_and_ticks_meanwhile_fire_routines_and_auto_tasks_scenarios,
    a_hold_check_runs_off_the_tick_and_ticks_meanwhile_fire_routines_and_auto_tasks,
    a_checked_tip_is_judged_from_its_recorded_result_without_another_run,
    an_inconclusive_tip_waits_for_backoff_or_a_new_tip_before_another_refresh
);
