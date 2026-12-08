//! Process-start identity, process state, and liveness probes.

mod token;

#[cfg(all(test, target_os = "macos"))]
pub(super) use token::darwin_lstart_utc;
pub(crate) use token::self_start_identity_probe_blocker;
#[cfg(all(test, target_os = "linux"))]
pub(super) use token::with_identity_proc_root;
pub use token::{
    STABLE_TOKEN_PREFIX, STABLE_TOKEN_PREFIX_V1, STABLE_TOKEN_PREFIX_V3, current_pid_namespace,
    is_stable_token, pid_namespace_scope, probe_process_start_identity,
    probe_process_start_identity_for_token, process_start_identity_token, stable_tokens_match,
    token_pid_namespace, token_start_identity,
};

/// Where the observer stands relative to the PID namespace a token was
/// written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidNamespaceScope {
    /// Observer and writer share a PID namespace: PIDs mean the same thing on
    /// both sides, so liveness probes are authoritative.
    Same,
    /// Observer is in a different PID namespace than the writer, or on a host
    /// without PID namespaces reading a token that records one. The recorded
    /// PID names a different process here, or none at all; no probe run from
    /// this side can say anything about the recorded process.
    Foreign,
    /// One side did not record a namespace (v1/legacy token, no token, or a
    /// Linux host that cannot report one). Probes are treated as
    /// authoritative, as they were before [ORB-10594].
    Unknown,
}

/// Outcome of a single process-start identity probe.
///
/// Readers must distinguish a *probe failure* (`Unavailable`) from a
/// *process-not-found* result (`NoProcess`): the former indicates we cannot
/// tell whether the PID is alive (unreadable kernel data, spawn error, etc.)
/// and must not be enough to terminalize a still-running worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The probe succeeded and produced a non-empty versioned token.
    Token(String),
    /// The process record was absent (`ps` exited non-zero or returned an
    /// empty token on hosts using that fallback).
    NoProcess,
    /// Kernel data could not be read or parsed, or the fallback command
    /// failed to spawn. Identity cannot be probed; defer to other liveness
    /// signals.
    Unavailable,
}

/// Liveness of a PID recorded earlier in a run, judged against the identity
/// token captured when the PID was recorded [ORB-10496].
///
/// The distinction that matters to an operator is `Alive` vs `Exited`: a
/// long-running agent subprocess and a dead one otherwise look identical from
/// outside the process tree. `Unknown` means the host cannot answer (non-Unix),
/// and must never be read as "dead".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLiveness {
    /// The PID exists and is not a zombie. A recorded identity token either
    /// matches or could not be checked. This conservative observation is not
    /// proof of identity and must not authorize signalling the process.
    Alive,
    /// The PID is gone, is an unreaped zombie, or is now held by a different
    /// process (recorded identity token no longer matches).
    Exited,
    /// Liveness cannot be probed on this platform.
    Unknown,
}

impl ProcessLiveness {
    /// Stable wire token for JSON/table surfaces.
    pub fn as_str(self) -> &'static str {
        match self {
            ProcessLiveness::Alive => "alive",
            ProcessLiveness::Exited => "exited",
            ProcessLiveness::Unknown => "unknown",
        }
    }
}

/// Kernel-level activity state for a PID or process group.
///
/// `Unknown` is deliberately distinct from `Exited`: callers which make a
/// safety decision must preserve the possibility that work is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelLiveness {
    /// The kernel evidence confirms the target is still present.
    Alive,
    /// The kernel evidence confirms the target is gone.
    Exited,
    /// The probe could not establish presence or exit. Preserve the possibility that the target is
    /// alive.
    Unknown,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SignalPresence {
    Present,
    Missing,
    Unknown,
}

/// The `/proc/<pid>/stat` fields a process-tree walk needs.
///
/// Single owner for `/proc/<pid>/stat` field offsets: every Linux caller
/// parses through [`parse_linux_process_stat`] so a miscounted field cannot
/// be wrong in one copy only.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxProcessStat {
    /// Run state: `R`, `S`, `D`, `T` (stopped by a signal), `t` (stopped
    /// under a tracer), `Z`, ...
    pub state: char,
    /// Parent process ID from Linux stat field 4.
    pub parent_pid: u32,
    /// Process group ID from Linux stat field 5.
    pub process_group: libc::pid_t,
    /// Start time in clock ticks after boot. With the pid it names one
    /// process: a reused pid starts later.
    pub start_ticks: u64,
    /// Own user CPU time in clock ticks (`utime`, field 14).
    pub utime_ticks: u64,
    /// Own system CPU time in clock ticks (`stime`, field 15).
    pub stime_ticks: u64,
    /// Waited-for children's user CPU time in clock ticks (`cutime`, field 16).
    pub cutime_ticks: u64,
    /// Waited-for children's system CPU time in clock ticks (`cstime`, field 17).
    pub cstime_ticks: u64,
}

