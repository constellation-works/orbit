//! Shared sampling, bounded pressure history and admission reporting.

use chrono::Utc;
use orbit_common::fs::io::{
    FileLockOptions, atomic_write_text_volatile, open_read_only_no_follow,
    with_exclusive_file_lock_options,
};
use orbit_config::ResourceThrottleSettings;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use super::{
    HostCpuTickHistory, HostResourceProbe, HostResourceStatus, RESOURCE_TICK_INTERVAL,
    ResourceAdmission, ResourcePressureEvaluator,
};

/// Background sampling stops once admission has not been consulted this long.
pub(super) const RESOURCE_TICK_IDLE: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct SamplingState {
    pub(super) demand: Option<Instant>,
    pub(super) sampling: bool,
    pub(super) paths: Vec<PathBuf>,
}

impl SamplingState {
    pub(super) fn retire_if_idle(&mut self, now: Instant) -> bool {
        if self
            .demand
            .is_none_or(|at| now.duration_since(at) > RESOURCE_TICK_IDLE)
        {
            self.sampling = false;
            true
        } else {
            false
        }
    }
}

/// Shared probe and evaluator for one runtime or serving host.
pub struct HostResourceMonitor {
    probe: Arc<dyn HostResourceProbe>,
    settings: ResourceThrottleSettings,
    evaluator: Mutex<ResourcePressureEvaluator>,
    history_path: Option<PathBuf>,
    /// Whether admission checks keep the evaluator fed between drain passes.
    /// Off for injected probes, whose fixtures drive every sample themselves.
    background: bool,
    /// Demand and sampler ownership change together, including spawn failures.
    pub(super) sampling: Mutex<SamplingState>,
    /// The last reported admission, so each transition is logged once.
    reported: Mutex<ResourceAdmission>,
    /// The sample (identity and path set) last synced through the shared
    /// history file. A later snapshot presenting that same cached sample
    /// evaluates locally instead of repeating the lock/read/write cycle;
    /// only a distinct sample can change the shared hysteresis.
    shared_synced: Mutex<Option<(chrono::DateTime<Utc>, Vec<PathBuf>)>>,
}

impl HostResourceMonitor {
    pub fn new(probe: Arc<dyn HostResourceProbe>, settings: ResourceThrottleSettings) -> Self {
        Self {
            probe,
            settings,
            evaluator: Mutex::new(ResourcePressureEvaluator::default()),
            history_path: None,
            background: false,
            sampling: Mutex::new(SamplingState::default()),
            reported: Mutex::new(ResourceAdmission::default()),
            shared_synced: Mutex::new(None),
        }
    }

    /// Share bounded, freshness-checked hysteresis across processes on this host.
    pub fn with_shared_history(mut self, global_root: &std::path::Path) -> Self {
        self.history_path = Some(global_root.join("cache/host-resource-pressure.json"));
        self
    }

    /// The admission verdict for `paths` [ORB-13901]. Disabled settings return
    /// an empty verdict without sampling. Throttle and unknown-telemetry
    /// transitions are logged once each.
    pub fn admission(self: &Arc<Self>, paths: &[PathBuf]) -> ResourceAdmission {
        if !self.settings.enabled {
            return ResourceAdmission::default();
        }
        self.keep_sampling(paths);
        let admission = ResourceAdmission::from_status(&self.snapshot(paths));
        self.report_transition(&admission);
        admission
    }

