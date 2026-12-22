//! Host CPU and memory in absolute units, for the per-minute resource history.
//!
//! Linux utilization is shared by the opt-in resource throttle and forecast:
//! `/proc/stat` busy ticks exclude idle and I/O wait. macOS reads aggregate
//! Mach CPU ticks and VM statistics. Memory uses the throttle's accounting
//! on each platform, in bytes. Injected proc roots always read fixture files.

use orbit_common::fs::io::open_read_only_no_follow;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// How often a delivery worker samples its scope and the host. A run minute's
/// `samples` count therefore bounds how much of the minute it covered.
pub const RESOURCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

/// One reading of the host's cumulative CPU ticks and current memory use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostUsageReading {
    pub(super) ticks: CpuTicks,
    /// Online host CPUs (the `cpuN` count for procfs).
    pub cpu_count: u32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
}

impl HostUsageReading {
    /// Busy and total ticks in one usable interval. Mach counters wrap
    /// individually at 32 bits; procfs counters must advance monotonically.
    /// Stalled counters or a changed CPU count cannot measure utilization.
    pub fn cpu_delta(self, before: Self) -> Option<(u64, u64)> {
        if self.cpu_count != before.cpu_count {
            return None;
        }
        let (busy, total) = match (self.ticks, before.ticks) {
            (
                CpuTicks::Proc { busy, total },
                CpuTicks::Proc {
                    busy: old_busy,
                    total: old_total,
                },
            ) => (busy.checked_sub(old_busy)?, total.checked_sub(old_total)?),
            #[cfg(any(target_os = "macos", test))]
            (CpuTicks::Mach(current), CpuTicks::Mach(old)) => {
                let delta =
                    std::array::from_fn::<_, 4, _>(|i| u64::from(current[i].wrapping_sub(old[i])));
                let total = delta.iter().sum::<u64>();
                (total - delta[2], total)
            }
            #[cfg(any(target_os = "macos", test))]
            _ => return None,
        };
        (total > 0 && busy <= total).then_some((busy, total))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum CpuTicks {
    Proc {
        busy: u64,
        total: u64,
    },
    #[cfg(any(target_os = "macos", test))]
    Mach([u32; 4]),
}

/// Read native macOS statistics for the default `/proc` root, otherwise
/// `<proc_root>/{stat,meminfo}` through read-only, no-follow descriptors.
/// Symlinked or non-regular leaves and failed sources are unknown, never zero use.
pub fn read_host_usage(proc_root: &Path) -> Option<HostUsageReading> {
    #[cfg(target_os = "macos")]
    if proc_root == Path::new("/proc") {
        return super::platform::with_mach_host(|host| {
            let ticks = super::platform::host_cpu_ticks(host)?;
            // SAFETY: sysconf has no pointer arguments and counts online CPUs.
            let cpu_count = u32::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) })
                .ok()
                .filter(|count| *count > 0)?;
            let (memory_used_bytes, memory_total_bytes) = super::platform::host_memory_bytes(host)?;
            Some(HostUsageReading {
                ticks: CpuTicks::Mach(ticks),
                cpu_count,
                memory_used_bytes,
                memory_total_bytes,
            })
        });
    }
    let (busy_ticks, total_ticks, cpu_count) =
        parse_stat(&read_proc(&proc_root.join("stat"), 1 << 20)?)?;
    let (memory_used_bytes, memory_total_bytes) =
        parse_meminfo(&read_proc(&proc_root.join("meminfo"), 1 << 20)?)?;
    Some(HostUsageReading {
        ticks: CpuTicks::Proc {
            busy: busy_ticks,
            total: total_ticks,
        },
        cpu_count,
        memory_used_bytes,
        memory_total_bytes,
    })
}

pub(super) fn read_proc(path: &Path, max_bytes: u64) -> Option<String> {
    let file = open_read_only_no_follow(path).ok()?;
    // Inspect and read the same descriptor: a leaf replaced after the shared
    // pathname check must not become a symlink read or a blocking FIFO read.
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = String::new();
    file.take(max_bytes).read_to_string(&mut data).ok()?;
    Some(data)
}

/// The aggregate `cpu` line's busy and total ticks, and the `cpuN` count.
/// `guest` and `guest_nice` are already inside `user` and `nice`, so only the
/// first eight fields count.
fn parse_stat(data: &str) -> Option<(u64, u64, u32)> {
    let mut aggregate = None;
    let mut cpu_count = 0u32;
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("cpu") => {
                let ticks = fields
                    .take(8)
                    .map(|field| field.parse::<u64>().ok())
                    .collect::<Option<Vec<_>>>()?;
                // user nice system idle iowait irq softirq steal
                if ticks.len() < 5 {
                    return None;
                }
                let total = ticks
                    .iter()
                    .try_fold(0u64, |sum, &ticks| sum.checked_add(ticks))?;
                let busy = total.checked_sub(ticks[3])?.checked_sub(ticks[4])?;
                aggregate = Some((busy, total));
            }
            Some(name)
                if name
                    .strip_prefix("cpu")
                    .is_some_and(|index| index.parse::<u32>().is_ok()) =>
            {
                cpu_count += 1;
            }
            _ => {}
        }
    }
    let (busy, total) = aggregate?;
    (cpu_count > 0).then_some((busy, total, cpu_count))
}

/// `MemTotal - MemAvailable` and `MemTotal`, in bytes.
pub(super) fn parse_meminfo(data: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in data.lines() {
        let mut parts = line.split_whitespace();
        let slot = match parts.next() {
            Some("MemTotal:") => &mut total,
            Some("MemAvailable:") => &mut available,
            _ => continue,
        };
        let value = parts.next()?.parse::<u64>().ok()?;
        if parts.next() != Some("kB") {
            return None;
        }
        *slot = Some(value.checked_mul(1024)?);
    }
    let (total, available) = (total?, available?);
    (total > 0 && available <= total).then(|| (total - available, total))
}
