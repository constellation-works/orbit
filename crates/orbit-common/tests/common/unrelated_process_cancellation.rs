use orbit_common::process::OwnedChild;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DIR: &str = "ORBIT_UNRELATED_PROCESS_TEST_DIR";

const HARNESS: &str = "unrelated_process_cancellation::harness";

const CANCEL_HARNESS: &str = "ORBIT_CANCEL_NESTED_HARNESS";

const VERIFY_CANCELLATION: &str = "unrelated_process_cancellation::verify_harness_cancellation";

const VERIFY_SETUP_FAILURE: &str = "unrelated_process_cancellation::verify_harness_setup_failure";

const PARENT: &str = "unrelated_process_cancellation::parent";

const FAIL_BEFORE_READY: &str = "ORBIT_CANCEL_FAIL_BEFORE_READY";

const INJECTED_FAILURE: &str = "injected failure before readiness";

struct Parent(Child);

impl Drop for Parent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reaps the nested fixture on every exit from the verifier, including a panic.
/// Declare it before the harness, so that it drops after the harness is killed.
struct Descendants;

impl Drop for Descendants {
    fn drop(&mut self) {
        reap_descendants();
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
fn failure_before_readiness_reports_and_reaps_nested_fixture() {
    super::run_isolated_test(VERIFY_SETUP_FAILURE);
}

#[test]
#[ignore = "re-executed in isolation to verify harness cancellation"]
fn verify_harness_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    cancel_nested_harness(dir.path(), false);
}

#[test]
#[ignore = "re-executed in isolation to verify a harness setup failure"]
fn verify_harness_setup_failure() {
    let dir = tempfile::tempdir().unwrap();
    let failure = std::panic::catch_unwind(|| cancel_nested_harness(dir.path(), true)).unwrap_err();
    let failure = failure.downcast_ref::<String>().unwrap();
    assert!(failure.contains(INJECTED_FAILURE), "{failure}");
    // The injected failure lands between writing the pids and publishing them.
    for pid in read_pids(&dir.path().join("ready.pending")) {
        // A zombie still answers signal 0, so ESRCH proves it was reaped.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "{pid} was not reaped");
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
}

fn cancel_nested_harness(dir: &Path, fail_before_ready: bool) {
    // The isolated verifier adopts each orphan, so waitpid proves reaping.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let _descendants = Descendants;
    let log = dir.join("harness.log");
    let output = std::fs::File::create(&log).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    kill_with_parent(&mut command);
    command
        .args(["--exact", HARNESS, "--ignored", "--nocapture"])
        .env(CANCEL_HARNESS, dir)
        .stdin(Stdio::null())
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .process_group(0);
    if fail_before_ready {
        command.env(FAIL_BEFORE_READY, "1");
    }
    let mut harness = OwnedChild::from_spawned(command.spawn().unwrap());
    let ready = dir.join("ready");
    let mut exited = None;
    orbit_common::test_env::wait_until("nested fixture ready", || {
        exited = harness.try_wait().unwrap();
        exited.is_some() || ready.exists()
    });
    assert!(
        exited.is_none(),
        "harness exited before readiness ({exited:?}):\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    for pid in read_pids(&ready) {
        // SAFETY: the private readiness file lists the harness's owner,
        // sentinel and watchdog. Each PID is positive, and signal 0 only
        // probes existence and permission without delivering a signal.
        let result = unsafe { libc::kill(pid, 0) };
        assert_eq!(result, 0, "fixture {pid} must be live");
    }
    // The harness and owner share a group, as under the outside runner.
    harness.signal_group(libc::SIGKILL).unwrap();
    harness.kill_and_reap();
    assert!(
        reap_descendants(),
        "fixture processes outlived cancellation"
    );
}

fn read_pids(path: &Path) -> Vec<libc::pid_t> {
    let pids: Vec<libc::pid_t> = std::fs::read_to_string(path)
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 3, "owner, sentinel and watchdog");
    assert!(pids.iter().all(|&pid| pid > 0), "expected individual PIDs");
    pids
}

// The isolated verifier spawns only the harness, so having no child left means
// the whole nested fixture is reaped. Returns false if it did not exit on its
// own in time; what is left is then killed rather than left running.
fn reap_descendants() -> bool {
    let started = Instant::now();
    let mut on_their_own = true;
    while started.elapsed() < Duration::from_secs(20) {
        // SAFETY: the isolated subreaper owns the harness and its adopted
        // children. -1 waits only for its own children, and a null status
        // pointer requests no status write.
        match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
            -1 => {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) {
                    return on_their_own;
                }
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return false;
                }
            }
            0 => {
                if started.elapsed() >= Duration::from_secs(10) {
                    on_their_own = false;
                    kill_children();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {}
        }
    }
    false
}

// Runs during unwinding, so it must not panic.
fn kill_children() {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return;
    };
    for task in tasks.flatten() {
        let children = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
        for pid in children
            .split_whitespace()
            .filter_map(|pid| pid.parse().ok())
        {
            // An unreaped child keeps its pid, so this cannot hit a stranger.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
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
    assert!(pid > 0, "expected an individual sentinel PID");
    // SAFETY: the owner publishes its sentinel's PID after arming the
    // watchdog. Signal 0 only probes that individual PID without delivering
    // a signal.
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
        assert!(
            std::env::var_os(FAIL_BEFORE_READY).is_none(),
            "{INJECTED_FAILURE}"
        );
        std::fs::rename(pending, ready).unwrap();
        loop {
            std::thread::park();
        }
    }
    parent.0.kill().unwrap();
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
            // SAFETY: the preceding wait returned 0 for this adopted child.
            // No other waiter can reap it and release its PID before the kill.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            // SAFETY: the sentinel is still this harness's unreaped child.
            // status is a writable c_int that lives through the blocking wait.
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
    let parent = std::process::id();
    // Only async-signal-safe system calls run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
}