    pub fn snapshot(&self, paths: &[PathBuf]) -> HostResourceStatus {
        self.probe.prepare(&|| {
            self.history_path
                .as_deref()
                .filter(|_| self.settings.enabled)
                .and_then(|path| read_history(path).ok())
                .map(|history| history.cpu_ticks)
                .unwrap_or_default()
        });
        // Serialize sampling and evaluation together: a delayed reader cannot apply an
        // older sample after a newer sample and reset its hysteresis.
        let mut evaluator = self
            .evaluator
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.settings.enabled
            && let Some(path) = &self.history_path
        {
            // A snapshot presenting the sample already synced through the
            // shared file (the probe's cache TTL makes this the common poll
            // between renewals) evaluates locally: repeating the file lock,
            // history read and atomic write per poll is what lets a slow or
            // contended host filesystem tax every dashboard read. Age and
            // stale are still recomputed from `sampled_at` by `evaluate`.
            if let Some(cached_at) = self.probe.cached_sample_at(paths) {
                let already_synced = self
                    .shared_synced
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|(at, synced_paths)| *at == cached_at && synced_paths == paths);
                if already_synced {
                    let sample = self.probe.sample(paths);
                    if sample.sampled_at == cached_at {
                        return evaluator.evaluate(sample, &self.settings, Utc::now());
                    }
                }
            }
            // Serialize read/sample/evaluate/write across processes too. The bounded
            // lock prevents resource telemetry from stalling a dispatch indefinitely.
            let result = with_exclusive_file_lock_options(
                path,
                "host resource pressure",
                FileLockOptions {
                    timeout: Duration::from_millis(100),
                    warn_after: Duration::from_millis(100),
                    ..FileLockOptions::default()
                },
                || -> io::Result<HostResourceStatus> {
                    let mut cpu_ticks = HostCpuTickHistory::default();
                    match read_history(path) {
                        Ok(history) => {
                            *evaluator = history.evaluator;
                            cpu_ticks = history.cpu_ticks;
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => {
                            tracing::debug!(%error, "shared resource history unavailable");
                        }
                    }
                    let status = evaluator.evaluate(
                        self.probe.sample_with_cpu_history(paths, &mut cpu_ticks),
                        &self.settings,
                        Utc::now(),
                    );
                    let history = PressureHistory {
                        schema_version: 1,
                        evaluator: &evaluator,
                        cpu_ticks,
                    };
                    let encoded = serde_json::to_string(&history).map_err(io::Error::other)?;
                    if let Err(error) = atomic_write_text_volatile(path, &encoded) {
                        tracing::debug!(%error, "shared resource history could not be saved");
                    }
                    Ok(status)
                },
            );
            match result {
                Ok(status) => {
                    *self
                        .shared_synced
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) =
                        Some((status.sampled_at, paths.to_vec()));
                    return status;
                }
                Err(error) => {
                    tracing::debug!(%error, "using local resource history");
                }
            }
        }
        evaluator.evaluate(self.probe.sample(paths), &self.settings, Utc::now())
    }

    fn report_transition(&self, admission: &ResourceAdmission) {
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        match (&reported.throttle, &admission.throttle) {
            (None, Some(throttle)) => tracing::warn!(
                target: "orbit.core.host_resource",
                "admissions throttled: {}",
                throttle.describe()
            ),
            (Some(_), None) => tracing::info!(
                target: "orbit.core.host_resource",
                "admissions resumed: host resources are back below their resume marks"
            ),
            _ => {}
        }
        if reported.unknown.is_empty() && !admission.unknown.is_empty() {
            tracing::warn!(
                target: "orbit.core.host_resource",
                "resource telemetry unknown ({}); admission fails open",
                admission.unknown.join(", ")
            );
        } else if !reported.unknown.is_empty() && admission.unknown.is_empty() {
            tracing::info!(
                target: "orbit.core.host_resource",
                "resource telemetry available again"
            );
        }
        *reported = admission.clone();
    }

    fn keep_sampling(self: &Arc<Self>, paths: &[PathBuf]) {
        if !self.background {
            return;
        }
        let mut sampling = self.sampling.lock().unwrap_or_else(PoisonError::into_inner);
        sampling.demand = Some(Instant::now());
        if sampling.paths != paths {
            sampling.paths = paths.to_vec();
        }
        if sampling.sampling {
            return;
        }
        sampling.sampling = true;
        let monitor: Weak<Self> = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("orbit-host-resource".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(RESOURCE_TICK_INTERVAL);
                    let Some(monitor) = monitor.upgrade() else {
                        return;
                    };
                    let paths = {
                        let mut sampling = monitor
                            .sampling
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if sampling.retire_if_idle(Instant::now()) {
                            return;
                        }
                        sampling.paths.clone()
                    };
                    monitor.snapshot(&paths);
                }
            });
        if let Err(error) = spawned {
            sampling.sampling = false;
            tracing::warn!(
                target: "orbit.core.host_resource",
                %error,
                "background resource sampling unavailable; pressure is evaluated per admission pass"
            );
        }
    }

    /// Keep sampling in the background while admission is being consulted.
    #[must_use]
    pub fn sampled_in_background(mut self) -> Self {
        self.background = true;
        self
    }
}

#[derive(Serialize)]
struct PressureHistory<'a> {
    schema_version: u8,
    evaluator: &'a ResourcePressureEvaluator,
    cpu_ticks: HostCpuTickHistory,
}

#[derive(Deserialize)]
struct StoredPressureHistory {
    schema_version: u8,
    evaluator: ResourcePressureEvaluator,
    #[serde(default)]
    cpu_ticks: HostCpuTickHistory,
}

fn read_history(path: &std::path::Path) -> io::Result<StoredPressureHistory> {
    let file = open_read_only_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("resource history is not a regular file"));
    }
    let mut encoded = String::new();
    file.take(64 * 1024 + 1).read_to_string(&mut encoded)?;
    if encoded.len() > 64 * 1024 {
        return Err(io::Error::other("resource history exceeds size limit"));
    }
    let history: StoredPressureHistory =
        serde_json::from_str(&encoded).map_err(io::Error::other)?;
    if history.schema_version != 1 {
        return Err(io::Error::other("unsupported resource history version"));
    }
    Ok(history)
}
