use super::FIXTURE_STEP_DEADLINE;
use crate::env_vars;
use crate::fs::io::create_private_dir;
use crate::process::{BoundedRunError, identity};

/// A `ps` run from a test: its output, or why the sandbox refused to start it.
#[derive(Debug)]
pub enum PsRun {
    /// `ps` started; its status and output are the caller's to assert.
    Ran(std::process::Output),
    /// An agent executor's sandbox refused to exec the setuid `ps`. The test
    /// has nothing to compare: it reports this reason through
    /// [`report_ps_denied`] and returns.
    Denied(String),
}

/// A live process that is no part of this one: not this process, its parent,
/// or its process group. Killed and reaped on drop.
#[cfg(unix)]
pub struct UnrelatedProcess {
    child: std::process::Child,
    watchdog: Option<super::orphan_watchdog::OrphanWatchdog>,
}

#[cfg(unix)]
impl UnrelatedProcess {
    /// The process id to bind or present as "some other process".
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

#[cfg(unix)]
impl Drop for UnrelatedProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Keep the unreaped child reserving its process group until the
        // watchdog has stood down, so it cannot signal a recycled group.
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.disarm();
        }
        let _ = self.child.wait();
    }
}

/// The host's load averages against its CPU count, for a fixture deadline's
/// failure message: an overrun on a saturated host then names the pressure
/// instead of reading as a defect in the code under test.
pub fn host_load() -> String {
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZeroUsize::get);
    #[cfg(unix)]
    {
        let mut load = [0.0f64; 3];
        // Safety: `getloadavg` writes at most the three samples requested into
        // the array it is handed.
        if unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3 {
            return format!(
                "host load average {:.1} / {:.1} / {:.1} over 1/5/15 min on {cpus} CPUs",
                load[0], load[1], load[2]
            );
        }
    }
    format!("host load average unavailable; {cpus} CPUs")
}

/// Run a freshly written fixture executable once, under
/// [`FIXTURE_STEP_DEADLINE`], before code with its own shorter timeout runs
/// it. Only the run matters, not its outcome.
///
/// macOS assesses each new executable on its first exec and holds the process
/// meanwhile, queued behind every other new image on the host. A substitute
/// `gh` written per fixture took longer to start on a loaded host than the
/// GitHub tool's production timeout, so a CI fixture read the CLI as
/// unavailable (ORB-15293). The assessment outlives this run, so the timed
/// call starts at once. Configure `command` the way the stub needs to exit
/// cleanly, without touching state the fixture asserts on.
///
/// A spawn that Linux reports as busy (`ExecutableFileBusy`, the parallel
/// `fork` race in [`crate::test_process`]) retries within that helper's
/// bound; nothing ran on such a failure, so the priming run cannot repeat
/// its side effects. Every other error fails at once.
pub fn prime_executable(command: &mut std::process::Command) {
    let started = std::time::Instant::now();
    let primed = crate::test_process::retry_executable_busy_when(
        || crate::process::run_bounded_capped_typed(command, FIXTURE_STEP_DEADLINE, 64 * 1024),
        |error| {
            matches!(
                error,
                BoundedRunError::Spawn(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
            )
        },
    );
    assert!(
        primed.is_ok(),
        "priming {command:?} failed after {:.1?} ({}): {primed:?}",
        started.elapsed(),
        host_load()
    );
}

/// Poll `ready` until it holds.
///
/// Past [`FIXTURE_STEP_DEADLINE`] the fixture fails naming `what` it waited
/// for, how long, and the host load, so a wait that overran on a saturated
/// host is told apart from one that can never succeed.
pub fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let started = std::time::Instant::now();
    while !ready() {
        let waited = started.elapsed();
        assert!(
            waited < FIXTURE_STEP_DEADLINE,
            "timed out after {waited:.1?} waiting for {what} ({})",
            host_load()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Pin `path` to `0o700`, making a fixture directory independent of the
/// ambient umask.
///
/// `tempfile::tempdir()` creates its root with `0o777 & !umask`. CI runs with
/// the conventional `umask 022`, so the root lands `0o755` and every
/// permission-sensitive check downstream happens to pass. A developer box with
/// a permissive umask (`002`, common with user-private groups, or `000`) gets
/// a group- or world-writable root instead. Permission-sensitive fixtures
/// need a deterministic private directory regardless of that ambient setting.
///
/// No-op on non-Unix targets.
#[cfg(unix)]
pub fn harden_dir(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path)
        .unwrap_or_else(|error| panic!("read fixture dir metadata at {}: {error}", path.display()));
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(path, permissions)
        .unwrap_or_else(|error| panic!("chmod fixture dir {}: {error}", path.display()));
}

/// Non-Unix targets have no umask to defend against.
#[cfg(not(unix))]
pub fn harden_dir(_path: &std::path::Path) {}

/// Pin `root`, a fixture's own temporary directory, and every directory of
/// `below` under it to `0o700`, creating the missing ones.
///
/// A trust check that walks a path's ancestors, such as the plugin broker's,
/// refuses a group-writable one, which `umask 002` makes of every directory a
/// fixture creates. Nothing above `root` is touched: `below` may name only
/// plain components, and none of them may be a symlink.
pub fn harden_dir_chain(root: &std::path::Path, below: &str) {
    harden_dir(root);
    let mut dir = root.to_path_buf();
    for part in std::path::Path::new(below).components() {
        let std::path::Component::Normal(part) = part else {
            panic!("fixture path `{below}` must stay below its root");
        };
        dir.push(part);
        if let Err(error) = create_private_dir(&dir)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            panic!("create fixture dir {}: {error}", dir.display());
        }
        assert!(
            std::fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_dir()),
            "fixture path {} is not a directory",
            dir.display()
        );
        harden_dir(&dir);
    }
}

