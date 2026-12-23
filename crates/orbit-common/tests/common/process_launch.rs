//! A child whose start is recorded runs nothing before its record is written.

use orbit_common::process::Launch;
use orbit_common::process::identity::process_is_alive;
use orbit_common::test_env::run_child_test;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HOLD: Duration = Duration::from_millis(400);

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
    let recorded = std::sync::Mutex::new(None);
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