/// Fields returned by the macOS BSD process information query.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy)]
pub struct DarwinBsdInfo {
    /// Whether the process is a zombie.
    pub is_zombie: bool,
    /// Parent process ID.
    pub ppid: u32,
    /// Process group ID.
    pub pgid: u32,
    /// Effective user ID.
    pub uid: u32,
    /// Start time in seconds.
    pub start_tvsec: u64,
    /// Start time's microsecond component.
    pub start_tvusec: u64,
}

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
fn signal_presence(target: libc::pid_t) -> SignalPresence {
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

/// Linux `/proc/<pid>/stat` run state and process-group id.
///
/// Exposed so callers that need the zombie distinction for a *group* (not just
/// a single PID) can reuse the same parse instead of re-deriving it.
#[cfg(target_os = "linux")]
pub fn linux_process_state(pid: u32) -> Option<(char, libc::pid_t)> {
    linux_process_stat(pid).map(|stat| (stat.state, stat.process_group))
}

/// Parse `/proc/<pid>/stat`. `None` when the process is gone or its record
/// is unreadable.
#[cfg(target_os = "linux")]
pub fn linux_process_stat(pid: u32) -> Option<LinuxProcessStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_process_stat(&stat)
}

/// Parse one `/proc/<pid>/stat` line into its kernel fields.
///
/// The single owner for stat field offsets. Callers that read through an
/// injected proc root, or that must tell "gone" from "unreadable", keep doing
/// their own read and pass the text in here.
#[cfg(target_os = "linux")]
pub fn parse_linux_process_stat(stat: &str) -> Option<LinuxProcessStat> {
    // comm (field 2) can contain spaces and ')', so split at its last ')'.
    // The tail starts at field 3: state (0), ppid (1), pgrp (2), session
    // (3), tty_nr (4), tpgid (5), flags (6), minflt (7), cminflt (8), majflt
    // (9), cmajflt (10), utime (11), stime (12), cutime (13), cstime (14),
    // priority (15), nice (16), num_threads (17), itrealvalue (18),
    // starttime (19).
    let (_, tail) = stat.rsplit_once(')')?;
    let fields = tail.split_whitespace().collect::<Vec<_>>();
    Some(LinuxProcessStat {
        state: fields.first()?.chars().next()?,
        parent_pid: fields.get(1)?.parse().ok()?,
        process_group: fields.get(2)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
        utime_ticks: fields.get(11)?.parse().ok()?,
        stime_ticks: fields.get(12)?.parse().ok()?,
        cutime_ticks: fields.get(13)?.parse().ok()?,
        cstime_ticks: fields.get(14)?.parse().ok()?,
    })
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

/// Query BSD process information, optionally including zombie records.
///
/// Returns `None` when the process is gone and an error when it cannot be read.
#[cfg(target_os = "macos")]
pub fn darwin_bsd_info(pid: u32, include_zombies: bool) -> std::io::Result<Option<DarwinBsdInfo>> {
    use std::mem::{MaybeUninit, size_of};
    let pid = libc::pid_t::try_from(pid)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let expected = i32::try_from(size_of::<libc::proc_bsdinfo>())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // Safety: errno is thread-local, and info has expected writable bytes.
    // Read the structure only after libproc reports writing it completely.
    let written = unsafe {
        *libc::__error() = 0;
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            u64::from(include_zombies),
            info.as_mut_ptr().cast(),
            expected,
        )
    };
    if written != expected {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH | libc::ENOENT) => Ok(None),
            _ => Err(error),
        };
    }
    // Safety: libproc reported a complete structure.
    let info = unsafe { info.assume_init() };
    Ok(Some(DarwinBsdInfo {
        is_zombie: info.pbi_status == libc::SZOMB,
        ppid: info.pbi_ppid,
        pgid: info.pbi_pgid,
        uid: info.pbi_uid,
        start_tvsec: info.pbi_start_tvsec,
        start_tvusec: info.pbi_start_tvusec,
    }))
}

