//! The typed auto-drain readiness report and its JSON contract.
//!
//! Field order is the JSON key order. A field that may hold `null` stays in
//! the JSON; one skipped when empty is absent from it.

use chrono::{DateTime, Utc};
use orbit_store::contract::DrainIntentRecord;
use orbit_types::identity::AcknowledgedHost;
use orbit_types::task::HostOs;
use orbit_types::workflow::{
    DrainAdmissionForecast, DrainAdmissionsStop, DrainApprovalReport, DrainWorkerLimit, GapFitSkip,
    ResourceThrottle,
};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::hosts::FollowerExecutorEvidence;
use crate::app::run::{
    BuildBudgetWarning, DeliveryHold, DeliveryHoldReadError, LiveOutOfRunAutoFix,
    StandingDrainKeeperView, drain_intent_json,
};
use crate::app::task::{
    CrewUsagePressure, ProviderLimitReading, ProviderLimitWait, ProviderUsageStatus,
};
use crate::runtime::host_signal::ScheduledShutdown;
use crate::unit::admission::{
    BlockingClaim, LeafOccupancyReport, LightBudgetReport, SharedBaseRepairWait,
};
use crate::unit::distributed::ProviderAuthFailure;
use crate::unit::workspace_auto::drains::QueuedDrain;

/// What [`ReadinessReport::snapshot`] says about the read.
const SNAPSHOT_LIMITATIONS: &str = "Snapshot only: eligibility can change immediately and \
    does not guarantee a task will start. No stale-run reconciliation, reservation, task \
    mutation, or run submission was performed.";

/// Why the workspace's backlog tasks can or cannot start in auto-drain.
#[derive(Serialize)]
pub struct ReadinessReport {
    pub crew_pool_warnings: Vec<String>,
    pub(super) auto_concurrency: Value,
    pub(super) snapshot: ReadinessSnapshotNote,
    pub capacity: ReadinessCapacity,
    pub approvals: ReadinessApprovals,
    pub provider_limits: Vec<ProviderLimitReading>,
    pub provider_pressures: Vec<ProviderUsageStatus>,
    pub crew_pressures: Vec<CrewUsagePressure>,
    pub(super) provider_auth_failures: Vec<ProviderAuthFailure>,
    /// The full backlog for the default listing, or the tasks selected by ID.
    pub total: usize,
    pub tasks: Vec<ReadinessTask>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub out_of_run_auto_fix: Vec<ReadinessAutoFix>,
    /// Present only while no task pilot is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_pilot: Option<ReadinessTaskPilotOff>,
    /// Absent when the runs cannot be read, and on a fleet row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) live_agents: Option<Value>,
    /// Absent on a fleet row.
    #[serde(flatten)]
    pub runtime: Option<ReadinessRuntime>,
}

impl ReadinessReport {
    /// The JSON every readiness surface returns.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!(self)
    }
}

#[derive(Serialize)]
pub(super) struct ReadinessSnapshotNote {
    read_only: bool,
    limitations: &'static str,
}

impl Default for ReadinessSnapshotNote {
    fn default() -> Self {
        Self {
            read_only: true,
            limitations: SNAPSHOT_LIMITATIONS,
        }
    }
}