/// Why this process cannot derive its own process-start identity token, when
/// it cannot. `None` means the probe works and a test may rely on it.
///
/// The token uses the UTC / C-locale `ps -o lstart=` rendering (see
/// [`crate::process::identity`]). Linux reads `/proc`; macOS tries libproc
/// before `ps`; other Unix hosts execute `ps`. When kernel data is unreadable
/// and no fallback is available, probes report
/// [`crate::process::identity::ProbeOutcome::Unavailable`]
/// and production takes its documented fail-safe branch — an owner it cannot
/// verify is neither finalized nor signalled. A test whose subject *is* the
/// derived token (TZ stability, recycled-PID detection, verified-owner
/// cancellation) has nothing to observe there. It names the constraint from
/// this helper and returns early, instead of failing for a reason unrelated to
/// the code under test. The message carries the probe error so the skip is
/// attributable from a log line.
pub fn start_identity_probe_blocker() -> Option<String> {
    identity::self_start_identity_probe_blocker()
}

/// Run `ps -o lstart= -p <pid>` under the UTC / C locale that persisted owner
/// tokens were captured in.
///
/// Only `PermissionDenied` while starting `ps` yields [`PsRun::Denied`]; any
/// other failure to start it panics, and a `ps` that ran is returned whatever
/// its status, so a sandbox can never turn a wrong rendering into a pass.
pub fn ps_lstart_utc(pid: u32) -> PsRun {
    ps_field_utc(pid, "lstart=")
}

/// Run `ps -o stat= -p <pid>` to distinguish a running process from a zombie.
///
/// Uses the same bounded run and spawn-denial classifier as [`ps_lstart_utc`].
/// A process that no longer exists may yield an unsuccessful status with empty
/// output; callers must distinguish that from other errors reported by `ps`.
pub fn ps_stat(pid: u32) -> PsRun {
    ps_field_utc(pid, "stat=")
}

fn ps_field_utc(pid: u32, field: &str) -> PsRun {
    let mut command = std::process::Command::new("ps");
    command
        .args(["-o", field, "-p", &pid.to_string()])
        .env(env_vars::TZ, "UTC")
        .env(env_vars::LC_ALL, "C")
        .env(env_vars::LANG, "C");
    let spawned = match crate::process::run_bounded_capped_typed(
        &mut command,
        std::time::Duration::from_secs(10),
        64 * 1024,
    ) {
        Ok(captured) => Ok(std::process::Output {
            status: captured.status,
            stdout: captured.stdout,
            stderr: captured.stderr,
        }),
        Err(BoundedRunError::Spawn(error)) => Err(error),
        Err(BoundedRunError::Run(error)) => panic!("run ps: {error}"),
    };
    super::classify_ps(spawned)
}

/// The line a test prints when it returns without comparing against `ps`
/// because the sandbox refused to exec it: the test's name and the refusal
/// after [`PS_DENIED_DEFERRAL_PREFIX`]. A macOS claimed leaf's implementer
/// hands its gate off as a deferred sandbox validation, and the claim host
/// replays the gate outside the agent sandbox, where a repeat of this line is
/// refused [ORB-15587].
///
/// [`PS_DENIED_DEFERRAL_PREFIX`]: orbit_types::workflow::PS_DENIED_DEFERRAL_PREFIX
pub fn ps_denied_deferral_notice(test: &str, reason: &str) -> String {
    format!(
        "{} {test}: {}",
        orbit_types::workflow::PS_DENIED_DEFERRAL_PREFIX,
        reason.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

/// Write [`ps_denied_deferral_notice`] straight to this process's stderr,
/// past the test harness's output capture, so a passing test's deferral shows
/// in any run's output, with or without `--nocapture`.
#[expect(
    clippy::disallowed_methods,
    reason = "ps-denied deferrals bypass libtest capture so they show with or without --nocapture"
)]
pub fn report_ps_denied(test: &str, reason: &str) {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "{}",
        ps_denied_deferral_notice(test, reason)
    );
}

pub(crate) fn classify_ps(spawned: std::io::Result<std::process::Output>) -> PsRun {
    match spawned {
        Ok(output) => PsRun::Ran(output),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            PsRun::Denied(format!("the sandbox denied running `ps`: {error}"))
        }
        Err(error) => panic!("run ps: {error}"),
    }
}

/// Spawn a sleeper in a process group of its own.
///
/// Tests that need "another live process" used pid 1, but macOS refuses an
/// unprivileged read of launchd's start time (and a sandboxed run refuses more
/// than that), so the binding the test wants to make never happens. A child
/// this process owns has a readable start time on every platform.
#[cfg(unix)]
pub fn spawn_unrelated_process() -> UnrelatedProcess {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("sleep");
    command.arg("600").process_group(0);
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("spawn an unrelated process: {error}"));
    let Some(watchdog) = super::orphan_watchdog::OrphanWatchdog::arm(child.id()) else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("spawn an unrelated process watchdog");
    };
    UnrelatedProcess {
        child,
        watchdog: Some(watchdog),
    }
}