#[cfg(target_os = "macos")]
pub(crate) fn darwin_start_time(info: &DarwinBsdInfo) -> u64 {
    (info.start_tvsec << 20) | info.start_tvusec.min((1 << 20) - 1)
}

#[cfg(target_os = "macos")]
fn darwin_start_seconds(starttime: u64) -> u64 {
    starttime >> 20
}

/// Native Darwin process state and process-group id. A failed query is
/// inconclusive; callers retain `kill(..., 0)` as a conservative probe.
#[cfg(target_os = "macos")]
fn darwin_process_state(pid: u32) -> Option<(bool, libc::pid_t)> {
    let info = darwin_bsd_info(pid, true).ok()??;
    Some((info.is_zombie, libc::pid_t::try_from(info.pgid).ok()?))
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

/// Keep the scan lazy: only ESRCH proves absence, while EPERM is Present.
/// Never reuse the initial result after scanning; a group can disappear or
/// acquire a member during the scan. Partial scans retain their uncertainty.
#[cfg(target_os = "linux")]
pub(super) fn linux_probe_process_group_liveness_with(
    pgid: libc::pid_t,
    mut presence: impl FnMut(libc::pid_t) -> SignalPresence,
    scan: impl FnOnce() -> Option<KernelLiveness>,
) -> KernelLiveness {
    if presence(-pgid) == SignalPresence::Missing {
        return KernelLiveness::Exited;
    }
    if let Some(liveness) = scan() {
        return liveness;
    }
    match presence(-pgid) {
        SignalPresence::Present => KernelLiveness::Alive,
        SignalPresence::Missing => KernelLiveness::Exited,
        SignalPresence::Unknown => KernelLiveness::Unknown,
    }
}

/// Process groups are a Unix concept; `i32` mirrors `libc::pid_t`, which is
/// not available off Unix.
#[cfg(not(unix))]
pub fn probe_process_group_liveness(_pgid: i32) -> KernelLiveness {
    KernelLiveness::Unknown
}

/// Linux `/proc` group scan which distinguishes zombie-only groups from live
/// groups without changing the generic fail-safe behavior when `/proc` is
/// unavailable or incomplete.
#[cfg(target_os = "linux")]
fn linux_process_group_liveness(pgid: libc::pid_t) -> Option<KernelLiveness> {
    linux_process_group_liveness_with(
        pgid,
        std::fs::read_dir("/proc")
            .map(|entries| entries.map(|entry| entry.map(|entry| entry.file_name()))),
        |pid| std::fs::read_to_string(format!("/proc/{pid}/stat")),
    )
}

/// I/O seams keep disappearing PIDs distinct from an incomplete scan. A
/// readable live member is conclusive even if other observations failed.
#[cfg(target_os = "linux")]
pub(super) fn linux_process_group_liveness_with(
    pgid: libc::pid_t,
    entries: std::io::Result<impl IntoIterator<Item = std::io::Result<std::ffi::OsString>>>,
    mut read_stat: impl FnMut(u32) -> std::io::Result<String>,
) -> Option<KernelLiveness> {
    let entries = entries.ok()?;
    let mut found_group_member = false;
    let mut unknown_member = false;
    for entry in entries {
        let name = match entry {
            Ok(name) => name,
            Err(_) => {
                unknown_member = true;
                continue;
            }
        };
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let stat = match read_stat(pid) {
            Ok(stat) => stat,
            // A PID may vanish between readdir and reading stat. It cannot
            // keep this group alive; other I/O errors cannot prove that.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                unknown_member = true;
                continue;
            }
        };
        let Some(stat) = parse_linux_process_stat(&stat) else {
            unknown_member = true;
            continue;
        };
        if stat.process_group != pgid {
            continue;
        }
        found_group_member = true;
        if stat.state != 'Z' {
            return Some(KernelLiveness::Alive);
        }
    }
    if unknown_member {
        // The public probe returns this uncertainty directly. In particular,
        // a visible zombie cannot authorize cleanup to skip SIGKILL while an
        // unreadable PID might still be running in the group.
        Some(KernelLiveness::Unknown)
    } else {
        found_group_member.then_some(KernelLiveness::Exited)
    }
}

