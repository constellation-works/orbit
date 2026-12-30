//! Stable cross-process identity tokens for job-run owner verification.
//!
//! Linux records the kernel boot ID and the process's raw start ticks. This
//! identity survives wall-clock steps. For v1 and v2 tokens already on disk,
//! Linux can still render the UTC / C-locale `ps -o lstart=` value from procfs.
//! macOS reads that value from libproc first because the sandbox cannot exec
//! the setuid `ps`. Other Unix hosts execute `ps` with a fixed timezone and locale.
//!
//! [ORB-10594] A PID only names a process *within a PID namespace*. Orbit
//! spawns sandboxed agents under `bwrap --unshare-all --proc /proc`, which
//! gives them a private PID namespace: inside it, the host PIDs that own live
//! job runs are invisible to both `ps` and `kill(pid, 0)`, and every liveness
//! probe run from there reports "process not found" for a perfectly healthy
//! worker. Sandboxed agents routinely call the Orbit CLI, and every CLI open
//! sweeps for orphaned runs — so the token records the *namespace it was
//! written in* and readers refuse to judge liveness across a namespace
//! boundary.

#[cfg(unix)]
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(all(unix, not(target_os = "linux")))]
use std::process::Command;
#[cfg(all(unix, not(target_os = "linux")))]
use std::time::Duration;

#[cfg(target_os = "macos")]
use super::darwin_start_seconds;
#[cfg(target_os = "linux")]
use super::parse_linux_process_stat;
use super::{PidNamespaceScope, ProbeOutcome};
#[cfg(target_os = "macos")]
use crate::process::ancestry;
#[cfg(all(unix, not(target_os = "linux")))]
use crate::process::bounded::{BoundedRunError, run_bounded_capped_typed};

/// Prefix on v2 wall-clock identity tokens, still written on non-Linux Unix.
///
/// v2 adds the writer's PID namespace: `ps-lstart-utc-v2:pidns=<inode>:<lstart>`.
pub const STABLE_TOKEN_PREFIX: &str = "ps-lstart-utc-v2:";

/// Prefix on Linux tokens that record `pidns=<inode>:<boot_id>:<start_ticks>`.
pub const STABLE_TOKEN_PREFIX_V3: &str = "linux-start-v3:";

/// Prefix on pre-[ORB-10594] versioned tokens, which carry no namespace field.
/// Still read (a run claimed by an older binary outlives its upgrade), never
/// written.
pub const STABLE_TOKEN_PREFIX_V1: &str = "ps-lstart-utc-v1:";

/// Field introducing the writer's PID namespace.
const PID_NAMESPACE_FIELD: &str = "pidns=";

/// Namespace value written when the host cannot report one (non-Linux, or an
/// unreadable `/proc/self/ns/pid`). Reads back as "namespace unknown".
const UNKNOWN_PID_NAMESPACE: &str = "-";

/// A `ps -o lstart=` for one pid answers in milliseconds; a `ps` that does not
/// is unreadable identity, which callers already treat as unavailable.
#[cfg(all(unix, not(target_os = "linux")))]
const PS_TIMEOUT: Duration = Duration::from_secs(5);

/// One `lstart` line is under 40 bytes.
#[cfg(all(unix, not(target_os = "linux")))]
const PS_OUTPUT_LIMIT: usize = 4096;

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static TEST_PROC_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
}

/// True for a token written by a versioned identity strategy.
pub fn is_stable_token(token: &str) -> bool {
    namespaced_token_body(token).is_some() || token.starts_with(STABLE_TOKEN_PREFIX_V1)
}

fn namespaced_token_body(token: &str) -> Option<&str> {
    token
        .strip_prefix(STABLE_TOKEN_PREFIX_V3)
        .or_else(|| token.strip_prefix(STABLE_TOKEN_PREFIX))
}

/// The PID namespace a v2 or v3 token was written in, when it names one.
pub fn token_pid_namespace(token: &str) -> Option<&str> {
    let rest = namespaced_token_body(token)?;
    let tail = rest.strip_prefix(PID_NAMESPACE_FIELD)?;
    let (namespace, _) = tail.split_once(':')?;
    (namespace != UNKNOWN_PID_NAMESPACE).then_some(namespace)
}

