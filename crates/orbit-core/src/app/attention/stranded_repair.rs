//! An OS-tagged CI repair task that no host of its OS is serving.
//!
//! `ci-failure-sweep` tags a repair `os:macos` when the red check ran on a
//! macOS runner, and admission then hands it only to a macOS drain. With no
//! such drain pulling, the task sits in `backlog` while the base stays red.
//! `ci_red` carries the task here so an operator or resident escalates it
//! instead of waiting on a Linux-only fleet.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_types::task::{HostOs, Task, TaskOsRequirement, TaskStatus};
use serde_json::{Value, json};

use crate::unit::crew_pool::CI_FAILURE_TAG;
use crate::unit::host_label::FleetLabelHost;

/// How long a backlog repair waits for a host of its OS before it counts as
/// stranded. A live matching drain claims it within a pull cycle; an hour
/// separates a busy drain from an absent one.
pub(super) const STRANDED_OS_WAIT: TimeDelta = TimeDelta::hours(1);

/// A backlog CI repair that no live host of its required OS can start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StrandedRepair {
    pub(super) task_id: String,
    /// Any one of these OSes would run the task.
    pub(super) required_os: Vec<HostOs>,
    /// Seconds since the task was filed.
    pub(super) age_seconds: u64,
    /// `a macos host (os:macos)`.
    pub(super) waits_for: String,
}

impl StrandedRepair {
    /// The `required_os` OS names, comma-joined: `macos` or `linux, macos`.
    pub(super) fn required_os_label(&self) -> String {
        self.required_os
            .iter()
            .map(|os| os.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(super) fn detail(&self) -> Value {
        json!({
            "task_id": self.task_id,
            "required_os": self.required_os,
            "age_seconds": self.age_seconds,
            "waits_for": self.waits_for,
        })
    }
}

/// Whether `task` has waited past [`STRANDED_OS_WAIT`] in `backlog` for an OS
/// that no live host in `hosts` runs. `None` for any other task: untagged,
/// not a CI repair, already claimed or closed, young enough to be claimed
/// soon, or served by a live host of a matching OS.
pub(super) fn stranded_repair(
    task: &Task,
    hosts: impl FnOnce() -> Vec<FleetLabelHost>,
    now: DateTime<Utc>,
) -> Option<StrandedRepair> {
    if task.status != TaskStatus::Backlog || !task.tags.iter().any(|tag| tag == CI_FAILURE_TAG) {
        return None;
    }
    let requirement = TaskOsRequirement::from_tags(&task.tags);
    if requirement.any_of.is_empty() || !requirement.invalid.is_empty() {
        return None;
    }
    let age = now.signed_duration_since(task.created_at);
    if age < STRANDED_OS_WAIT {
        return None;
    }
    if hosts()
        .iter()
        .any(|host| host.live && requirement.satisfied_by(host.os))
    {
        return None;
    }
    Some(StrandedRepair {
        task_id: task.id.to_string(),
        required_os: requirement.any_of.iter().copied().collect(),
        age_seconds: age.num_seconds().max(0) as u64,
        waits_for: requirement.describe_hosts(),
    })
}
