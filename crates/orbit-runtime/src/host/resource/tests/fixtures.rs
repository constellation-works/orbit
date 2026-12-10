//! Fixed-time samples for the retained shared-pressure history fixtures.

use chrono::{TimeZone, Utc};
use std::path::PathBuf;

use crate::host::resource::{DiskSample, HostResourceSample};

pub(super) fn sample(
    second: i64,
    cpu: Option<f64>,
    memory: Option<f64>,
    disk: Option<f64>,
) -> HostResourceSample {
    HostResourceSample {
        sampled_at: Utc.timestamp_opt(1_700_000_000 + second, 0).unwrap(),
        cpu_percent: cpu,
        cpu_utilization_percent: None,
        memory_percent: memory,
        io_full_percent: None,
        disks: vec![DiskSample {
            path: PathBuf::from("/workspace"),
            used_percent: disk,
        }],
    }
}