/// True when `token` names a boot of this host other than the running one, so
/// that nothing of its process can be left. Only a v3 token names its boot.
#[cfg(unix)]
pub fn token_is_from_another_boot(token: &str) -> bool {
    let boot = |token: &str| {
        if !token.starts_with(STABLE_TOKEN_PREFIX_V3) {
            return None;
        }
        let (boot, _ticks) = token_start_identity(token)?.split_once(':')?;
        Some(boot.to_string())
    };
    let Some(recorded) = boot(token) else {
        return false;
    };
    process_start_identity_token(std::process::id())
        .and_then(|own| boot(&own))
        .is_some_and(|running| running != recorded)
}

/// The process-start portion of a versioned token, with any namespace field
/// stripped. `None` when the token is not versioned.
pub fn token_start_identity(token: &str) -> Option<&str> {
    if let Some(rest) = namespaced_token_body(token) {
        return Some(match rest.strip_prefix(PID_NAMESPACE_FIELD) {
            // The namespace value never contains ':', so the first separator
            // ends it; the process-start portion can contain colons.
            Some(tail) => tail
                .split_once(':')
                .map(|(_, lstart)| lstart)
                .unwrap_or(tail),
            None => rest,
        });
    }
    token.strip_prefix(STABLE_TOKEN_PREFIX_V1)
}

/// Compare two process identities in the same PID slot. For a live comparison,
/// use [`probe_process_start_identity_for_token`] to get a compatible token.
/// v3 requires equality of boot ID, start ticks, and PID namespace. v1 and v2
/// compare their wall-clock start time and any namespace both tokens recorded.
pub fn stable_tokens_match(persisted: &str, probed: &str) -> bool {
    if persisted.starts_with(STABLE_TOKEN_PREFIX_V3) || probed.starts_with(STABLE_TOKEN_PREFIX_V3) {
        return persisted == probed;
    }
    let (Some(persisted_start), Some(probed_start)) = (
        token_start_identity(persisted),
        token_start_identity(probed),
    ) else {
        return false;
    };
    if persisted_start != probed_start {
        return false;
    }
    match (token_pid_namespace(persisted), token_pid_namespace(probed)) {
        (Some(recorded), Some(current)) => recorded == current,
        _ => true,
    }
}

/// The observer's own PID namespace, as the inode number Linux reports for
/// `/proc/self/ns/pid` (`pid:[4026531836]` → `4026531836`).
///
/// Constant for the lifetime of the process — a process cannot leave its PID
/// namespace — so it is resolved once and cached; the orphan sweep asks per
/// run.
pub fn current_pid_namespace() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        use std::sync::OnceLock;
        static NAMESPACE: OnceLock<Option<String>> = OnceLock::new();
        NAMESPACE
            .get_or_init(|| {
                let link = std::fs::read_link("/proc/self/ns/pid").ok()?;
                let rendered = link.to_string_lossy();
                let (_, tail) = rendered.split_once('[')?;
                let (inode, _) = tail.split_once(']')?;
                (!inode.is_empty()).then(|| inode.to_string())
            })
            .as_deref()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Classify the observer against the namespace recorded in `persisted`.
