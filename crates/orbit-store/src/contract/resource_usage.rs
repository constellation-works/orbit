//! Per-minute CPU and memory history for auto-concurrency profiles: each
//! delivery run's worker, and the host as a whole. Beside it, each
//! admission pass's forecast, to check against the host's measured minutes.
//!
//! CPU is in cores (CPU time over wall time) and memory in non-reclaimable
//! bytes on both sides, so the host's load minus the sum of its runs is the
//! load that is not from tasks.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// CPU accounting from the Linux cgroup microsecond counter.
pub const CPU_ACCOUNTING_LINUX: &str = "linux-cgroup-v1";

/// CPU accounting from macOS Mach ticks converted with the host timebase,
/// counting each process's own CPU and the CPU of descendants it reaped,
/// plus orphans that stayed in a session the worker's tree leads.
pub const CPU_ACCOUNTING_MACOS: &str = "macos-mach-ns-v3";

/// Superseded macOS accounting that followed only parent links, so an orphan
/// stopped counting once launchd adopted it. Its deliveries stay eligible for
/// profiles: the tree-shaped work it did count is counted the same way.
pub const CPU_ACCOUNTING_MACOS_TREE_ONLY: &str = "macos-mach-ns-v2";

/// Superseded macOS accounting that counted only the CPU of processes alive
/// at a sample. Reaped short-lived descendants were missed, so profiles
/// exclude deliveries carrying it.
pub const CPU_ACCOUNTING_MACOS_OWN_ONLY: &str = "macos-mach-ns-v1";

/// How long an observation of a run stands without being repeated: the
/// worker's own reading of its stall, and the owner's copy of a follower's
/// report. Three missed reports ([`LEAF_REPORT_INTERVAL_MINUTES`]); past it
/// the run's condition is unknown, so nothing is claimed about it.
pub const RUN_OBSERVATION_TTL_MINUTES: i64 = 15;

/// How often a follower repeats a report of one live leaf to its owner.
pub const LEAF_REPORT_INTERVAL_MINUTES: i64 = 5;

/// One minute of one run's worker.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResourceMinute {
    pub workspace_id: String,
    pub run_id: String,
    /// Minutes since the worker started sampling. A run's first recorded
    /// sample may be above zero when earlier reads failed.
    pub minute_index: u32,
    /// When that minute began.
    pub minute_started_at: DateTime<Utc>,
    pub task_id: String,
    /// `auto-task:<template>`, `no-diff` or `change`, captured once per
    /// delivery.
    pub work_class: String,
    pub complexity: Option<String>,
    /// A resumed, replayed or retried delivery, whose clock restarted part
    /// way through. Profiles exclude these.
    pub resumed: bool,
    /// When the drain admitted the delivery, so the runs of one delivery can
    /// be aligned on one clock.
    pub delivery_admitted_at: Option<DateTime<Utc>>,
    /// Mean cores used over the minute.
    pub cpu_cores: f64,
    /// Counter provenance. `None` preserves an older writer's raw evidence;
    /// legacy minutes are eligible for profiles only on Linux.
    pub cpu_accounting: Option<String>,
    /// Maximum non-reclaimable bytes seen in the minute. Linux reads
    /// `memory.current - file + shmem`. macOS sums each process's
    /// `ri_phys_footprint`.
    pub memory_bytes: u64,
    pub samples: u32,
    /// The crew model the run executed with; `None` when the run named none
    /// or an older writer recorded the minute.
    pub crew_model: Option<String>,
    /// The Orbit version of the worker that sampled the minute; `None` from
    /// an older writer.
    pub orbit_version: Option<String>,
}

/// A delivery worker's lifetime, from when it started until it finished.
///
/// `finished_at` is absent while the run is still live. A run that never
/// started is not an interval: only a started worker can sample the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryRunInterval {
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// One wall-clock minute of the host.
#[derive(Debug, Clone, PartialEq)]
pub struct HostResourceMinute {
    /// The minute's start, on a whole UTC minute.
    pub minute_at: DateTime<Utc>,
    /// Mean busy cores over the minute, from `/proc/stat` tick deltas.
    pub cpu_cores: f64,
    pub cpu_count: u32,
    /// Maximum of `MemTotal - MemAvailable` seen in the minute.
    pub memory_bytes: u64,
    pub memory_total_bytes: u64,
    pub samples: u32,
    /// The run whose worker offered the row that won.
    pub recorded_by_run_id: Option<String>,
}

