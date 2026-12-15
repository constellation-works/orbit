#[cfg(target_os = "macos")]
use super::darwin::{darwin_process_group_liveness, darwin_process_state};
#[cfg(target_os = "linux")]
use super::linux::linux_process_group_liveness;
use super::*;

/// Probe whether a recorded PID is still the live process it was recorded as.
///
/// `pid_start_time` is the token captured alongside the PID (see
/// [`process_start_identity_token`]). It guards against PID reuse: a live PID
/// whose versioned token disagrees with the current process is reported
/// `Exited`, because the recorded process is gone even though the number was
/// recycled. A live PID with no token, or one whose probe could not run
/// (kernel data unreadable or `ps` unavailable), stays `Alive` — a probe that
/// cannot answer must not be enough to declare a running process dead.
///
/// [ORB-10594] A PID recorded in another PID namespace is `Unknown`, not
/// `Exited`: from here the number names nothing, which is not evidence that
/// the recorded process stopped.
#[cfg(unix)]
pub fn probe_process_liveness(pid: u32, pid_start_time: Option<&str>) -> ProcessLiveness {
    if pid_namespace_scope(pid_start_time) == PidNamespaceScope::Foreign {
        return ProcessLiveness::Unknown;
    }
    if !process_is_alive(pid) {
        return ProcessLiveness::Exited;
    }
    let Some(persisted) = pid_start_time else {
        return ProcessLiveness::Alive;
    };
    if !is_stable_token(persisted) {
        // A legacy unversioned token that cannot be re-derived is unverifiable,
        // not falsified. The PID is alive either way.
        return ProcessLiveness::Alive;
    }
    match probe_process_start_identity_for_token(pid, persisted) {
        ProbeOutcome::Token(current) if stable_tokens_match(persisted, &current) => {
            ProcessLiveness::Alive
        }
        ProbeOutcome::Token(_) => ProcessLiveness::Exited,
        // `kill(pid, 0)` above already saw the PID; a probe that disagrees is a
        // race or a blocked probe, not proof of death.
        ProbeOutcome::NoProcess | ProbeOutcome::Unavailable => ProcessLiveness::Alive,
    }
}

/// Return unknown liveness because this platform cannot verify a PID's start identity.
#[cfg(not(unix))]
pub fn probe_process_liveness(_pid: u32, _pid_start_time: Option<&str>) -> ProcessLiveness {
    ProcessLiveness::Unknown
}

#[cfg(unix)]
pub(super) fn signal_presence(target: libc::pid_t) -> SignalPresence {
    // Safety: signal 0 performs existence/permission checking only.
    let rc = unsafe { libc::kill(target, 0) };
    if rc == 0 {
        return SignalPresence::Present;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => SignalPresence::Present,
        Some(libc::ESRCH) => SignalPresence::Missing,
        _ => SignalPresence::Unknown,
    }
}

/// True when `pid` names a process that can still run.
///
/// Linux and macOS keep unreaped zombies visible to `kill(pid, 0)`; native
/// state probes report those processes dead here because they can no longer do
/// work. An unavailable native probe and `EPERM` remain conservatively alive.
#[cfg(unix)]
pub fn process_is_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if matches!(linux_process_state(pid), Some(('Z', _))) {
        return false;
    }
    #[cfg(target_os = "macos")]
    if let Some((is_zombie, _)) = darwin_process_state(pid) {
        return !is_zombie;
    }
    !matches!(signal_presence(pid as libc::pid_t), SignalPresence::Missing)
}

/// This platform lacks the PID-presence probe and always returns `false`.
#[cfg(not(unix))]
pub fn process_is_alive(_pid: u32) -> bool {
    false
}

/// True when `pid` is stopped by a signal (state `T`) and, when a versioned
/// identity token was recorded for it, is still that process.
///
/// Linux only; elsewhere this answers `false`, so a caller never reports a
/// process as stopped on a host that cannot tell.
pub fn probe_process_stopped(pid: u32, pid_start_time: Option<&str>) -> bool {
    #[cfg(target_os = "linux")]
    {
        if linux_process_stat(pid).is_none_or(|stat| stat.state != 'T') {
            return false;
        }
        match pid_start_time.filter(|token| is_stable_token(token)) {
            Some(recorded) => matches!(
                probe_process_start_identity_for_token(pid, recorded),
                ProbeOutcome::Token(current) if stable_tokens_match(recorded, &current)
            ),
            None => true,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, pid_start_time);
        false
    }
}

/// Probe whether a process group contains at least one process that can still
/// run. Zombie-only groups are `Exited`; failures to enumerate or inspect an
/// existing member are `Unknown`, never evidence of death.
/// On Linux, kernel-proven absence skips `/proc`; all other initial outcomes
/// still scan for members, with a fresh kernel fallback if the scan is empty
/// or unavailable. This observation does not establish ownership for signalling.
#[cfg(unix)]
pub fn probe_process_group_liveness(pgid: libc::pid_t) -> KernelLiveness {
    if pgid <= 1 {
        return KernelLiveness::Exited;
    }
    #[cfg(target_os = "linux")]
    {
        linux_probe_process_group_liveness_with(pgid, signal_presence, || {
            linux_process_group_liveness(pgid)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "macos")]
        if let Some(liveness) = darwin_process_group_liveness(pgid) {
            return liveness;
        }
        match signal_presence(-pgid) {
            SignalPresence::Present => KernelLiveness::Alive,
            SignalPresence::Missing => KernelLiveness::Exited,
            SignalPresence::Unknown => KernelLiveness::Unknown,
        }
    }
}

/// Process groups are a Unix concept; `i32` mirrors `libc::pid_t`, which is
/// not available off Unix.
#[cfg(not(unix))]
pub fn probe_process_group_liveness(_pgid: i32) -> KernelLiveness {
    KernelLiveness::Unknown
}
