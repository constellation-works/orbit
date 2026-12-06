use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::fs::io::{FileLockOptions, acquire_exclusive_file_lock, read_file_lock_holder};

/// Exact libtest name of the ignored helper `crash_holder_child`, re-exec'd as a
/// child process by [`sigkilled_holder_releases_lock`]. Keep in sync with the
/// module path.
#[cfg(unix)]
const CRASH_CHILD_TEST: &str = "fs::io::tests::lock::crash_holder_child";

/// [ORB-12029]: the previous implementation checked `symlink_metadata` on the
/// resolved candidate and opened it in a later, unguarded `File::open` — a
/// final component swapped to a symlink in between would be followed by that
/// open, exposing the swapped target's content. This deterministically
/// installs that swap between path resolution and the open (rather than
/// relying on a real race window) to prove `O_NOFOLLOW` rejects it instead of
/// reading through.
#[cfg(unix)]
#[test]
fn read_file_lock_holder_rejects_a_final_symlink_swapped_after_the_path_check() {
    use crate::fs::file_lock::read_file_lock_holder_after_resolve;

    let root = tempfile::tempdir().expect("root tempdir");
    let lock_path = root.path().join(".task.yaml.lock");
    let checked_body = br#"{"pid":1,"acquired_at":"2026-01-01T00:00:00Z","label":"checked"}"#;
    std::fs::write(&lock_path, checked_body).expect("write checked holder");

    let outside = tempfile::tempdir().expect("outside tempdir");
    let outside_path = outside.path().join("outside.json");
    let outside_body = br#"{"pid":2,"acquired_at":"2026-01-01T00:00:00Z","label":"outside"}"#;
    std::fs::write(&outside_path, outside_body).expect("write outside holder");

    let preserved_path = root.path().join("checked-holder.json");

    let holder = read_file_lock_holder_after_resolve(&lock_path, |checked_path| {
        std::fs::rename(checked_path, &preserved_path).expect("preserve checked holder");
        std::os::unix::fs::symlink(&outside_path, checked_path).expect("install swapped symlink");
    });

    assert!(
        holder.is_none(),
        "the no-follow open must reject the swapped final symlink"
    );
    assert_eq!(
        std::fs::read(&preserved_path).expect("read preserved checked holder"),
        checked_body,
        "the originally checked file must be untouched"
    );
    assert_eq!(
        std::fs::read(&outside_path).expect("read outside holder"),
        outside_body,
        "the outside file must never be read or written through the swap"
    );
}