/// The ceiling, occupancy, drains and holds admission is judged against.
#[derive(Serialize)]
pub struct ReadinessCapacity {
    pub build_budget_warnings: Vec<BuildBudgetWarning>,
    pub build_budget_error: Option<String>,
    /// The requested `--concurrency`, else the live local drain's ceiling,
    /// else the live pull drain's, else the job default; `limit_source` names
    /// which one applied.
    pub max_active_leaf_runs: u64,
    pub(super) default_max_active_leaf_runs: u64,
    pub(super) last_drain_max_active_leaf_runs: Option<u64>,
    pub active_leaf_runs: usize,
    /// [ORB-12617] The wrapper subset of that occupancy, and what the rest of
    /// it is: a legacy drain reporting no free slots with no wrapper running
    /// is saturated by claimed leaves, and the breakdown is the only thing
    /// that says so.
    pub(super) wrapper_leaf_runs: usize,
    pub(super) leaf_occupancy_by_pipeline: BTreeMap<String, usize>,
    pub free_slots: usize,
    /// [ORB-11973] The same occupancy, broken down by what each slot is doing.
    /// A drain with every slot parked in `task_gate_pipeline` is
    /// indistinguishable from a busy one by the counts above alone.
    pub occupancy: LeafOccupancyReport,
    pub(super) deferred_conflicts: Vec<Value>,
    pub(super) candidate_pool_size: usize,
    pub(super) candidate_pool_truncated: bool,
    pub limit_source: &'static str,
    /// The crews this snapshot admits under: the requested `--allow-crew` set,
    /// else the live local drain's restriction, else, with no local drain
    /// live, the live pull drain's; `null` when the one that applies does not
    /// restrict them.
    pub(super) allowed_crews: Option<Vec<String>>,
    pub drain_run_id: Option<String>,
    pub(super) drain_status_run_id: Option<String>,
    pub(super) drain_phase: &'static str,
    pub ends_at: Option<String>,
    pub(super) admitted_workers: usize,
    pub(super) running_admitted_workers: usize,
    pub queued_drains: Vec<QueuedDrain>,
    pub(super) worker_limit: Option<DrainWorkerLimit>,
    pub(super) admissions_stopped: bool,
    pub(super) admissions_stop: Option<DrainAdmissionsStop>,
    /// A replica's live pull drain is a second coordinator the same stop
    /// control acts on; it is reported apart from `drain_run_id` because it
    /// admits leaves the owner assigned. When no local drain is live and no
    /// `--concurrency` was requested, `max_active_leaf_runs` above is this
    /// pull drain's own ceiling, not this workspace's auto default [ORB-16337].
    pub pull_drain_run_id: Option<String>,
    pub pull_drain_admissions_stopped: bool,
    pub(super) pull_drain_admissions_stop: Option<DrainAdmissionsStop>,
    /// [ORB-15637] Why the pull drain's last pass requested no claim although
    /// its window was open (`circuit_open`, ...). This host's own
    /// `resource_throttle` is reported apart; the owner's never holds a pull
    /// claim.
    pub pull_drain_refusal: Option<String>,
    /// [ORB-12968] A pending host shutdown or reboot, however far away it is.
    pub host_shutdown: Option<ScheduledShutdown>,
    /// True only inside the 180-minute hold, which is when drains, the sweep
    /// and routines start no new work. JSON readers treat a missing flag on an
    /// older payload as holding.
    pub host_shutdown_holding: bool,
    /// [ORB-13901] Sustained host resource pressure holding every new
    /// admission, and readings that could not be used (which admit).
    pub resource_cpu_source: String,
    pub resource_throttle: Option<ResourceThrottle>,
    pub(super) resource_telemetry_unknown: Vec<String>,
    /// [ORB-14624] Light slots a CPU-only throttle still admits into.
    pub cpu_light_budget: LightBudgetReport,
    /// The open local drain's latest pass found no task pilot enabled on this
    /// machine, so its tasks that need an assessment wait for one that never
    /// comes. Names the workspace, machine and fix.
    pub(super) task_pilot_warning: Option<String>,
    /// Coordinator task slots, for the Auto-drain card. Its scale and fill are
    /// separate from workspace leaf-run occupancy, where one admitted task can
    /// hold several pipeline runs.
    pub(super) drain_concurrency: Option<u64>,
    pub(super) drain_running_tasks: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission_forecast: Option<ReadinessForecast>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_admission_forecast: Option<ReadinessForecast>,
}

/// A recorded admission forecast, with the names and drain it refers to.
#[derive(Serialize)]
pub struct ReadinessForecast {
    #[serde(flatten)]
    pub forecast: DrainAdmissionForecast,
    pub headroom: ReadinessForecastHeadroom,
    pub task_titles: BTreeMap<String, String>,
    pub(super) task_statuses: BTreeMap<String, String>,
    /// The drain whose passes recorded it, and whether that drain is still
    /// live: a finished drain's forecast is history, not this host's load.
    pub drain_run_id: Option<String>,
    pub drain_live: bool,
}

/// Percentage points between a forecast's peaks and the admission limits.
#[derive(Serialize)]
pub struct ReadinessForecastHeadroom {
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub(super) admit_cpu_percent: u8,
    pub(super) admit_memory_percent: u8,
}

/// Readiness's view of `--approve-proposed` for the status drain.
pub enum ReadinessApprovals {
    /// A fleet row, which does not read them: `null`.
    NotRead,
    /// The status drain was started without the flag, or there is none.
    Off,
    On(ReadinessApprovalReport),
}

impl Serialize for ReadinessApprovals {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::NotRead => serializer.serialize_none(),
            Self::Off => json!({ "enabled": false }).serialize(serializer),
            Self::On(approvals) => approvals.to_json().serialize(serializer),
        }
    }
}