/// One minute of a delivery run's load, as [`RunResourceMinute`] stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceMinuteLoad {
    pub minute_started_at: DateTime<Utc>,
    /// Readings covering this minute, at the worker's sampling interval.
    pub samples: u32,
    pub cpu_cores: f64,
    /// Counter provenance, unchanged from the stored raw minute.
    pub cpu_accounting: Option<String>,
    pub memory_bytes: u64,
}

/// One sampled run of a delivery, with its lifecycle from `job_runs`, for
/// building profiles.
#[derive(Debug, Clone, PartialEq)]
pub struct DeliveryRunResources {
    pub workspace_id: String,
    pub run_id: String,
    /// `None` when the run's `job_runs` row is gone.
    pub job_id: Option<String>,
    pub task_id: String,
    pub work_class: String,
    pub complexity: Option<String>,
    /// Any of the run's minutes was marked resumed.
    pub resumed: bool,
    /// The delivery's admission time, shared by every run of one delivery.
    pub delivery_admitted_at: DateTime<Utc>,
    /// When the run finished; `None` while it is live or its row is gone.
    pub finished_at: Option<DateTime<Utc>>,
    /// The crew model and Orbit version of its newest minute that recorded
    /// them. A minute without a crew model reads the one its `job_runs` row
    /// names, as the worker may resolve its crew after sampling began.
    pub crew_model: Option<String>,
    pub orbit_version: Option<String>,
    /// The run's minutes, oldest first.
    pub minutes: Vec<ResourceMinuteLoad>,
}

/// What a store last read of every retained sampled run: the runs, as
/// `ResourceUsageRepository::delivery_runs` since the epoch returns them, and
/// each sampled run's shape when they were read, so a later
/// `ResourceUsageRepository::reload_delivery_runs` re-reads only the runs whose
/// shape moved. When more than half of the current runs moved, which includes a
/// first load with no previous shapes, the reload reads every run in one
/// ordered scan instead.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeliveryRunsLoad {
    /// Ordered by workspace, then run id.
    pub runs: Vec<DeliveryRunResources>,
    /// Every run with a minute row, in the same order. Empty when the store
    /// keeps no shapes, so the next reload reads every run again.
    pub shapes: Vec<DeliveryRunShape>,
}

/// A sampled run's minute-row count and `job_runs` lifecycle. A worker
/// writes each minute index once, past any an earlier worker of the run
/// wrote, and retention only deletes, so while a run's shape holds, so do the
/// minutes and lifecycle a load read for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryRunShape {
    pub workspace_id: String,
    pub run_id: String,
    /// Every minute row of the run, whatever its admission time.
    pub minute_rows: u64,
    pub last_minute_index: i64,
    /// `None` when the run's `job_runs` row is gone.
    pub job_id: Option<String>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The `job_runs` crew model, which a minute without one reads.
    pub crew_model: Option<String>,
}

/// A cheap probe of the sampled runs that have finished: it changes whenever
/// one more finishes, or retention prunes one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryRunsFreshness {
    pub newest_finished_at: Option<DateTime<Utc>>,
    pub finished_runs: u64,
}

/// One minute of an admission pass's forecast, minutes after the pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdmissionForecastPoint {
    pub offset_minutes: u32,
    pub cpu_cores: f64,
    pub memory_bytes: u64,
    /// What `memory_bytes` was computed from, so another formula can be
    /// replayed over it. Absent on historical rows and from older writers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_terms: Option<ForecastMemoryTerms>,
}

/// The memory terms of one forecast minute, each in bytes unless named. A
/// profiled delivery `i` alive with chance `s_i` has p90 `p_i`, mean `μ_i`
/// and standard deviation `σ_i`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ForecastMemoryTerms {
    /// Memory counted as is: baseline and deliveries held at current use.
    pub flat: f64,
    /// `Σ μ_i·s_i`.
    pub mean_sum: f64,
    /// `Σ s_i·σ_i² + s_i·(1 − s_i)·μ_i²`, in bytes².
    pub variance_sum: f64,
    /// `Σ p_i·s_i`.
    pub p90_sum: f64,
    /// `max p_i·s_i`.
    pub p90_max: f64,
}

