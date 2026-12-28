//! A child whose start is recorded runs nothing before its record is written.

use orbit_common::process::Launch;
use orbit_common::process::identity::process_is_alive;
use orbit_common::test_env::run_child_test;
use std::io::{Read as _, Write as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

const HOLD: Duration = Duration::from_millis(400);

/// How long a start that nothing should hold up may take.
const LIMIT: Duration = Duration::from_secs(10);

const LAUNCHER: &str = "process_launch::a_launcher_that_dies_during_its_record_child";

const FOLDER: &str = "ORBIT_TEST_LAUNCH_FOLDER";

fn touch(marker: &Path) -> Command {
    let mut command = Command::new("/usr/bin/touch");
    command.arg(marker).stdin(Stdio::null());
    command
}

#[test]
fn the_child_waits_for_its_record_and_then_runs() {
    let dir = tempfile::tempdir().expect("folder");
    let marker = dir.path().join("ran");
    let recorded = Mutex::new(None);
    let record = |pid| {
        std::thread::sleep(HOLD);
        assert!(!marker.exists(), "the child ran before its record");
        *recorded.lock().expect("pid") = Some(pid);
        Ok(())
    };

    let mut child = Launch::recorded(&record)
        .spawn(touch(&marker))
        .expect("start the child");

    assert_eq!(*recorded.lock().expect("pid"), Some(child.id()));
    assert!(child.wait().expect("wait").success());
    assert!(marker.exists());
}

#[test]
fn a_child_whose_record_fails_never_runs() {
    let dir = tempfile::tempdir().expect("folder");
    let marker = dir.path().join("ran");

    let error = Launch::recorded(&|_| Err(std::io::Error::other("the store is gone")))
        .spawn(touch(&marker))
        .expect_err("no record, no child");

    assert_eq!(error.to_string(), "the store is gone");
    std::thread::sleep(HOLD);
    assert!(!marker.exists(), "an unrecorded child ran");
}

/// Two starts at the same time: each held child has inherited the other one's
/// pipes, so neither may wait for a pipe to close.
#[test]
fn two_starts_whose_records_fail_together_both_return() {
    const ROUNDS: usize = 20;

    let dir = tempfile::tempdir().expect("folder");
    for round in 0..ROUNDS {
        let together = Arc::new(Barrier::new(2));
        let (sender, results) = mpsc::channel();
        let marker = dir.path().join("ran");
        for start in 0..2 {
            let (together, sender, marker) = (together.clone(), sender.clone(), marker.clone());
            // Not joined: a start that hangs must fail this test, not hold it.
            std::thread::spawn(move || {
                let record = |_| {
                    together.wait();
                    // Every other round one of the two panics instead.
                    assert!(start == 0 || round % 2 == 0, "a record that panics");
                    Err(std::io::Error::other("the store is busy"))
                };
                together.wait();
                let started = Launch::recorded(&record).spawn(touch(&marker));
                sender.send(started.map(drop)).expect("the test waits");
            });
        }
        for _ in 0..2 {
            results
                .recv_timeout(LIMIT)
                .unwrap_or_else(|_| panic!("round {round}: a start never returned"))
                .expect_err("no record, no child");
        }
        assert!(!marker.exists(), "round {round}: an unrecorded child ran");
    }
}

/// A start that fails before its child has named itself returns at once, also
/// while another held child has a copy of its pipes.
#[test]
fn a_start_that_fails_early_does_not_wait_for_another_start() {
    let (mut forked, mut say_forked) = std::io::pipe().expect("pipe");
    let (mut may_fail, let_it_fail) = std::io::pipe().expect("pipe");
    let mut failing = Command::new("/usr/bin/true");
    // SAFETY: the closure only reads and writes pipes the child has copies of.
    unsafe {
        failing.pre_exec(move || {
            say_forked.write_all(&[1])?;
            may_fail.read_exact(&mut [0])?;
            Err(std::io::Error::from_raw_os_error(libc::EACCES))
        });
    }
    let (sender, results) = mpsc::channel();
    let results = Mutex::new(results);
    // Not joined: a start that hangs must fail this test, not hold it.
    std::thread::spawn(move || {
        let started = Launch::recorded(&|_| Ok(())).spawn(failing);
        sender.send(started.map(drop)).expect("the test waits");
    });
    forked.read_exact(&mut [0]).expect("the first child exists");

    let error = Launch::recorded(&|_| {
        (&let_it_fail).write_all(&[1])?;
        let started = results.lock().expect("results").recv_timeout(LIMIT);
        // Held until here, whatever came of the other start.
        Err(match started {
            Ok(Err(error)) => error,
            Ok(Ok(())) => std::io::Error::other("the failing start succeeded"),
            Err(error) => std::io::Error::other(error),
        })
    })
    .spawn(Command::new("/usr/bin/true"))
    .expect_err("its record fails");

    assert_eq!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied,
        "{error}"
    );
}

#[test]
fn a_program_that_cannot_start_reports_its_own_error() {
    let error = Launch::recorded(&|_| Ok(()))
        .spawn(Command::new("/nonexistent/program"))
        .expect_err("no such program");

    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

/// The launcher dies while it writes the record, as a run's worker does when
/// the run is cancelled: the child it had already forked ends without running.
#[test]
fn a_child_whose_launcher_dies_before_the_record_never_runs() {
    let dir = tempfile::tempdir().expect("folder");
    let logs = tempfile::tempdir().expect("log folder");
    let mut launcher = Command::new(std::env::current_exe().expect("test binary"));
    launcher
        .args(["--exact", LAUNCHER, "--ignored", "--test-threads=1"])
        .env(FOLDER, dir.path());

    let output = run_child_test(&mut launcher, LAUNCHER, logs.path());

    assert_eq!(output.status.signal(), Some(libc::SIGKILL), "{output:?}");
    let pid: u32 = std::fs::read_to_string(dir.path().join("pid"))
        .expect("the child was forked")
        .parse()
        .expect("pid");
    let deadline = Instant::now() + Duration::from_secs(30);
    while process_is_alive(pid) {
        assert!(Instant::now() < deadline, "the child outlived its launcher");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!dir.path().join("ran").exists(), "an unrecorded child ran");
}

#[test]
#[ignore = "isolated child entry point"]
fn a_launcher_that_dies_during_its_record_child() {
    let Some(folder) = std::env::var_os(FOLDER) else {
        return;
    };
    let folder = Path::new(&folder);
    let record = |pid: u32| {
        assert!(process_is_alive(pid), "the child waits for its record");
        std::fs::write(folder.join("pid"), pid.to_string())?;
        // SAFETY: `kill` takes no pointers; the signal ends this process.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        unreachable!("SIGKILL returned")
    };
    let mut child = touch(&folder.join("ran"));
    // Outside the launcher's group, which the test runner cleans up.
    child.process_group(0);
    let _ = Launch::recorded(&record).spawn(child);
}