/// What an `--approve-proposed` drain has approved so far and what it holds.
pub struct ReadinessApprovalReport {
    pub drain_run_id: String,
    /// The drain's durable approved and closed totals, with the holds read now.
    pub report: DrainApprovalReport,
    pub awaiting_pilot: usize,
    pub(in crate::unit::workspace_auto) awaiting_reuse_total: usize,
    pub(in crate::unit::workspace_auto) awaiting_reuse: Vec<String>,
}

impl ReadinessApprovalReport {
    fn to_json(&self) -> Value {
        json!({
            "closed": self.report.closed,
            "held": self.report.held,
            "held_total": self.report.held_total,
            "held_by_reason": self.report.held_by_reason,
            "awaiting_reuse": self.awaiting_reuse,
            "awaiting_reuse_total": self.awaiting_reuse_total,
            "closed_total": self.report.closed_total,
            "enabled": true,
            "drain_run_id": self.drain_run_id,
            "approved_total": self.report.approved_total,
            "approved": self.report.approved,
            "awaiting_pilot": self.awaiting_pilot,
        })
    }
}

/// An out-of-run pull-request repair: live now, or recorded by the status
/// drain's latest completed pass.
#[derive(Serialize)]
#[serde(untagged)]
pub enum ReadinessAutoFix {
    Live(LiveOutOfRunAutoFix),
    HandedBack(HandedBackAutoFix),
    Skipped(SkippedAutoFix),
}

/// A held delivery the pass handed back because its checks turned green.
#[derive(Serialize)]
pub struct HandedBackAutoFix {
    pub state: &'static str,
    pub(super) reason: Option<String>,
    pub task_ids: [Option<String>; 1],
    pub pr_number: Option<String>,
    pub(super) head_sha: Option<String>,
    pub source_run_id: Option<String>,
    pub(super) drain_run_id: Option<String>,
    pub(super) drain_live: bool,
    pub(super) observed_at: Option<String>,
}

/// A pull request the pass left alone, and why.
#[derive(Serialize)]
pub struct SkippedAutoFix {
    pub(super) state: &'static str,
    pub task_ids: [Option<String>; 1],
    pub pr_number: Option<String>,
    pub blocker: Option<String>,
    pub hold_code: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub(super) source_run_id: Option<String>,
    pub drain_run_id: Option<String>,
    pub drain_live: bool,
    pub observed_at: Option<String>,
}

/// No task pilot is enabled: the unprepared backlog tasks a drain admits
/// under that state.
#[derive(Serialize)]
pub struct ReadinessTaskPilotOff {
    pub(super) state: &'static str,
    pub unprepared: UnpreparedTasks,
}

#[derive(Serialize)]
pub struct UnpreparedTasks {
    pub total: usize,
    /// The first of them in dispatch order.
    pub tasks: Vec<UnpreparedTask>,
}

#[derive(Serialize)]
pub struct UnpreparedTask {
    pub task_id: String,
    /// The gap codes the pilot being off waives.
    pub gaps: Vec<&'static str>,
}

/// This checkout's own state beside the admission snapshot.
#[derive(Serialize)]
pub struct ReadinessRuntime {
    pub(super) replica: bool,
    /// Hosts an operator acknowledged as deliberately offline.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub acknowledged: Vec<AcknowledgedHost>,
    pub validation_env_warning: Option<String>,
    /// [ORB-25965] The recorded drain intent, with who paused it and when;
    /// `None` is `off`. An unreadable row is its error, never `off`.
    #[serde(serialize_with = "serialize_drain_intent")]
    pub drain_intent: Result<Option<DrainIntentRecord>, String>,
    /// [ORB-25991] The standing-drain keeper: whether it is enabled, its flags
    /// and breaker while it is, and its last recorded decision.
    #[serde(serialize_with = "serialize_drain_keeper")]
    pub drain_keeper: Result<StandingDrainKeeperView, String>,
}

