use super::{KernelLiveness, SignalPresence};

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

/// Keep the scan lazy: only ESRCH proves absence, while EPERM is Present.
/// Never reuse the initial result after scanning; a group can disappear or
/// acquire a member during the scan. Partial scans retain their uncertainty.
#[cfg(target_os = "linux")]
pub(in crate::process) fn linux_probe_process_group_liveness_with(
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

/// Linux `/proc` group scan which distinguishes zombie-only groups from live
/// groups without changing the generic fail-safe behavior when `/proc` is
/// unavailable or incomplete.
#[cfg(target_os = "linux")]
pub(super) fn linux_process_group_liveness(pgid: libc::pid_t) -> Option<KernelLiveness> {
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
pub(in crate::process) fn linux_process_group_liveness_with(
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
