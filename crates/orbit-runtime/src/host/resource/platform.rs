//! Platform reads only: procfs, sysctl/Mach and statvfs through fs2.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use super::{DiskSample, HostCpuTickHistory, HostResourceProbe, HostResourceSample};

/// Cross XNU's one-second cache window when no usable measurement is available.
#[cfg(any(target_os = "macos", test))]
pub(super) const CPU_BASELINE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1100);

#[cfg(test)]
pub(super) trait CpuTickSeam: Send + Sync {
    fn read_ticks(&self) -> Option<CpuTickSample>;
    fn wait(&self, duration: std::time::Duration);
    fn wall_now(&self) -> chrono::DateTime<chrono::Utc>;
    fn before_history_hint_read(&self) {}
    fn after_history_hint_read(&self) {}
}

pub(super) struct NativeProbe {
    cache: Mutex<Option<NativeCache>>,
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
    proc_root: PathBuf,
    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    cpu_ticks: Mutex<HostCpuTickHistory>,
    #[cfg(test)]
    cpu_tick_seam: Option<Arc<dyn CpuTickSeam>>,
}

impl NativeProbe {
    pub(super) fn with_clock(now: Arc<dyn Fn() -> Instant + Send + Sync>) -> Self {
        Self {
            cache: Mutex::new(None),
            now,
            proc_root: PathBuf::from("/proc"),
            #[cfg(any(target_os = "macos", target_os = "linux", test))]
            cpu_ticks: Mutex::new(HostCpuTickHistory::default()),
            #[cfg(test)]
            cpu_tick_seam: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_cpu_tick_seam(
        now: Arc<dyn Fn() -> Instant + Send + Sync>,
        seam: Arc<dyn CpuTickSeam>,
    ) -> Self {
        Self {
            cpu_tick_seam: Some(seam),
            ..Self::with_clock(now)
        }
    }

    #[cfg(test)]
    pub(super) fn cpu_ticks_is_locked(&self) -> bool {
        self.cpu_ticks.try_lock().is_err()
    }
}

impl NativeProbe {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn with_proc_root(
        root: PathBuf,
        now: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            proc_root: root,
            ..Self::with_clock(now)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
impl NativeProbe {
    fn prepare_cpu_ticks(
        &self,
        history_hint: &dyn Fn() -> HostCpuTickHistory,
        measure: impl FnOnce(&mut HostCpuTickHistory),
        now: impl Fn() -> chrono::DateTime<chrono::Utc>,
    ) {
        if self.cached_sample_at(&[]).is_some() {
            return;
        }
        let mut history = self
            .cpu_ticks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // Read the cutoff after observing the shared hint so a valid hint
        // published during the read is not rejected as future-dated.
        let hint = history_hint();
        history.adopt_newer_at(hint, now());
        measure(&mut history);
        // A concurrent preparation or sample may already have advanced the
        // local history. Acquire the publication lock before reading the cutoff
        // so a valid newer incumbent is never misclassified as future-dated and
        // overwritten, while genuinely future-dated history still cannot block
        // a freshly measured window.
        let mut local = self
            .cpu_ticks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        local.adopt_newer_at(history, now());
    }

    fn measure_cpu_ticks(&self, history: &mut HostCpuTickHistory) {
        #[cfg(test)]
        if let Some(seam) = &self.cpu_tick_seam {
            history.measure(|| seam.read_ticks(), |duration| seam.wait(duration));
            #[cfg(target_os = "macos")]
            return;
        }
        #[cfg(target_os = "macos")]
        with_mach_host(|host| {
            history.measure(|| read_mach_ticks(host), std::thread::sleep);
        });
    }

    fn cpu_wall_now(&self) -> chrono::DateTime<chrono::Utc> {
        #[cfg(test)]
        if let Some(seam) = &self.cpu_tick_seam {
            return seam.wall_now();
        }
        chrono::Utc::now()
    }

    fn cpu_percent_with(
        &self,
        history: &mut HostCpuTickHistory,
        read_ticks: impl FnOnce() -> Option<CpuTickSample>,
    ) -> Option<f64> {
        // Hold `cpu_ticks` across the tick read so a concurrent preparation
        // cannot publish a newer window between reading `current` and
        // observing it.
        let mut local = self
            .cpu_ticks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = read_ticks();
        if let Some(current) = current.as_ref() {
            local.adopt_newer_at(history.clone(), current.sampled_at);
        }
        let percent = local.observe(current);
        *history = local.clone();
        percent
    }
}

#[cfg(target_os = "linux")]
impl NativeProbe {
    fn cpu_memory(
        &self,
        history: &mut HostCpuTickHistory,
    ) -> (Option<f64>, Option<f64>, Option<f64>) {
        #[cfg(test)]
        if let Some(seam) = &self.cpu_tick_seam {
            let cpu = self.cpu_percent_with(history, || seam.read_ticks());
            return (cpu, cpu, None);
        }
        let cpu =
            super::usage::read_proc(&self.proc_root.join("loadavg"), 65536).and_then(|data| {
                let load: f64 = data.split_whitespace().next()?.parse().ok()?;
                // SAFETY: sysconf with this constant has no pointer arguments. Use
                // all online host CPUs, not the caller's affinity/cgroup budget.
                let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
                (cores > 0 && load.is_finite() && load >= 0.0).then(|| 100.0 * load / cores as f64)
            });
        let memory = super::usage::read_proc(&self.proc_root.join("meminfo"), 65536)
            .and_then(|data| super::usage::parse_meminfo(&data))
            .map(|(used, total)| 100.0 * used as f64 / total as f64);
        let mut local = self
            .cpu_ticks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if history.proc.as_ref().is_some_and(|shared| {
            local
                .proc
                .as_ref()
                .is_none_or(|old| shared.sampled_at > old.sampled_at)
        }) {
            local.proc = history.proc.clone();
        }
        let current = super::read_host_usage(&self.proc_root).map(|reading| ProcCpuTickSample {
            sampled_at: chrono::Utc::now(),
            reading,
        });
        let utilization = current.as_ref().and_then(|current| {
            let old = local.proc.as_ref()?;
            let age = current
                .sampled_at
                .signed_duration_since(old.sampled_at)
                .to_std()
                .ok()?;
            if age.is_zero() || age > super::RESOURCE_MAX_AGE {
                return None;
            }
            let (busy, total) = current.reading.cpu_delta(old.reading)?;
            Some(100.0 * busy as f64 / total as f64)
        });
        local.proc = current;
        history.proc = local.proc.clone();
        (cpu, utilization, memory)
    }
}

#[cfg(target_os = "macos")]
impl NativeProbe {
    fn cpu_memory(
        &self,
        history: &mut HostCpuTickHistory,
    ) -> (Option<f64>, Option<f64>, Option<f64>) {
        #[cfg(test)]
        if let Some(seam) = &self.cpu_tick_seam {
            let cpu = self.cpu_percent_with(history, || seam.read_ticks());
            return (cpu, cpu, None);
        }
        with_mach_host(|host| {
            let cpu = self.cpu_percent(host, history);
            let memory =
                host_memory_bytes(host).map(|(used, total)| 100.0 * used as f64 / total as f64);
            (cpu, cpu, memory)
        })
    }
}

#[cfg(target_os = "macos")]
impl NativeProbe {
    fn cpu_percent(
        &self,
        host: libc::mach_port_t,
        history: &mut HostCpuTickHistory,
    ) -> Option<f64> {
        self.cpu_percent_with(history, || read_mach_ticks(host))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl NativeProbe {
    fn cpu_memory(
        &self,
        _history: &mut HostCpuTickHistory,
    ) -> (Option<f64>, Option<f64>, Option<f64>) {
        #[cfg(test)]
        if let Some(seam) = &self.cpu_tick_seam {
            let cpu = self.cpu_percent_with(_history, || seam.read_ticks());
            return (cpu, cpu, None);
        }
        (None, None, None)
    }
}

impl Default for NativeProbe {
    fn default() -> Self {
        Self::with_clock(Arc::new(Instant::now))
    }
}

impl HostResourceProbe for NativeProbe {
    #[cfg(any(target_os = "macos", test))]
    fn prepare(&self, history_hint: &dyn Fn() -> HostCpuTickHistory) {
        #[cfg(all(not(target_os = "macos"), test))]
        if self.cpu_tick_seam.is_none() {
            return;
        }
        let wrapped_hint = || {
            #[cfg(test)]
            if let Some(seam) = &self.cpu_tick_seam {
                seam.before_history_hint_read();
            }
            let hint = history_hint();
            #[cfg(test)]
            if let Some(seam) = &self.cpu_tick_seam {
                seam.after_history_hint_read();
            }
            hint
        };
        self.prepare_cpu_ticks(
            &wrapped_hint,
            |history| self.measure_cpu_ticks(history),
            || self.cpu_wall_now(),
        );
    }

    fn cached_sample_at(&self, _paths: &[PathBuf]) -> Option<chrono::DateTime<chrono::Utc>> {
        let guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = guard.as_ref()?;
        ((self.now)().saturating_duration_since(cache.at) < super::RESOURCE_CACHE_TTL)
            .then_some(cache.sampled_at)
    }

    fn sample(&self, paths: &[PathBuf]) -> HostResourceSample {
        self.sample_with_cpu_history(paths, &mut HostCpuTickHistory::default())
    }

    fn sample_with_cpu_history(
        &self,
        paths: &[PathBuf],
        history: &mut HostCpuTickHistory,
    ) -> HostResourceSample {
        // CPU/memory are shared even when many workspaces request different
        // disk paths. Bound disk memo size as well as its lifetime.
        let mut guard = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = guard.as_ref().is_none_or(|cache| {
            (self.now)().saturating_duration_since(cache.at) >= super::RESOURCE_CACHE_TTL
        });
        if expired {
            let (cpu_percent, cpu_utilization_percent, memory_percent) = self.cpu_memory(history);
            *guard = Some(NativeCache {
                at: (self.now)(),
                sampled_at: chrono::Utc::now(),
                cpu_percent,
                cpu_utilization_percent,
                memory_percent,
                io_full_percent: io_full_avg60(&self.proc_root),
                disks: BTreeMap::new(),
            });
        }
        #[cfg(any(target_os = "macos", test))]
        let sync_cpu_ticks = {
            #[cfg(target_os = "macos")]
            {
                true
            }
            #[cfg(all(not(target_os = "macos"), test))]
            {
                self.cpu_tick_seam.is_some()
            }
        };
        #[cfg(any(target_os = "macos", test))]
        if sync_cpu_ticks {
            let local = self
                .cpu_ticks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if local.latest.as_ref().is_some_and(|latest| {
                history
                    .latest
                    .as_ref()
                    .is_none_or(|shared| latest.sampled_at > shared.sampled_at)
            }) {
                *history = local.clone();
            }
        }
        #[cfg(target_os = "linux")]
        {
            #[cfg(test)]
            let sync_proc = self.cpu_tick_seam.is_none();
            #[cfg(not(test))]
            let sync_proc = true;
            if sync_proc {
                let local = self
                    .cpu_ticks
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if local.proc.as_ref().is_some_and(|latest| {
                    history
                        .proc
                        .as_ref()
                        .is_none_or(|shared| latest.sampled_at > shared.sampled_at)
                }) {
                    history.proc = local.proc.clone();
                }
            }
        }
        let Some(cache) = guard.as_mut() else {
            return HostResourceSample {
                sampled_at: chrono::Utc::now(),
                cpu_percent: None,
                cpu_utilization_percent: None,
                memory_percent: None,
                io_full_percent: None,
                disks: paths
                    .iter()
                    .map(|path| DiskSample {
                        path: path.clone(),
                        used_percent: None,
                    })
                    .collect(),
            };
        };
        // Many watched paths (every workspace root and its worktrees dir)
        // share one filesystem. Probe each distinct nearest existing
        // ancestor once per sample instead of statvfs-ing every path.
        let mut percent_by_ancestor: BTreeMap<PathBuf, Option<f64>> = BTreeMap::new();
        let disks = paths
            .iter()
            .map(|path| {
                if !cache.disks.contains_key(path) {
                    if cache.disks.len() >= 256 {
                        cache.disks.pop_first();
                    }
                    let percent = match nearest_existing_ancestor(path) {
                        Some(ancestor) => *percent_by_ancestor
                            .entry(ancestor.clone())
                            .or_insert_with(|| disk_percent_at(&ancestor)),
                        None => None,
                    };
                    cache.disks.insert(path.clone(), percent);
                }
                DiskSample {
                    path: path.clone(),
                    used_percent: cache.disks.get(path).copied().flatten(),
                }
            })
            .collect();
        HostResourceSample {
            sampled_at: cache.sampled_at,
            cpu_percent: cache.cpu_percent,
            cpu_utilization_percent: cache.cpu_utilization_percent,
            memory_percent: cache.memory_percent,
            io_full_percent: cache.io_full_percent,
            disks,
        }
    }
}

struct NativeCache {
    at: Instant,
    sampled_at: chrono::DateTime<chrono::Utc>,
    cpu_percent: Option<f64>,
    cpu_utilization_percent: Option<f64>,
    memory_percent: Option<f64>,
    io_full_percent: Option<f64>,
    disks: BTreeMap<PathBuf, Option<f64>>,
}

/// One timestamped observation of the host's aggregate tick counters.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct CpuTickSample {
    pub sampled_at: chrono::DateTime<chrono::Utc>,
    pub ticks: [u32; 4],
}

#[cfg(any(target_os = "macos", test))]
impl HostCpuTickHistory {
    /// Prepare a real CPU window outside the monitor and probe locks.
    pub(super) fn measure(
        &mut self,
        mut read: impl FnMut() -> Option<CpuTickSample>,
        wait: impl FnOnce(std::time::Duration),
    ) -> Option<f64> {
        let Some(current) = read() else {
            *self = Self::default();
            return None;
        };
        if let Some(percent) = self.percent_since_history(&current) {
            return Some(percent);
        }
        self.previous = None;
        self.latest = Some(current);
        wait(CPU_BASELINE_WINDOW);
        self.observe(read())
    }

    /// Adopt `candidate` when its latest reading is not in the future relative
    /// to `now` and either `self` has no reading, `self`'s reading is in the
    /// future, or `candidate` is strictly newer.
    fn adopt_newer_at(&mut self, candidate: Self, now: chrono::DateTime<chrono::Utc>) {
        if candidate.latest.as_ref().is_some_and(|new| {
            new.sampled_at <= now
                && self
                    .latest
                    .as_ref()
                    .is_none_or(|old| old.sampled_at > now || new.sampled_at > old.sampled_at)
        }) {
            *self = candidate;
        }
    }

    fn observe(&mut self, current: Option<CpuTickSample>) -> Option<f64> {
        let Some(current) = current else {
            *self = Self::default();
            return None;
        };
        self.percent_since_history(&current).or_else(|| {
            if self.latest.as_ref().is_none_or(|last| {
                current.ticks != last.ticks || !fresh_tick_window(&current, last)
            }) {
                self.previous = None;
                self.latest = Some(current);
            }
            None
        })
    }

    /// Re-use a fresh advancing baseline. A repeated kernel reading can
    /// use the older end of its last real window while that end is fresh.
    fn percent_since_history(&mut self, current: &CpuTickSample) -> Option<f64> {
        let old = self
            .latest
            .iter()
            .chain(self.previous.iter())
            .find(|old| current.ticks != old.ticks && fresh_tick_window(current, old))?
            .clone();
        let delta = std::array::from_fn::<_, 4, _>(|i| {
            u64::from(current.ticks[i].wrapping_sub(old.ticks[i]))
        });
        let total: u64 = delta.iter().sum();
        // Preserve the timestamp of a repeated kernel observation; stamping it
        // anew on every process read would make a stale baseline live forever.
        if self
            .latest
            .as_ref()
            .is_none_or(|latest| latest.ticks != current.ticks)
        {
            self.previous = Some(old);
            self.latest = Some(current.clone());
        }
        // Mach's CPU_STATE_IDLE is the third counter in host_cpu_load_info.
        (total > 0).then(|| 100.0 * (total - delta[2]) as f64 / total as f64)
    }
}

/// Linux tick baseline, shared by short-lived admission and readiness processes.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ProcCpuTickSample {
    sampled_at: chrono::DateTime<chrono::Utc>,
    reading: super::HostUsageReading,
}

#[cfg(any(target_os = "macos", test))]
fn fresh_tick_window(current: &CpuTickSample, old: &CpuTickSample) -> bool {
    current
        .sampled_at
        .signed_duration_since(old.sampled_at)
        .to_std()
        .is_ok_and(|age| age <= super::RESOURCE_MAX_AGE)
}

#[cfg(target_os = "macos")]
fn read_mach_ticks(host: libc::mach_port_t) -> Option<CpuTickSample> {
    host_cpu_ticks(host).map(|ticks| CpuTickSample {
        sampled_at: chrono::Utc::now(),
        ticks,
    })
}

/// Share of the last minute in which every runnable task was stalled on disk
/// I/O (`/proc/pressure/io`, `full avg60`). Absent where the host has no
/// pressure stall information, which admission treats as not gated.
#[cfg(target_os = "linux")]
fn io_full_avg60(proc_root: &Path) -> Option<f64> {
    let data = super::usage::read_proc(&proc_root.join("pressure/io"), 4096)?;
    parse_io_full_avg60(&data)
}

#[cfg(not(target_os = "linux"))]
fn io_full_avg60(_proc_root: &Path) -> Option<f64> {
    None
}

/// `full avg10=0.00 avg60=1.23 avg300=0.00 total=123` inside PSI text.
#[cfg(target_os = "linux")]
fn parse_io_full_avg60(data: &str) -> Option<f64> {
    let line = data.lines().find(|line| line.starts_with("full "))?;
    line.split_whitespace()
        .find_map(|field| field.strip_prefix("avg60="))?
        .parse()
        .ok()
}

/// Used percent of the filesystem containing the already-resolved `existing`.
/// The worktrees directory may not exist yet; callers resolve its nearest
/// existing ancestor first, without creating anything. Permission/I/O
/// failures are unknown rather than being disguised by a fallback.
fn disk_percent_at(existing: &Path) -> Option<f64> {
    let stat = fs2::statvfs(existing).ok()?;
    let total = stat.total_space();
    (total > 0).then(|| 100.0 * total.saturating_sub(stat.available_space()) as f64 / total as f64)
}

/// Canonical form of the nearest existing ancestor of `path`. Resolving before
/// the filesystem is probed settles `..` and symlinks first, so the probe only
/// ever touches a resolved absolute path. A relative input is refused rather
/// than resolved against the process's working directory.
fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut candidate = path;
    loop {
        match candidate.canonicalize() {
            Ok(resolved) => return Some(resolved),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                candidate = candidate.parent()?;
            }
            Err(_) => return None,
        }
    }
}

/// Borrow one Mach host send right for the duration of a sample.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
pub(super) fn with_mach_host<T>(sample: impl FnOnce(libc::mach_port_t) -> T) -> T {
    // libc omits this libSystem symbol; the signature is mach/mach_port.h's.
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }
    struct HostPort(libc::mach_port_t);
    impl Drop for HostPort {
        fn drop(&mut self) {
            // SAFETY: release the send right acquired by mach_host_self.
            unsafe {
                mach_port_deallocate(libc::mach_task_self(), self.0);
            }
        }
    }
    // SAFETY: mach_host_self returns a send right owned by this call.
    let host = HostPort(unsafe { libc::mach_host_self() });
    sample(host.0)
}

/// Used and total physical memory bytes, shared by throttle and utilization.
/// Free includes speculative pages; inactive is treated as reclaimable.
/// Purgeable overlaps active/inactive and is not subtracted again.
///
/// `host_statistics64` sets the count to the `vm_statistics64` revision it
/// filled. That can be shorter than userspace `HOST_VM_INFO64_COUNT`: macOS
/// 26.6 fills 62 integers of the header's 104. `free_count` and
/// `inactive_count` are in every revision, so a successful count that covers
/// `inactive_count` and fits this buffer is a real reading. A failed call
/// stays unknown.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
pub(super) fn host_memory_bytes(host: libc::mach_port_t) -> Option<(u64, u64)> {
    use std::mem::{MaybeUninit, size_of};
    let mut vm = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut vm_count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the buffer/count follow the vm_statistics64 ABI. The kernel
    // writes at most `vm_count` integers and reports how many it filled.
    let vm_result = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            vm.as_mut_ptr().cast(),
            &mut vm_count,
        )
    };
    let mut total: u64 = 0;
    let mut length = size_of::<u64>();
    // SAFETY: NUL-terminated name, correctly sized output, no new value.
    let total_result = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut total as *mut u64).cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    // SAFETY: sysconf with this constant has no pointer arguments.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    // Integer length of the prefix through `inactive_count`.
    let inactive_count_ints = (std::mem::offset_of!(libc::vm_statistics64, inactive_count)
        / size_of::<libc::integer_t>()
        + 1) as libc::mach_msg_type_number_t;
    if vm_result != libc::KERN_SUCCESS
        || vm_count < inactive_count_ints
        || vm_count > libc::HOST_VM_INFO64_COUNT
        || total_result != 0
        || length != size_of::<u64>()
        || total == 0
        || page_size <= 0
    {
        return None;
    }
    // SAFETY: the buffer was zeroed, the call succeeded, and `vm_count` covers
    // `inactive_count` without exceeding the buffer. Later revision fields stay
    // zero and this function does not read them.
    let vm = unsafe { vm.assume_init() };
    let available = (u64::from(vm.free_count) + u64::from(vm.inactive_count))
        .saturating_mul(page_size as u64)
        .min(total);
    Some((total - available, total))
}

/// Aggregate host CPU tick counters, or `None` when the kernel call fails.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
pub(super) fn host_cpu_ticks(host: libc::mach_port_t) -> Option<[u32; 4]> {
    use std::mem::MaybeUninit;
    let mut cpu = MaybeUninit::<libc::host_cpu_load_info>::zeroed();
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: the buffer and count follow the host_cpu_load_info ABI.
    let result = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            cpu.as_mut_ptr().cast(),
            &mut count,
        )
    };
    (result == libc::KERN_SUCCESS && count == libc::HOST_CPU_LOAD_INFO_COUNT)
        // SAFETY: host_statistics initialized the full CPU buffer on success.
        .then(|| unsafe { cpu.assume_init() }.cpu_ticks)
}