/// One task's eligibility, its reason and what it waits on.
///
/// A doubled `Option` is a key some reasons always carry: the outer `None`
/// omits it and the inner one reports `null`.
#[derive(Default, Serialize)]
pub struct ReadinessTask {
    pub task_id: String,
    pub status: String,
    pub eligible: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_delivery_hold: Option<DeliveryHold>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_delivery_hold_error: Option<DeliveryHoldReadError>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cpu_light: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frozen_batch_deadline: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_delivery: Option<ReadinessPublishedDelivery>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<ReadinessDependency>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) detail: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) not_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) crew: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allowed_crews: Option<Option<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) host_os: Option<Option<HostOs>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) host_scope: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_os_wait: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) executor_evidence: Option<FollowerExecutorEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) placement_wait: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) blocking_claims: Option<Vec<BlockingClaim>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) blocking_task_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) run_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) conflicts: Option<Vec<ReadinessConflict>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_fleet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) host_labels_wait: Option<String>,
    /// [ORB-25510] A proven circular wait with a red PR that holds a selector
    /// its recovery added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) shared_base_repair: Option<SharedBaseRepairWait>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) active_run_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission_forecast: Option<ReadinessTaskForecast>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) provider_limit: Option<ProviderLimitWait>,
}

impl ReadinessTask {
    /// What clears the wait, when the reason alone does not say.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_ref()?.as_deref()
    }

    /// The crew an exclusion names.
    #[must_use]
    pub fn crew(&self) -> Option<&str> {
        self.crew.as_ref()?.as_deref()
    }

    /// The live execution claims behind the wait.
    #[must_use]
    pub fn blocking_claims(&self) -> &[BlockingClaim] {
        self.blocking_claims.as_deref().unwrap_or_default()
    }

    /// The tasks the wait names beyond its [`Self::lock_conflicts`].
    #[must_use]
    pub fn blocking_task_ids(&self) -> &[String] {
        self.blocking_task_ids.as_deref().unwrap_or_default()
    }

    /// Each held lock behind the wait, as the holding task and the file this
    /// task requested, in report order.
    pub fn lock_conflicts(&self) -> impl Iterator<Item = (&str, &str)> {
        self.conflicts
            .iter()
            .flatten()
            .filter_map(|conflict| match conflict {
                ReadinessConflict::Lock {
                    requested_file,
                    locking_task_id,
                    ..
                } => Some((locking_task_id.as_str(), requested_file.as_str())),
                ReadinessConflict::Reserved { .. } | ReadinessConflict::Deferred { .. } => None,
            })
    }
}

/// A preserved publication the task's next run adopts before it edits.
#[derive(Serialize)]
pub struct ReadinessPublishedDelivery {
    pub(super) source_run_id: String,
    pub pull_request: Option<String>,
    pub(super) detail: &'static str,
}

/// An unfinished dependency and its status.
#[derive(Serialize)]
pub struct ReadinessDependency {
    pub task_id: String,
    pub status: String,
}

/// One footprint overlap behind a wait.
#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum ReadinessConflict {
    /// A task holds a lock this task requests.
    Lock {
        requested_file: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        blocking_selector: Option<String>,
        locking_task_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        provenance: Option<&'static str>,
    },
    /// A higher-ranked waiting task reserves the surface.
    Reserved {
        requested_file: String,
        reserved_by_task_id: String,
    },
    /// The admission wave deferred the task.
    Deferred {
        requested_selector: String,
        blocking_selector: String,
        blocking_task_id: String,
        provenance: &'static str,
    },
}

/// What the drain's last admission pass forecast for one task.
#[derive(Serialize)]
pub struct ReadinessTaskForecast {
    /// Where the candidate missed; absent for an admitted one.
    #[serde(flatten)]
    pub skipped: Option<GapFitSkip>,
    pub mode: String,
    pub(super) forecast_at: Option<DateTime<Utc>>,
    /// An admitted candidate's profile source; a skipped one names its own.
    #[serde(rename = "profile_source", skip_serializing_if = "Option::is_none")]
    pub(super) admitted_source: Option<String>,
    pub(super) decision: &'static str,
}

impl ReadinessTaskForecast {
    /// The fallback step that found the task's resource profile.
    #[must_use]
    pub fn profile_source(&self) -> Option<&str> {
        self.skipped
            .as_ref()
            .map(|skip| skip.profile_source.as_str())
            .or(self.admitted_source.as_deref())
    }
}

fn serialize_drain_intent<S: Serializer>(
    intent: &Result<Option<DrainIntentRecord>, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match intent {
        Ok(record) => drain_intent_json(record.as_ref()),
        Err(error) => json!({ "intent": "unknown", "error": error }),
    }
    .serialize(serializer)
}

fn serialize_drain_keeper<S: Serializer>(
    keeper: &Result<StandingDrainKeeperView, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match keeper {
        Ok(view) => view.to_json(),
        Err(error) => json!({ "error": error }),
    }
    .serialize(serializer)
}