/// One drain admission pass's forecast and decisions.
#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionForecastRecord {
    pub workspace_id: String,
    /// The drain's run id.
    pub run_id: String,
    pub forecast_at: DateTime<Utc>,
    /// `shadow` or `enforce`.
    pub mode: String,
    /// The host's size when the forecast was built; `None` when it could not
    /// be read.
    pub cpu_count: Option<u32>,
    pub memory_total_bytes: Option<u64>,
    /// Baseline actually counted by this forecast (zero if unreadable).
    /// Absent on historical rows.
    pub baseline_cpu_cores: Option<f64>,
    pub baseline_memory_bytes: Option<u64>,
    /// Deliveries priced by the forecast, including reservations and this
    /// pass's admissions. Absent on historical rows; empty is a known idle set.
    pub covered_deliveries: Option<Vec<ForecastDelivery>>,
    /// The host's forecast load at each recorded offset, counting what the
    /// pass admitted.
    pub points: Vec<AdmissionForecastPoint>,
    /// The tasks the pass admitted.
    pub admitted: Vec<String>,
    /// The tasks gap fit admitted: under `shadow`, what `enforce` would have.
    pub fit_admitted: Vec<String>,
    /// The tasks gap fit kept out.
    pub fit_skipped: Vec<String>,
    /// A pull request's decision; absent for local admission passes.
    pub pull: Option<PullForecastDecision>,
}

/// A delivery included in a forecast, scoped to its workspace and admission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastDelivery {
    pub workspace_id: String,
    pub task_id: String,
    /// Admission time for a running delivery, or reservation time when its
    /// runs do not yet exist. The latter resolves to the first measured
    /// admission at or after this timestamp, never a subsequent re-admission.
    pub admitted_at: DateTime<Utc>,
    /// Live runs already known at forecast time. Empty for a reservation.
    pub run_ids: Vec<String>,
}

/// The request decision made against a follower's forecast, including
/// requests that returned no claim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullForecastDecision {
    /// Whether the follower sent the request to the owner.
    pub sent: bool,
    /// Whether enforce would hold the request because no kind of work fits.
    pub forecast_no_headroom: bool,
}

/// What resource history retention keeps whatever its age, so a break in
/// deliveries never empties the history profiles and the accuracy report
/// read. Rows past the age cutoff go only when they are outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceHistoryKeep {
    /// The newest deliveries, by admission, of each workspace, work class
    /// and complexity whose run minutes stay, plus the newest eligible
    /// completed deliveries by finish time of each profile key, and of each
    /// profile key and crew model.
    pub deliveries_per_key: usize,
    /// The newest admission forecasts that stay, with the host minutes from
    /// the oldest of them on.
    pub forecasts: usize,
}

/// The resource history tables retention prunes on their age window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceMinutesTable {
    /// `run_resource_minutes`, keyed by `minute_started_at`.
    Run,
    /// `host_resource_minutes`, keyed by `minute_at`.
    Host,
    /// `admission_forecasts`, keyed by `forecast_at`.
    AdmissionForecast,
}

impl ResourceMinutesTable {
    /// The SQLite table this names.
    pub const fn table_name(self) -> &'static str {
        match self {
            Self::Run => "run_resource_minutes",
            Self::Host => "host_resource_minutes",
            Self::AdmissionForecast => "admission_forecasts",
        }
    }
}

/// Latest own resource usage of a process, bound to its kernel identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerProcessResources {
    pub pid: u32,
    pub starttime: u64,
    pub command: String,
    pub memory_bytes: u64,
    /// Own CPU time over monotonic wall time, in cores; absent at baseline.
    pub cpu_cores: Option<f64>,
}

/// Bounded snapshot captured before a watchdog signals a worker's tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerResourceLimitEvidence {
    pub workspace_id: String,
    pub run_id: String,
    pub observed_at: DateTime<Utc>,
    pub memory_bytes: u64,
    pub process_count: usize,
    pub memory_max_bytes: Option<u64>,
    pub tasks_max: u32,
    /// The eight largest physical footprints, descending; no argv or env.
    pub top_processes: Vec<WorkerProcessResources>,
}

/// A run's stall on its own memory limit, as its worker last recorded it, and
/// what its follower has told the claim's owner about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunMemoryPressure {
    /// When the sustained stall began; absent while the run is not stalled.
    pub stalled_since: Option<DateTime<Utc>>,
    /// When the worker last confirmed the stall.
    pub observed_at: Option<DateTime<Utc>>,
    /// When the follower last tried to report the run to the claim's owner.
    pub report_attempted_at: Option<DateTime<Utc>>,
    /// Whether the last report the owner accepted named a stall.
    pub reported_stall: bool,
}

impl RunMemoryPressure {
    /// The stall in force at `now`: recorded, and confirmed recently enough
    /// that a worker which died without clearing it no longer counts.
    #[must_use]
    pub fn stalled_at(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let observed_at = self.observed_at?;
        (now - observed_at < chrono::TimeDelta::minutes(RUN_OBSERVATION_TTL_MINUTES))
            .then_some(self.stalled_since)
            .flatten()
    }
}
