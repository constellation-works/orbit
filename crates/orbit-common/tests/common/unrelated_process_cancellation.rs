use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DIR: &str = "ORBIT_UNRELATED_PROCESS_TEST_DIR";

const HARNESS: &str = "unrelated_process_cancellation::harness";

const PARENT: &str = "unrelated_process_cancellation::parent";

struct Parent(Child);

impl Drop for Parent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn cancellation_reaps_the_unrelated_process() {
    super::run_isolated_test(HARNESS);
}

#[test]
#[ignore = "re-executed in isolation to set the Linux subreaper flag"]
fn harness() {
    // Safety: this affects only the isolated harness process and allows it
    // to reap the orphaned fixture instead of relying on the host's init.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let dir = tempfile::tempdir().unwrap();
    let mut parent = Parent(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", PARENT, "--ignored", "--nocapture"])
            .env(DIR, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let pid_file = dir.path().join("sentinel.pid");
    orbit_common::test_env::wait_until("sentinel ready", || pid_file.exists());
    let pid: libc::pid_t = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
    // The ready signal is published only after the watchdog is armed.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "sentinel must be live");
    assert_eq!(
        unsafe { libc::kill(-(parent.0.id() as libc::pid_t), libc::SIGKILL) },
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