#[cfg(unix)]
#[test]
fn read_file_lock_holder_does_not_block_on_a_fifo_swapped_after_the_path_check() {
    let root = tempfile::tempdir().expect("root tempdir");
    let lock_path = root.path().join(".task.yaml.lock");
    std::fs::write(&lock_path, br#"{"pid":1}"#).expect("write checked holder");
    let stage_path = root.path().join("fifo-reader-stage");
    let mut child = start_fifo_reader(&lock_path, &stage_path, false);

    wait_for_fifo_stage(&mut child, &stage_path, Duration::from_secs(1));
    wait_for_fifo_reader_completion(&mut child, Duration::from_secs(1));
}

/// A deliberately blocking open exercises the timeout cleanup path used by
/// the FIFO regression without leaving a test worker behind.
#[cfg(unix)]
#[test]
fn read_file_lock_holder_fifo_controlled_block_is_terminated_and_joined() {
    let root = tempfile::tempdir().expect("root tempdir");
    let lock_path = root.path().join(".task.yaml.lock");
    std::fs::write(&lock_path, br#"{"pid":1}"#).expect("write checked holder");

    let stage_path = root.path().join("fifo-reader-stage");
    let mut child = start_fifo_reader(&lock_path, &stage_path, true);

    wait_for_fifo_stage(&mut child, &stage_path, Duration::from_secs(1));
    assert_fifo_reader_times_out_and_is_joined(&mut child, Duration::from_millis(100));
}

#[cfg(unix)]
fn start_fifo_reader(
    lock_path: &std::path::Path,
    stage_path: &std::path::Path,
    use_unsafe_blocking_open: bool,
) -> std::process::Child {
    crate::test_env::assert_child_test_exists(
        "fs::io::tests::lock::read_file_lock_holder_fifo_reader_child",
    );
    let test_binary = std::env::current_exe().expect("locate test binary");
    let mut command = std::process::Command::new(test_binary);
    command
        .arg("fs::io::tests::lock::read_file_lock_holder_fifo_reader_child")
        .arg("--exact")
        .arg("--ignored")
        .arg("--nocapture")
        .env("ORBIT_FIFO_READER_LOCK_PATH", lock_path)
        .env("ORBIT_FIFO_READER_STAGE_PATH", stage_path);
    if use_unsafe_blocking_open {
        command.env("ORBIT_FIFO_READER_UNSAFE_BLOCKING_OPEN", "1");
    }
    command.spawn().expect("start controlled FIFO reader")
}

#[cfg(unix)]
fn wait_for_fifo_stage(
    child: &mut std::process::Child,
    stage_path: &std::path::Path,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(stage) = std::fs::read_to_string(stage_path) {
            if stage == "fifo-ready" {
                return;
            }
            terminate_fifo_reader(child);
            panic!("FIFO setup failed before mkfifo readiness: {stage}");
        }

        if let Some(status) = child.try_wait().expect("poll FIFO reader") {
            panic!("FIFO setup exited before mkfifo readiness: {status}");
        }
        if Instant::now() >= deadline {
            terminate_fifo_reader(child);
            panic!("FIFO setup (remove/mkfifo) did not report readiness before timeout");
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn wait_for_fifo_reader_completion(child: &mut std::process::Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll FIFO reader") {
            assert!(
                status.success(),
                "FIFO reader failed after the swap completed: {status}"
            );
            return;
        }
        if Instant::now() >= deadline {
            terminate_fifo_reader(child);
            panic!("FIFO reader did not complete after the swap before timeout");
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn assert_fifo_reader_times_out_and_is_joined(child: &mut std::process::Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll FIFO reader") {
            panic!("unsafe FIFO reader unexpectedly completed: {status}");
        }
        if Instant::now() >= deadline {
            terminate_fifo_reader(child);
            return;
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn terminate_fifo_reader(child: &mut std::process::Child) {
    child.kill().expect("terminate FIFO reader after timeout");
    child.wait().expect("join terminated FIFO reader");
}

/// Runs only as the controlled child of the FIFO regression. Keeping the
/// potentially blocking read in a child lets the parent terminate and join it
/// if a future change drops `O_NONBLOCK`.
#[cfg(unix)]
#[test]
#[ignore = "runs only inside the controlled FIFO regression child process"]
fn read_file_lock_holder_fifo_reader_child() {
    use crate::fs::file_lock::read_file_lock_holder_after_resolve;

    let Ok(lock_path) = std::env::var("ORBIT_FIFO_READER_LOCK_PATH") else {
        return;
    };
    let stage_path = std::env::var("ORBIT_FIFO_READER_STAGE_PATH")
        .expect("controlled FIFO reader needs a stage path");

    let holder = read_file_lock_holder_after_resolve(lock_path.as_ref(), |checked_path| {
        std::fs::remove_file(checked_path).expect("remove checked holder");
        let status = std::process::Command::new("mkfifo")
            .arg(checked_path)
            .status()
            .expect("start mkfifo");
        assert!(status.success(), "mkfifo must succeed: {status}");
        // Publish readiness by rename: `fs::write` truncates the stage file
        // before it writes, so the parent could poll and read it empty.
        let staged_path = format!("{stage_path}.tmp");
        std::fs::write(&staged_path, "fifo-ready").expect("stage FIFO setup completion");
        std::fs::rename(&staged_path, &stage_path).expect("report FIFO setup completion");
    });

    if std::env::var_os("ORBIT_FIFO_READER_UNSAFE_BLOCKING_OPEN").is_some() {
        let _ = std::fs::File::open(&lock_path).expect("unsafe FIFO open");
    }

    assert!(holder.is_none(), "a swapped FIFO is not holder metadata");
}

fn short_options(timeout_ms: u64) -> FileLockOptions {
    FileLockOptions {
        timeout: Duration::from_millis(timeout_ms),
        // Push the warn threshold out of the way unless a test wants it.
        warn_after: Duration::from_secs(3600),
        ..FileLockOptions::default()
    }
}

/// Crash semantics: the OS releases advisory (`flock`) locks when a holder
/// process dies, so a hung/crashed holder never wedges the workspace forever.
/// A child process takes the lock, we SIGKILL it, and a subsequent acquisition
/// by the parent must succeed. Documents the assumption the timeout targets the
/// *hung* (not crashed) holder.
#[cfg(unix)]
#[test]
fn sigkilled_holder_releases_lock() {
    use std::os::unix::fs::MetadataExt;

    let dir = TempDir::new().expect("tempdir");
    let lock_path = dir.path().join("crash.lock");
    let ready_path = dir.path().join("ready");

    crate::test_env::assert_child_test_exists(CRASH_CHILD_TEST);
    let exe = std::env::current_exe().expect("current test exe");
    let mut child = std::process::Command::new(exe)
        .args(["--exact", CRASH_CHILD_TEST, "--ignored"])
        .env("ORBIT_FILE_LOCK_CRASH_LOCK", &lock_path)
        .env("ORBIT_FILE_LOCK_CRASH_READY", &ready_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn lock-holder child");

    // Wait for the child to signal it holds the lock.
    let start = std::time::Instant::now();
    while !ready_path.exists() {
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child never acquired the lock");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let child_pid = child.id();
    let inode = std::fs::metadata(&lock_path).expect("lock metadata").ino();

    // While the child holds it, the parent cannot acquire within a short budget.
    let held = acquire_exclusive_file_lock(&lock_path, "parent-probe", short_options(200));
    assert!(held.is_err(), "lock should be held by the live child");

    // Crash the holder: Child::kill() sends SIGKILL on Unix.
    child.kill().expect("SIGKILL child");
    child.wait().expect("reap child");
    let stale = read_file_lock_holder(&lock_path).expect("crash leaves diagnostic metadata");
    assert_eq!(stale.pid, child_pid);
    assert_eq!(stale.label, "crash-holder");

    // The advisory lock is released on process death: acquisition now succeeds.
    let guard = acquire_exclusive_file_lock(
        &lock_path,
        "parent-after-crash",
        FileLockOptions {
            timeout: Duration::from_secs(10),
            warn_after: Duration::from_secs(3600),
            ..FileLockOptions::default()
        },
    );
    let guard = guard.expect("lock released after holder was SIGKILLed");
    assert_eq!(
        std::fs::metadata(&lock_path).expect("lock retained").ino(),
        inode,
        "recovery must acquire the existing lock file"
    );
    drop(guard);
    assert!(
        read_file_lock_holder(&lock_path).is_none(),
        "clean reacquisition clears the stale crash metadata"
    );
}

/// Re-exec'd as a child process by [`sigkilled_holder_releases_lock`]. Ignored
/// so it never runs on its own; when invoked with the crash env vars it takes
/// the lock, signals readiness via a sentinel file, and blocks until killed.
#[cfg(unix)]
#[test]
#[ignore = "helper process for sigkilled_holder_releases_lock; re-exec'd, not run directly"]
fn crash_holder_child() {
    let (Ok(lock_path), Ok(ready_path)) = (
        std::env::var("ORBIT_FILE_LOCK_CRASH_LOCK"),
        std::env::var("ORBIT_FILE_LOCK_CRASH_READY"),
    ) else {
        return;
    };

    let _guard = acquire_exclusive_file_lock(
        std::path::Path::new(&lock_path),
        "crash-holder",
        FileLockOptions::default(),
    )
    .expect("child acquire");
    std::fs::write(&ready_path, b"ready").expect("write ready sentinel");
    // Hold the lock until the parent SIGKILLs us.
    std::thread::sleep(Duration::from_secs(60));
}
