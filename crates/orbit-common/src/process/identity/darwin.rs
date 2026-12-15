use super::probe::signal_presence;
use super::{KernelLiveness, SignalPresence};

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
pub(super) fn darwin_start_seconds(starttime: u64) -> u64 {
    starttime >> 20
}

/// Native Darwin process state and process-group id. A failed query is
/// inconclusive; callers retain `kill(..., 0)` as a conservative probe.
#[cfg(target_os = "macos")]
pub(super) fn darwin_process_state(pid: u32) -> Option<(bool, libc::pid_t)> {
    let info = darwin_bsd_info(pid, true).ok()??;
    Some((info.is_zombie, libc::pid_t::try_from(info.pgid).ok()?))
}

/// Enumerate the PIDs in Darwin process group `pgid` via libproc, retrying with
/// doubled buffers (up to 3 attempts) if the group grows between probe and fill
/// so a truncated snapshot is never mistaken for the complete group.
#[cfg(target_os = "macos")]
pub(in crate::process) fn darwin_list_pgrp_pids(
    pgid: libc::pid_t,
) -> std::io::Result<Vec<libc::pid_t>> {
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
pub(super) fn darwin_process_group_liveness(pgid: libc::pid_t) -> Option<KernelLiveness> {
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
