//! Follower capability observations for owner readiness, never admission authority.

use chrono::{DateTime, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{
    EXECUTOR_CENSUS_LIVENESS_SECONDS, ExecutorCensusEntry, browser_kit_unavailable,
    labels_unavailable_with_tag_requirements, os_unavailable,
};
use orbit_types::identity::AcknowledgedHost;
use orbit_types::task::{ExecutorOsLimit, TagLabelRequirements, Task};
use serde::Serialize;
use std::collections::BTreeMap;

use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::stored::locks::lock_context_files_for_task;
use crate::unit::admission::{AdmissionConflict, AdmissionHolders};

/// Read once per readiness response. Historical claims and host reachability
/// cannot establish the capability of a currently pulling drain.
pub(super) struct FollowerEvidence {
    pub(super) rows: Result<Vec<(ExecutorCensusEntry, FollowerReportState)>, OrbitError>,
    limits: Result<BTreeMap<String, ExecutorOsLimit>, OrbitError>,
    /// The owner's tag policy, so a follower's labels are judged as pull
    /// admission judges them.
    tag_label_requirements: TagLabelRequirements,
}

impl FollowerEvidence {
    pub(super) fn read(runtime: &Host) -> Self {
        let now = Utc::now();
        Self {
            rows: runtime
                .stored()
                .stores()
                .tasks()
                .recorded_executor_census()
                .map(|rows| {
                    rows.into_iter()
                        .filter(|row| {
                            Some(row.machine_id.as_str())
                                != runtime.stored().automation_machine_identity()
                        })
                        .map(|row| {
                            let state = follower_report_state(runtime.stored(), &row, now);
                            (row, state)
                        })
                        .collect()
                }),
            limits: runtime.executor_host_os_limits(),
            tag_label_requirements: runtime.base().tag_label_requirements().clone(),
        }
    }

    pub(super) fn task_follower_evidence(&self, task: &Task) -> FollowerExecutorEvidence {
        let (rows, limits) = match (&self.rows, &self.limits) {
            (Ok(rows), Ok(limits)) => (rows, limits),
            _ => {
                return FollowerExecutorEvidence {
                    status: FollowerEvidenceStatus::Unavailable,
                    executors: Vec::new(),
                    detail: "Follower executor evidence unavailable: capability declarations or executor OS limits could not be read. This host's OS refusal is local; follower admission is unknown.".to_string(),
                };
            }
        };
        let executors = rows
            .iter()
            .map(|(row, state)| {
                let refusal = capability_refusal(row, task, limits, &self.tag_label_requirements);
                FollowerExecutorObservation {
                    machine_id: row.machine_id.clone(),
                    run_id: row.run_id.clone(),
                    seen_at: row.seen_at,
                    state: *state,
                    compatible: refusal.is_none(),
                    refusal,
                }
            })
            .collect::<Vec<_>>();
        let compatible = executors
            .iter()
            .filter(|row| row.compatible && row.state == FollowerReportState::Recent)
            .map(|row| {
                format!(
                    "{} (run {}, last reported {})",
                    row.machine_id,
                    row.run_id,
                    // Match Chrono's serde spelling, including `Z` and
                    // automatic fractional-second precision.
                    row.seen_at.to_rfc3339_opts(SecondsFormat::AutoSi, true)
                )
            })
            .collect::<Vec<_>>();
        let (status, detail) = if compatible.is_empty() {
            let observations = executors
                .iter()
                .map(|row| {
                    format!(
                        "{} (run {}): {}{}",
                        row.machine_id,
                        row.run_id,
                        row.state.as_str(),
                        row.refusal
                            .as_deref()
                            .map(|reason| format!(", {reason}"))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>();
            (
                FollowerEvidenceStatus::NoCompatibleRecent,
                format!(
                    "No recent compatible executor declaration is available{}. Follower admission is unknown; registration and past claims do not prove a running eligible drain.",
                    if observations.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", observations.join("; "))
                    }
                ),
            )
        } else {
            (
                FollowerEvidenceStatus::CompatibleRecent,
                format!(
                    "Compatible executor declaration(s): {}. Reports expire after {} seconds without another pull. A recent report is not a live heartbeat; follower capacity and admission remain unverified.",
                    compatible.join("; "),
                    EXECUTOR_CENSUS_LIVENESS_SECONDS
                ),
            )
        };
        FollowerExecutorEvidence {
            status,
            executors,
            detail,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum FollowerReportState {
    Stopped,
    Unavailable,
    Stale,
    Recent,
}

impl FollowerReportState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Unavailable => "unavailable",
            Self::Stale => "stale",
            Self::Recent => "recent",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FollowerEvidenceStatus {
    Unavailable,
    NoCompatibleRecent,
    CompatibleRecent,
}

#[derive(Serialize)]
struct FollowerExecutorObservation {
    machine_id: String,
    run_id: String,
    seen_at: DateTime<Utc>,
    state: FollowerReportState,
    compatible: bool,
    refusal: Option<String>,
}

#[derive(Serialize)]
pub(super) struct FollowerExecutorEvidence {
    pub(super) status: FollowerEvidenceStatus,
    executors: Vec<FollowerExecutorObservation>,
    detail: String,
}

/// The observer's offline acknowledgements, independent of pull admission.
pub(super) fn acknowledged_hosts(runtime: &Base) -> Vec<AcknowledgedHost> {
    match orbit_registry::hosts::load_host_registry(&runtime.global_root()) {
        Ok(registry) => {
            let now = Utc::now();
            registry
                .hosts()
                .entries()
                .iter()
                .filter_map(|host| host.acknowledged_offline(now))
                .collect()
        }
        Err(error) => {
            tracing::warn!("readiness cannot read host acknowledgements: {error}");
            Vec::new()
        }
    }
}

fn follower_report_state(
    runtime: &Stored,
    row: &ExecutorCensusEntry,
    now: DateTime<Utc>,
) -> FollowerReportState {
    // Run IDs alone are not a cross-machine identity: only matching location
    // evidence can establish that a locally visible run is this follower's.
    match runtime.stores().jobs().get_job_run(&row.run_id) {
        Ok(Some(run))
            if run.state.is_terminal()
                && run
                    .executed_on
                    .as_ref()
                    .is_some_and(|location| location.machine_id == row.machine_id) =>
        {
            FollowerReportState::Stopped
        }
        Err(_) => FollowerReportState::Unavailable,
        _ if !row.fresh(now) || row.seen_at > now => FollowerReportState::Stale,
        _ => FollowerReportState::Recent,
    }
}

fn capability_refusal(
    row: &ExecutorCensusEntry,
    task: &Task,
    limits: &BTreeMap<String, ExecutorOsLimit>,
    tag_label_requirements: &TagLabelRequirements,
) -> Option<String> {
    let capability = &row.capability;
    os_unavailable(capability.os, task, limits)
        .or_else(|| browser_kit_unavailable(capability.browser_kit, task))
        .or_else(|| {
            labels_unavailable_with_tag_requirements(
                capability.os,
                &capability.labels,
                task,
                tag_label_requirements,
            )
        })
        .or_else(|| {
            capability
                .crews
                .as_ref()
                .and_then(|crews| crews.unrunnable_reason(task.crew.as_deref()))
        })
}

/// Use the same normalized selectors and unlocked paths as local admission, with
/// no wave selection, capacity guess or mutation of the admission snapshot.
pub(super) fn follower_footprint_conflicts(
    runtime: &Base,
    task: &Task,
    holders: &AdmissionHolders,
) -> Vec<AdmissionConflict> {
    if orbit_types::task::is_no_diff_expected(&task.tags) {
        return Vec::new();
    }
    let mut conflicts = lock_context_files_for_task(
        task,
        &runtime.paths().repo_root,
        runtime.unlocked_context_paths(),
    )
    .iter()
    .flat_map(|selector| holders.footprint_conflicts_for_selector(selector))
    .filter(|conflict| conflict.blocking_task_id != task.id)
    .collect::<Vec<_>>();
    conflicts.sort();
    conflicts.dedup();
    conflicts
}