///
/// Deliberately conservative in one direction only: on Linux a missing
/// namespace on either side yields [`PidNamespaceScope::Unknown`], never
/// `Foreign`. Treating "unknown" as foreign would disable genuine-orphan
/// detection outright for any deployment whose workers legitimately run inside
/// a container.
///
/// A host without PID namespaces is the exception: it cannot share the Linux
/// namespace a token records, so such a token is `Foreign` there. Reading it as
/// `Unknown` would compare a Linux start time against whatever local process
/// holds the number and report a live remote worker `Exited`.
pub fn pid_namespace_scope(persisted: Option<&str>) -> PidNamespaceScope {
    match (
        persisted.and_then(token_pid_namespace),
        current_pid_namespace(),
    ) {
        (Some(recorded), Some(current)) if recorded == current => PidNamespaceScope::Same,
        (Some(_), Some(_)) => PidNamespaceScope::Foreign,
        (Some(_), None) if cfg!(not(target_os = "linux")) => PidNamespaceScope::Foreign,
        _ => PidNamespaceScope::Unknown,
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn lstart_raw(pid: u32) -> Result<Option<String>, io::Error> {
    use crate::env_vars;

    #[cfg(target_os = "macos")]
    if let Some(lstart) = darwin_lstart_utc(pid) {
        return Ok(Some(lstart));
    }
    let mut cmd = Command::new("ps");
    cmd.args(["-o", "lstart=", "-p", &pid.to_string()]);
    cmd.env(env_vars::TZ, "UTC")
        .env(env_vars::LC_ALL, "C")
        .env(env_vars::LANG, "C");
    let output = run_bounded_capped_typed(&mut cmd, PS_TIMEOUT, PS_OUTPUT_LIMIT).map_err(
        |error| match error {
            BoundedRunError::Spawn(error) => error,
            BoundedRunError::Run(error) => io::Error::other(error.to_string()),
        },
    )?;
    if !output.status.success() {
        return Ok(None);
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!token.is_empty()).then_some(token))
}

#[cfg(target_os = "linux")]
fn linux_start_identity(
    proc_root: &Path,
    pid: u32,
    namespace: Option<&str>,
    persisted: Option<&str>,
) -> io::Result<Option<String>> {
    let stat = match std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let start_ticks = parse_linux_process_stat(&stat)
        .map(|parsed| parsed.start_ticks)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid process starttime"))?;
    if persisted.is_some_and(|token| {
        token.starts_with(STABLE_TOKEN_PREFIX) || token.starts_with(STABLE_TOKEN_PREFIX_V1)
    }) {
        return linux_lstart_utc(proc_root, start_ticks)
            .map(|raw| Some(wall_clock_token(namespace, &raw)));
    }
    let namespace = namespace.ok_or_else(|| io::Error::other("PID namespace unavailable"))?;
    let boot_id = std::fs::read_to_string(proc_root.join("sys/kernel/random/boot_id"))?;
    let boot_id = boot_id.trim();
    if boot_id.len() != 36
        || !boot_id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid kernel boot ID",
        ));
    }
    Ok(Some(format!(
        "{STABLE_TOKEN_PREFIX_V3}{PID_NAMESPACE_FIELD}{namespace}:{boot_id}:{start_ticks}"
    )))
}

/// Reproduce the old procps integer-second calculation for persisted v1/v2 tokens:
/// `/proc/stat`'s `btime` + `/proc/<pid>/stat`'s `starttime` / clock ticks.
#[cfg(target_os = "linux")]
fn linux_lstart_utc(proc_root: &Path, start_ticks: u64) -> io::Result<String> {
    // Safety: sysconf only queries the host's clock-tick rate.
    let ticks_per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|ticks| *ticks > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid clock-tick rate"))?;
    let boot_time = std::fs::read_to_string(proc_root.join("stat"))?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|field| field.trim().parse::<u64>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid kernel boot time"))?;
    let started = boot_time
        .checked_add(start_ticks / ticks_per_second)
        .and_then(|seconds| i64::try_from(seconds).ok())
        .and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid process start time"))?;
    Ok(started.format("%a %b %e %H:%M:%S %Y").to_string())
}

/// The kernel's start time for `pid`, rendered exactly as `ps -o lstart=`
/// prints it under `TZ=UTC LC_ALL=C` (`%c` in the C locale).
///
/// On macOS `ps` is setuid root, and the agent sandbox refuses to exec it,
/// while `proc_pidinfo` stays allowed. Reading libproc directly lets a
/// sandboxed worker compute the same token for its ancestors that the host
/// recorded outside the sandbox. `None` sends the caller to `ps`, which still
/// tells a missing process from an unreadable one.
#[cfg(target_os = "macos")]
pub(crate) fn darwin_lstart_utc(pid: u32) -> Option<String> {
    let key = ancestry::process_start_key(pid)?;
    let seconds = i64::try_from(darwin_start_seconds(key.starttime)).ok()?;
    Some(format_lstart_utc(seconds))
}

/// `ps`'s C-locale `%c`: `Sun Sep  7 04:05:06 2026`.
#[cfg(target_os = "macos")]
fn format_lstart_utc(seconds: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .format("%a %b %e %H:%M:%S %Y")
        .to_string()
}

