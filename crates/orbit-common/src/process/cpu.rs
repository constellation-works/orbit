//! CPU time used by this process and the children it has reaped.

use std::time::Duration;

/// User and system CPU time of this process plus its reaped children, as
/// `getrusage` reports them. A running or detached child is not counted. Zero
/// on a platform without `getrusage`.
#[must_use]
pub fn process_cpu_time() -> Duration {
    #[cfg(unix)]
    {
        usage_cpu_time(libc::RUSAGE_SELF) + usage_cpu_time(libc::RUSAGE_CHILDREN)
    }
    #[cfg(not(unix))]
    {
        Duration::ZERO
    }
}

#[cfg(unix)]
fn usage_cpu_time(who: libc::c_int) -> Duration {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` only writes through the pointer, which is valid for
    // one `rusage`.
    if unsafe { libc::getrusage(who, usage.as_mut_ptr()) } != 0 {
        return Duration::ZERO;
    }
    // SAFETY: the buffer was zeroed, a valid `rusage`, and then filled.
    let usage = unsafe { usage.assume_init() };
    timeval_duration(usage.ru_utime) + timeval_duration(usage.ru_stime)
}

#[cfg(unix)]
fn timeval_duration(value: libc::timeval) -> Duration {
    Duration::from_secs(u64::try_from(value.tv_sec).unwrap_or(0))
        + Duration::from_micros(u64::try_from(value.tv_usec).unwrap_or(0))
}
