use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DIR: &str = "ORBIT_UNRELATED_PROCESS_TEST_DIR";

const HARNESS: &str = "unrelated_process_cancellation::harness";

const CANCEL_HARNESS: &str = "ORBIT_CANCEL_NESTED_HARNESS";

const VERIFY_CANCELLATION: &str = "unrelated_process_cancellation::verify_harness_cancellation";

const PARENT: &str = "unrelated_process_cancellation::parent";

struct Parent(Child);

impl Drop for Parent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct HarnessGroup(Option<Child>);

impl Drop for HarnessGroup {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            // The nested owner remains in this group even if setup panics.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

#[test]
fn cancellation_reaps_the_unrelated_process() {
    super::run_isolated_test(HARNESS);
}

#[test]
fn cancellation_of_harness_reaps_nested_fixture() {
    super::run_isolated_test(VERIFY_CANCELLATION);
}

#[test]
#[ignore = "re-executed in isolation to verify harness cancellation"]
fn verify_harness_cancellation() {
    // The isolated verifier adopts each orphan, so waitpid proves reaping.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    kill_with_parent(&mut command);
    let mut harness = HarnessGroup(Some(
        command
            .args(["--exact", HARNESS, "--ignored", "--nocapture"])
            .env(CANCEL_HARNESS, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    ));
    let ready = dir.path().join("ready");
    orbit_common::test_env::wait_until("nested fixture ready", || ready.exists());
    let pids: Vec<libc::pid_t> = std::fs::read_to_string(ready)
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 3, "owner, sentinel and watchdog");
    for &pid in &pids {
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "fixture {pid} must be live"
        );
    }
    // The harness and owner share a group, as under the outside runner.
    assert_eq!(
        unsafe {
            libc::kill(
                -(harness.0.as_ref().unwrap().id() as libc::pid_t),
                libc::SIGKILL,
            )
        },
        0
    );
    harness.0.take().unwrap().wait().unwrap();
    let started = Instant::now();
    let mut remaining = pids.clone();
    while !remaining.is_empty() && started.elapsed() < Duration::from_secs(10) {
        remaining.retain(|&pid| {
            let mut status = 0;
            let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if result == pid {
                false
            } else {
                // Until its parent exits, a descendant may not yet be adopted.
                assert!(
                    result == 0
                        || std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
                );
                true
            }
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    // Clean up on failure as well, without leaving the broken fixture running.
    for &pid in &remaining {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    for &pid in &remaining {
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    }
    assert!(
        remaining.is_empty(),
        "fixture processes were not reaped: {remaining:?}"
    );
}

#[test]
#[ignore = "re-executed in isolation to set the Linux subreaper flag"]
fn harness() {
    // Safety: this affects only the isolated harness process and allows it
    // to reap the orphaned fixture instead of relying on the host's init.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let cancellation_dir = std::env::var_os(CANCEL_HARNESS);
    let owned_dir = cancellation_dir
        .is_none()
        .then(|| tempfile::tempdir().unwrap());
    let dir = cancellation_dir
        .as_deref()
        .map(std::path::Path::new)
        .unwrap_or_else(|| owned_dir.as_ref().unwrap().path());
    let mut command = Command::new(std::env::current_exe().unwrap());
    kill_with_parent(&mut command);
    let mut parent = Parent(
        command
            .args(["--exact", PARENT, "--ignored", "--nocapture"])
            .env(DIR, dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let pid_file = dir.join("sentinel.pid");
    orbit_common::test_env::wait_until("sentinel ready", || pid_file.exists());
    let pid: libc::pid_t = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
    // The ready signal is published only after the watchdog is armed.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "sentinel must be live");
    if let Some(dir) = std::env::var_os(CANCEL_HARNESS) {
        let children = std::fs::read_to_string(dir_path_children(parent.0.id())).unwrap();
        let watchdog = children
            .split_whitespace()
            .map(|child| child.parse::<libc::pid_t>().unwrap())
            .find(|&child| child != pid)
            .expect("sentinel watchdog child");
        let ready = std::path::PathBuf::from(dir).join("ready");
        let pending = ready.with_extension("pending");
        std::fs::write(&pending, format!("{} {pid} {watchdog}", parent.0.id())).unwrap();
        std::fs::rename(pending, ready).unwrap();
        loop {
            std::thread::park();
        }
    }
    assert_eq!(
        unsafe { libc::kill(parent.0.id() as libc::pid_t, libc::SIGKILL) },
        0
    );
    parent.0.wait().unwrap();

    let started = Instant::now();
    let mut status = 0;
    loop {
        // Safety: pid is the adopted sentinel and status is writable.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid {
            break;
        }
        assert_eq!(result, 0, "waitpid: {}", std::io::Error::last_os_error());
        if started.elapsed() >= Duration::from_secs(10) {
            // Reap even when the behavior under test is broken.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            unsafe { libc::waitpid(pid, &mut status, 0) };
            panic!("sentinel survived parent cancellation");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(libc::WIFSIGNALED(status));
    assert_eq!(libc::WTERMSIG(status), libc::SIGKILL);
}

#[test]
#[ignore = "re-executed as the interrupted fixture owner"]
fn parent() {
    let sentinel = orbit_common::test_env::spawn_unrelated_process();
    let path = std::path::PathBuf::from(std::env::var_os(DIR).unwrap()).join("sentinel.pid");
    let pending = path.with_extension("pending");
    std::fs::write(&pending, sentinel.pid().to_string()).unwrap();
    std::fs::rename(pending, path).unwrap();
    loop {
        std::thread::park();
    }
}

fn dir_path_children(pid: u32) -> std::path::PathBuf {
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).unwrap();
    for task in tasks {
        let path = task.unwrap().path().join("children");
        if std::fs::read_to_string(&path)
            .is_ok_and(|children| children.split_whitespace().count() >= 2)
        {
            return path;
        }
    }
    panic!("fixture children not found");
}

// Also bind each nested group leader to its direct parent: the verifier can
// itself be interrupted before it has finished setting up the harness.
fn kill_with_parent(command: &mut Command) {
    let parent = unsafe { libc::getpid() };
    // Only async-signal-safe system calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
}