/// Backs [`crate::test_env::start_identity_probe_blocker`]: the reason the
/// stable probe cannot produce a token for the current process, if any.
#[cfg(unix)]
pub(crate) fn self_start_identity_probe_blocker() -> Option<String> {
    match start_identity(std::process::id(), None) {
        Ok(Some(_)) => None,
        Ok(None) => Some(
            if cfg!(target_os = "linux") {
                "Linux /proc reported no process for this process's own pid"
            } else {
                "`ps -o lstart=` reported no process for this process's own pid"
            }
            .to_string(),
        ),
        Err(error) => Some(if cfg!(target_os = "linux") {
            format!("Linux /proc process-start identity is unreadable or invalid: {error}")
        } else {
            format!(
                "`ps` cannot be executed from this process (an agent sandbox that denies `ps`?): {error}"
            )
        }),
    }
}

#[cfg(not(unix))]
pub(crate) fn self_start_identity_probe_blocker() -> Option<String> {
    Some("process-start identity probes are Unix-only".to_string())
}

/// Probe a running process in the format used for newly recorded identities.
pub fn probe_process_start_identity(pid: u32) -> ProbeOutcome {
    probe_start_identity(pid, None)
}

/// Probe a running process in a format comparable to its persisted token.
///
/// A Linux v1 or v2 token requires the old wall-clock probe, which retains the
/// clock-step sensitivity of those formats. New Linux tokens use boot-relative
/// identity for both capture and verification.
pub fn probe_process_start_identity_for_token(pid: u32, persisted: &str) -> ProbeOutcome {
    probe_start_identity(pid, Some(persisted))
}

#[cfg(unix)]
fn probe_start_identity(pid: u32, persisted: Option<&str>) -> ProbeOutcome {
    match start_identity(pid, persisted) {
        Ok(Some(token)) => ProbeOutcome::Token(token),
        Ok(None) => ProbeOutcome::NoProcess,
        Err(_) => ProbeOutcome::Unavailable,
    }
}

/// Report that this platform cannot provide a versioned process-start identity.
#[cfg(not(unix))]
fn probe_start_identity(_pid: u32, _persisted: Option<&str>) -> ProbeOutcome {
    ProbeOutcome::Unavailable
}

#[cfg(target_os = "linux")]
fn start_identity(pid: u32, persisted: Option<&str>) -> io::Result<Option<String>> {
    let namespace = current_pid_namespace();
    #[cfg(test)]
    if let Some(outcome) = TEST_PROC_ROOT.with_borrow(|root| {
        root.as_deref()
            .map(|root| linux_start_identity(root, pid, namespace, persisted))
    }) {
        return outcome;
    }
    linux_start_identity(Path::new("/proc"), pid, namespace, persisted)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn start_identity(pid: u32, _persisted: Option<&str>) -> io::Result<Option<String>> {
    let namespace = current_pid_namespace();
    lstart_raw(pid).map(|raw| raw.map(|raw| wall_clock_token(namespace, &raw)))
}

#[cfg(unix)]
fn wall_clock_token(namespace: Option<&str>, raw: &str) -> String {
    let namespace = namespace.unwrap_or(UNKNOWN_PID_NAMESPACE);
    format!("{STABLE_TOKEN_PREFIX}{PID_NAMESPACE_FIELD}{namespace}:{raw}")
}

/// Versioned, locale/timezone-stable process-start identity token. Writers
/// (and readers that only need a `String`) call this; consumers that need to
/// distinguish probe-not-found from probe-unavailable call
/// [`probe_process_start_identity`] instead.
pub fn process_start_identity_token(pid: u32) -> Option<String> {
    match probe_process_start_identity(pid) {
        ProbeOutcome::Token(s) => Some(s),
        ProbeOutcome::NoProcess | ProbeOutcome::Unavailable => None,
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(in crate::process) fn with_identity_proc_root(root: &Path, test: impl FnOnce()) {
    struct Restore(Option<std::path::PathBuf>);

    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_PROC_ROOT.replace(self.0.take());
        }
    }

    let _restore = Restore(TEST_PROC_ROOT.replace(Some(root.to_path_buf())));
    test();
}