/// Enumerate the PIDs in Darwin process group `pgid` via libproc, retrying with
/// doubled buffers (up to 3 attempts) if the group grows between probe and fill
/// so a truncated snapshot is never mistaken for the complete group.
#[cfg(target_os = "macos")]
pub(super) fn darwin_list_pgrp_pids(pgid: libc::pid_t) -> std::io::Result<Vec<libc::pid_t>> {
    use std::ffi::c_void;
    use std::io;

    fn query(pgid: libc::pid_t, buffer: Option<&mut [libc::pid_t]>) -> io::Result<usize> {
        let (ptr, buffer_size) = match buffer {
            Some(pids) if !pids.is_empty() => (
                pids.as_mut_ptr().cast::<c_void>(),
                i32::try_from(std::mem::size_of_val(pids)).map_err(io::Error::other)?,
            ),
            _ => (std::ptr::null_mut(), 0),
        };
        // SAFETY: `ptr` is either null with `buffer_size == 0` (size probe) or
        // writable for `buffer_size` bytes; `__error` is thread-local and
        // cleared so `0` (empty group) is distinct from errors. Unlike
        // `proc_listpids`, `proc_listpgrppids` divides the kernel's byte count
        // by `sizeof(int)` before returning.
        let (count, errno) = unsafe {
            *libc::__error() = 0;
            let count = libc::proc_listpgrppids(pgid, ptr, buffer_size);
            (count, *libc::__error())
        };
        if count < 0 {
            return Err(if errno != 0 {
                io::Error::from_raw_os_error(errno)
            } else {
                io::Error::other("process group snapshot failed")
            });
        }
        if count == 0 {
            return if errno == 0 {
                Ok(0)
            } else {
                Err(io::Error::from_raw_os_error(errno))
            };
        }
        usize::try_from(count).map_err(io::Error::other)
    }

    let required = query(pgid, None)?;
    if required == 0 {
        return Ok(Vec::new());
    }

    let mut slots = required.saturating_mul(2).max(16);
    for _ in 0..3 {
        let mut pids = vec![0 as libc::pid_t; slots];
        let written_count = query(pgid, Some(&mut pids))?;
        if written_count == 0 {
            return Ok(Vec::new());
        }
        if written_count >= pids.len() {
            slots = slots.saturating_mul(2);
            continue;
        }
        pids.truncate(written_count);
        return Ok(pids);
    }
    Err(io::Error::other("process group snapshot overflow"))
}

/// Darwin libproc group scan. Empty, failed, or overflowing snapshots fall back
/// to the conservative `signal_presence(-pgid)` check.
#[cfg(target_os = "macos")]
fn darwin_process_group_liveness(pgid: libc::pid_t) -> Option<KernelLiveness> {
    let pids = match darwin_list_pgrp_pids(pgid) {
        Ok(pids) if !pids.is_empty() => pids,
        _ => {
            return match signal_presence(-pgid) {
                SignalPresence::Missing => Some(KernelLiveness::Exited),
                SignalPresence::Present | SignalPresence::Unknown => None,
            };
        }
    };
    Some(darwin_group_liveness_from_pids(pgid, &pids))
}

#[cfg(target_os = "macos")]
fn darwin_group_liveness_from_pids(pgid: libc::pid_t, pids: &[libc::pid_t]) -> KernelLiveness {
    let mut found_zombie = false;
    let mut unknown_member = false;
    for &pid in pids.iter().filter(|pid| **pid > 0) {
        let Ok(pid_u32) = u32::try_from(pid) else {
            unknown_member = true;
            continue;
        };
        match darwin_process_state(pid_u32) {
            Some((false, member_pgid)) if member_pgid == pgid => return KernelLiveness::Alive,
            Some((true, member_pgid)) if member_pgid == pgid => found_zombie = true,
            Some(_) => {}
            None => match signal_presence(pid) {
                SignalPresence::Missing => {}
                SignalPresence::Present | SignalPresence::Unknown => unknown_member = true,
            },
        }
    }
    if unknown_member {
        KernelLiveness::Unknown
    } else if found_zombie {
        KernelLiveness::Exited
    } else {
        match signal_presence(-pgid) {
            SignalPresence::Missing => KernelLiveness::Exited,
            SignalPresence::Present | SignalPresence::Unknown => KernelLiveness::Unknown,
        }
    }
}
