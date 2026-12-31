//! Task eligibility and recorded admission-forecast projections.

use orbit_types::task::{ExecutorOsLimit, TaskStatus, unmet_task_dependencies_with_index};
use orbit_types::workflow::PipelineState;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::hosts::{self, FollowerEvidence, FollowerEvidenceStatus};
use crate::app::run::latest_delivery_holds;
use crate::app::task;
use crate::app::task::ProviderLimitWaits;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::host_resource::ResourceAdmission;
use crate::runtime::host_signal::HOST_SHUTDOWN_SCHEDULED;
use crate::runtime::host_signal::ScheduledShutdown;
use crate::unit::admission::{
    AdmissionHolders, AdmissionSelection, BacklogSnapshot, BacklogTaskExclusionReason,
    CPU_LIGHT_BUDGET_FULL, ClaimHolders, DeferralReason, LightBudget, ResourceGate, is_cpu_light,
};
use crate::unit::crew_pool::{self, CapturedCrewPools};
use crate::unit::distributed::RESOURCE_THROTTLED;
use crate::unit::host_label::{task_host_labels_wait, task_placement_wait};
use crate::unit::workspace_auto::drains::LiveLeafRun;

/// Readiness reasons a provider-limit wait replaces: the owner's own view
/// says the task could start, or waits only on a crew, a slot or a follower,
/// while no live executor would take it before a limit resets.
const PROVIDER_LIMIT_REPLACES: &[&str] = &[
    "ready",
    "gap_fit",
    "capacity_saturated",
    "outside_candidate_pool",
    "crew_env_unset",
    "crew_not_allowed",
    "follower_admission_pending",
];

pub(super) struct ReadinessProjection<'a> {
    pub(super) snapshot: &'a BacklogSnapshot,
    pub(super) selected_ids: &'a [String],
    pub(super) pools: &'a CapturedCrewPools,
    pub(super) allowlist: &'a Option<CrewAllowlist>,
    pub(super) holders: &'a AdmissionHolders,
    pub(super) claim_holders: &'a ClaimHolders,
    pub(super) claimed_by_task: &'a BTreeMap<String, Vec<String>>,
    pub(super) host_shutdown_holding: &'a Option<ScheduledShutdown>,
    pub(super) resource: &'a ResourceAdmission,
    pub(super) gate: ResourceGate,
    pub(super) admissions_stopped: bool,
    pub(super) admitted: &'a BTreeSet<String>,
    pub(super) selection: &'a AdmissionSelection,
    pub(super) light_budget: &'a LightBudget,
    pub(super) examined: &'a [String],
    /// Tasks this drain holds after a leaf failed at job load, with the
    /// pass's detail text.
    pub(super) leaf_load_failed: &'a BTreeMap<String, String>,
    pub(super) live_leaves: &'a [LiveLeafRun],
    /// Executor OS limits and follower census, read once for the response.
    /// An `also_task` projection reuses them instead of reading the census again.
    pub(super) host_os_limits: &'a BTreeMap<String, ExecutorOsLimit>,
    pub(super) follower_evidence: &'a FollowerEvidence,
}

/// Why a task named outside the backlog cannot start, in words an operator
/// can act on: the status that keeps it out and the next step that moves it
/// on, where there is one. A finished task needs nothing and is not waiting;
/// a proposed one moves only when it is approved.
fn not_backlog_detail(status: TaskStatus, task_id: &str) -> String {
    match status {
        TaskStatus::Proposed => format!(
            "Task is proposed, not backlog: approve it with orbit task update {task_id} --approve."
        ),
        TaskStatus::InProgress => {
            "Task is in-progress: it is already being worked on, so a drain will not start it again."
                .to_string()
        }
        TaskStatus::Review => {
            "Task is review: implementation is complete and it awaits review or landing, so a drain will not start it again."
                .to_string()
        }
        TaskStatus::Done => {
            "Task is done: it is finished and needs nothing; a drain will not start it again."
                .to_string()
        }
        TaskStatus::Blocked => {
            "Task is blocked: it is paused; move it to backlog or in-progress when its blocker clears."
                .to_string()
        }
        TaskStatus::Archived => {
            "Task is archived: it is shelved and needs nothing; a drain will not start it."
                .to_string()
        }
        TaskStatus::Rejected => {
            "Task is rejected: it was declined, so a drain will not start it; move it to backlog or in-progress to reconsider it."
                .to_string()
        }
        TaskStatus::Someday => {
            "Task is someday: it is future-scoped and not yet actionable; move it to backlog when it should be worked on."
                .to_string()
        }
        TaskStatus::Backlog => {
            "Task is backlog: a drain can consider it for admission.".to_string()
        }
    }
}

pub(super) fn project_readiness_tasks(
    runtime: &Run,
    inputs: ReadinessProjection<'_>,
) -> Vec<Value> {
    let ReadinessProjection {
        snapshot,
        selected_ids,
        pools,
        allowlist,
        holders,
        claim_holders,
        claimed_by_task,
        host_shutdown_holding,
        resource,
        gate,
        admissions_stopped,
        admitted,
        selection,
        light_budget,
        examined,
        leaf_load_failed,
        live_leaves,
        host_os_limits,
        follower_evidence,
    } = inputs;
    let excluded_by_id = snapshot
        .excluded
        .iter()
        .map(|excluded| (excluded.id.as_str(), excluded))
        .collect::<BTreeMap<_, _>>();
    let (latest_holds, hold_errors) = latest_delivery_holds(runtime.stored(), selected_ids);
    selected_ids
        .iter()
        .filter_map(|id| snapshot.task_lookup.get(id))
        .map(|task| {
            let mut entry = json!({
                "task_id": task.id,
                "status": task.status.to_string(),
                "eligible": false,
                "reason": "not_backlog",
            });
            let Some(object) = entry.as_object_mut() else {
                unreachable!("readiness task entry is an object");
            };
            if let Some(hold) = latest_holds.get(&task.id) {
                object.insert("latest_delivery_hold".to_string(), hold.clone());
            }
            if let Some(error) = hold_errors.get(&task.id) {
                object.insert("latest_delivery_hold_error".to_string(), error.clone());
            }
            if task.status != TaskStatus::Backlog {
                object.insert(
                    "detail".to_string(),
                    json!(not_backlog_detail(task.status, &task.id)),
                );
                return Value::Object(object.clone());
            }
            // [ORB-14624] Which tasks a CPU-only throttle still admits, and
            // which sort ahead because their frozen batch nears its deadline.
            let cpu_light = is_cpu_light(task);
            if cpu_light {
                object.insert("cpu_light".to_string(), Value::Bool(true));
            }
            if let Some(deadline) = snapshot.expiring_batches.get(&task.id) {
                object.insert("frozen_batch_deadline".to_string(), json!(deadline));
            }
            // The next run adopts and completes a preserved publication, so
            // no context lock holds it back; whatever else it waits on is
            // reported as for any task.
            if let Some(resume) = snapshot.published_resumes.get(&task.id) {
                object.insert(
                    "published_delivery".to_string(),
                    json!({
                        "source_run_id": resume.source_run_id,
                        "pull_request": resume.pull_request,
                        "detail": "Resumes its published delivery: the next run adopts the \
                                   existing branch and pull request before it edits, so other \
                                   tasks' context locks do not hold it back. It takes them \
                                   before any edit.",
                    }),
                );
            }
            let unmet = unmet_task_dependencies_with_index(
                task,
                &snapshot.status_by_id,
                &snapshot.reference_index,
            );
            if !unmet.is_empty() {
                object.insert("reason".to_string(), Value::String("unmet_dependency".to_string()));
                object.insert(
                    "dependencies".to_string(),
                    json!(unmet
                        .into_iter()
                        .map(|dependency| json!({ "task_id": dependency.id, "status": dependency.status }))
                        .collect::<Vec<_>>()),
                );
                // Admission checks dependencies first, so a task that also
                // waits for another host's OS would show only its dependency.
                if let Some(wait) =
                    crew_pool::task_host_os_wait(runtime, task, pools, host_os_limits)
                {
                    object.insert("host_scope".to_string(), json!("local"));
                    object.insert("host_os_wait".to_string(), json!(format!(
                        "On this {} host: {wait}",
                        crate::runtime::host_os(runtime.base()).map_or("unknown", |os| os.as_str())
                    )));
                    object.insert("executor_evidence".to_string(), json!(follower_evidence.task_follower_evidence(task)));
                    if let Some(fleet) = task::task_host_fleet_note(runtime.host(), task) {
                        object.insert("host_fleet".to_string(), json!(fleet));
                    }
                }
                if let Some(wait) =
                    task_host_labels_wait(runtime.base(), task)
                {
                    object.insert("host_labels_wait".to_string(), json!(wait));
                }
                return Value::Object(object.clone());
            }
            if let Some(excluded) = excluded_by_id.get(task.id.as_str()) {
                match excluded.reason {
                    BacklogTaskExclusionReason::ActivePilotPreparation
                    | BacklogTaskExclusionReason::PilotAssessmentStale
                    | BacklogTaskExclusionReason::PilotDuplicate
                    | BacklogTaskExclusionReason::PilotFootprintUnresolved
                    | BacklogTaskExclusionReason::PilotAlreadyLanded
                    | BacklogTaskExclusionReason::OperatorValidationHandoff
                    | BacklogTaskExclusionReason::HostOperationalHandoff
                    | BacklogTaskExclusionReason::NativeOsRequired
                    | BacklogTaskExclusionReason::PrForgeRemoteMissing
                    | BacklogTaskExclusionReason::AwaitingFootprint
                    | BacklogTaskExclusionReason::AwaitingExclusiveSlot
                    | BacklogTaskExclusionReason::PerfLaneBusy
                    // Lifts by itself once the dependency's commits reach the
                    // base; the detail names the dependency and the commits.
                    | BacklogTaskExclusionReason::DependencyNotDelivered
                    | BacklogTaskExclusionReason::DeliveryJobUnavailable
                    // The one exclusion no later drain clears by itself, so
                    // readiness repeats the repair the drain recorded rather
                    // than leaving the reason to be interpreted.
                    | BacklogTaskExclusionReason::InheritedOnlyEpicRoot
                    // A verified kit on this host, or a host that has
                    // one, clears it; the detail names the install.
                    | BacklogTaskExclusionReason::BrowserKitMissing
                    // [ORB-14168] The drain records the same snake_case
                    // reason. The detail names the deciding layer and the
                    // remedy the admission refusal already uses.
                    | BacklogTaskExclusionReason::LocalRouteBeforePr
                    // [ORB-14849] As above, under its own code.
                    | BacklogTaskExclusionReason::LocalRouteBeforeLanding
                    // [ORB-14258] Lifts by itself once the command passes
                    // on a new base tip; the detail names the base and
                    // the command.
                    | BacklogTaskExclusionReason::BaselineRedHold
                    // [ORB-32026] Lifts by itself once the upgrade that
                    // refused the task's last run settles; the detail names
                    // the waiting upgrade.
                    | BacklogTaskExclusionReason::UpgradePending
                    // [ORB-14266] Lifts by itself at the hold's
                    // `not_before`; the detail names the run, the
                    // failure, the excluded crews and the time.
                    | BacklogTaskExclusionReason::ProviderBackoff
                    // Lifts after the 12-hour refusal window, or via an
                    // eligible crew, a verified success of the model, or a
                    // different account. The detail names the model and the
                    // condition.
                    | BacklogTaskExclusionReason::ProviderModelAccessHold
                    // [ORB-14697] Lifts by itself at the reading's reset;
                    // the detail names the provider, window, used
                    // percent, threshold, reset and skipped crews.
                    | BacklogTaskExclusionReason::ProviderLimit
                    // Tagged `no-drain`: no automatic drain admits it; the
                    // detail names explicit ship / tag removal.
                    | BacklogTaskExclusionReason::NoDrainTag
                    // Final recovery records the condition that clears the hold.
                    | BacklogTaskExclusionReason::FinalRecoveryWait => {
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("detail".to_string(), json!(excluded.detail));
                    }
                    // Waits, never runnable: lifts by itself on the first
                    // pass after `not_before`, which the entry names.
                    BacklogTaskExclusionReason::Scheduled => {
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("detail".to_string(), json!(excluded.detail));
                        if let Some(not_before) = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| task.not_before)
                        {
                            object.insert(
                                "not_before".to_string(),
                                json!(orbit_types::task::format_not_before(not_before)),
                            );
                        }
                    }
                    BacklogTaskExclusionReason::UnassessedComplexity => {
                        object.insert(
                            "reason".to_string(),
                            Value::String("task_pilot_preparation_required".to_string()),
                        );
                    }
                    BacklogTaskExclusionReason::HostOsMismatch => {
                        // Retagging, or a host of the named OS, clears it; the
                        // detail names which.
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("detail".to_string(), json!(excluded.detail));
                        let host_os = crate::runtime::host_os(runtime.base());
                        object.insert("host_os".to_string(), json!(host_os));
                        object.insert("host_scope".to_string(), json!("local"));
                        object.insert("host_os_wait".to_string(), json!(format!(
                            "On this {} host: {}",
                            host_os.map_or("unknown", |os| os.as_str()),
                            excluded.detail.as_deref().unwrap_or("OS requirement is not satisfied")
                        )));
                        let evidence = follower_evidence.task_follower_evidence(task);
                        let compatible = matches!(evidence.status, FollowerEvidenceStatus::CompatibleRecent);
                        object.insert("executor_evidence".to_string(), json!(evidence));
                        if compatible {
                            // Diagnostic only: the local exclusion remains in
                            // the snapshot and no follower is declared ready.
                            object.insert("reason".to_string(), json!("follower_admission_pending"));
                            if !snapshot.published_resumes.contains_key(&task.id) {
                                let conflicts = hosts::follower_footprint_conflicts(
                                    runtime.base(),
                                    task,
                                    holders,
                                );
                                if !conflicts.is_empty() {
                                    let blocking_ids = conflicts.iter().map(|conflict| conflict.blocking_task_id.as_str()).collect::<BTreeSet<_>>();
                                    let claims = claim_holders.json_for(blocking_ids.iter().copied());
                                    let run_ids = blocking_ids.iter()
                                        .flat_map(|id| claimed_by_task.get(*id).into_iter().flatten().cloned())
                                        .chain(claims.iter().filter_map(|claim| claim["run_id"].as_str().map(str::to_string)))
                                        .collect::<BTreeSet<_>>();
                                    object.insert("reason".to_string(), json!("context_lock_conflict"));
                                    object.insert("blocking_claims".to_string(), json!(claims));
                                    object.insert("run_ids".to_string(), json!(run_ids));
                                    object.insert("conflicts".to_string(), json!(conflicts.iter().map(|conflict| json!({
                                        "requested_file": conflict.requested_selector,
                                        "blocking_selector": conflict.blocking_selector,
                                        "locking_task_id": conflict.blocking_task_id,
                                        "provenance": conflict.provenance.as_str(),
                                    })).collect::<Vec<_>>()));
                                }
                            }
                        }
                        // Which registered hosts run the OS it needs, and
                        // whether each is pulling here.
                        let fleet = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| task::task_host_fleet_note(runtime.host(), task));
                        if let Some(fleet) = fleet {
                            object.insert("host_fleet".to_string(), json!(fleet));
                        }
                    }
                    BacklogTaskExclusionReason::HostLabelsMissing => {
                        // A host carrying the labels clears it: this one once
                        // `machine.labels` declares them, or a follower that
                        // does. The detail names the labels this host lacks.
                        object.insert(
                            "reason".to_string(),
                            Value::String("host_labels_missing".to_string()),
                        );
                        object.insert("detail".to_string(), json!(excluded.detail));
                        if let Some(wait) = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| {
                                task_placement_wait(runtime.stored(), task)
                            })
                        {
                            object.insert("placement_wait".to_string(), json!(wait));
                        }
                    }
                    // Operator work: the human crew it waits for, never
                    // `crew_not_allowed`, whatever the allowlist says.
                    BacklogTaskExclusionReason::HumanCrew => {
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("crew".to_string(), json!(excluded.crew));
                        object.insert("detail".to_string(), json!(excluded.detail));
                    }
                    BacklogTaskExclusionReason::CrewNotAllowed | BacklogTaskExclusionReason::CrewEnvUnset => {
                        object.insert("detail".to_string(), json!(excluded.detail));
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("crew".to_string(), json!(excluded.crew));
                        object.insert("allowed_crews".to_string(), json!(allowlist.as_ref().map(CrewAllowlist::names)));
                    }
                    BacklogTaskExclusionReason::SurfaceReserved => {
                        // [ORB-14310] Clears by itself once the reserving task
                        // is admitted or leaves backlog; `blocking_task_ids`
                        // names it so the text view prints `blocked-by`.
                        let reserved_for = excluded
                            .conflicts
                            .iter()
                            .map(|conflict| conflict.locking_task_id.as_str())
                            .collect::<BTreeSet<_>>();
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert("blocking_task_ids".to_string(), json!(reserved_for));
                        object.insert(
                            "conflicts".to_string(),
                            json!(excluded.conflicts.iter().map(|conflict| json!({
                                "requested_file": conflict.requested_file,
                                "reserved_by_task_id": conflict.locking_task_id,
                            })).collect::<Vec<_>>()),
                        );
                        object.insert("detail".to_string(), json!(excluded.detail));
                    }
                    BacklogTaskExclusionReason::ContextLockConflict
                    | BacklogTaskExclusionReason::GroupMemberConflict => {
                        object.insert("reason".to_string(), json!(excluded.reason));
                        object.insert(
                            "conflicts".to_string(),
                            json!(excluded.conflicts.iter().map(|conflict| json!({
                                "requested_file": conflict.requested_file,
                                "locking_task_id": conflict.locking_task_id,
                            })).collect::<Vec<_>>()),
                        );
                        let blocking_claims = claim_holders.json_for(
                            excluded.conflicts.iter().map(|conflict| conflict.locking_task_id.as_str()),
                        );
                        if !blocking_claims.is_empty() {
                            object.insert("blocking_claims".to_string(), json!(blocking_claims));
                        }
                        // [ORB-14310] Present when this task reserves its
                        // surface against lower-ranked overlapping work.
                        if let Some(detail) = &excluded.detail {
                            object.insert("detail".to_string(), json!(detail));
                        }
                        // [ORB-25510] A proven circular wait with a red PR
                        // that holds a selector its recovery added.
                        if let Some(wait) = snapshot.shared_base_waits.get(&excluded.id) {
                            object.insert("shared_base_repair".to_string(), json!(wait));
                        }
                    }
                }
                return Value::Object(object.clone());
            }
            if let Some(run_ids) = claimed_by_task.get(&task.id) {
                object.insert("reason".to_string(), Value::String("claimed_by_live_child".to_string()));
                object.insert("run_ids".to_string(), json!(run_ids));
            } else if let Some(detail) = leaf_load_failed.get(&task.id) {
                // The live drain will not start this task again. Eligible stays
                // false, so the task cannot take a projected slot.
                object.insert("reason".to_string(), Value::String("leaf_load_failed".to_string()));
                object.insert("detail".to_string(), json!(detail));
            } else if let Some(shutdown) = host_shutdown_holding.as_ref() {
                object.insert(
                    "reason".to_string(),
                    Value::String(HOST_SHUTDOWN_SCHEDULED.to_string()),
                );
                object.insert("detail".to_string(), json!(shutdown.describe()));
            } else if let Some(throttle) = resource
                .throttle
                .as_ref()
                .filter(|_| !(gate == ResourceGate::LightOnly && cpu_light))
            {
                object.insert(
                    "reason".to_string(),
                    Value::String(RESOURCE_THROTTLED.to_string()),
                );
                object.insert("detail".to_string(), json!(throttle.describe()));
            } else if admissions_stopped {
                object.insert(
                    "reason".to_string(),
                    Value::String("admissions_stopped".to_string()),
                );
            } else if admitted.contains(&task.id) {
                object.insert("eligible".to_string(), Value::Bool(true));
                object.insert("reason".to_string(), Value::String("ready".to_string()));
            } else if let Some(deferred) = selection
                .deferred_for(&task.id)
                .filter(|deferred| deferred.reason == DeferralReason::AwaitingFootprint)
            {
                // [ORB-15191] Reported ahead of capacity: the task waits for
                // its pilot whether or not a slot is free.
                object.insert("reason".to_string(), json!(deferred.reason.as_str()));
                object.insert("detail".to_string(), json!(deferred.detail));
            } else if gate == ResourceGate::LightOnly && light_budget.remaining() == 0 {
                object.insert(
                    "reason".to_string(),
                    Value::String(CPU_LIGHT_BUDGET_FULL.to_string()),
                );
                object.insert("detail".to_string(), json!(light_budget.full_detail()));
            } else if !examined.contains(&task.id) {
                object.insert(
                    "reason".to_string(),
                    Value::String("outside_candidate_pool".to_string()),
                );
            } else if let Some(deferred) = selection.deferred_for(&task.id) {
                // [ORB-11973] A slot was free and this task did not take it,
                // which is a different problem from having no slot at all.
                // [ORB-15191] A task with no footprint waiting to go alone
                // says so, with the fix.
                object.insert("reason".to_string(), json!(deferred.reason.as_str()));
                if let Some(detail) = &deferred.detail {
                    object.insert("detail".to_string(), json!(detail));
                }
                if matches!(
                    deferred.reason,
                    DeferralReason::Conflict | DeferralReason::PerfLaneBusy
                ) {
                    let blocking_task_ids = deferred.blocking_task_ids();
                    let blocking_claims =
                        claim_holders.json_for(blocking_task_ids.iter().map(String::as_str));
                    if !blocking_claims.is_empty() {
                        object.insert("blocking_claims".to_string(), json!(blocking_claims));
                    }
                    object.insert("blocking_task_ids".to_string(), json!(blocking_task_ids));
                    object.insert("conflicts".to_string(), deferred.to_json()["conflicts"].clone());
                }
            } else {
                object.insert("reason".to_string(), Value::String("capacity_saturated".to_string()));
                object.insert("active_run_ids".to_string(), json!(live_leaves.iter().map(|run| &run.run_id).collect::<Vec<_>>()));
            }
            Value::Object(object.clone())
        })
        .collect::<Vec<_>>()
}

/// Annotate each task from the recorded admission pass without copying the
/// forecast views. The `also_task` projection uses this so it does not rebuild
/// those views a second time.
pub(super) fn annotate_readiness_task_forecasts(
    status_state: &Option<PipelineState>,
    drain_phase: &str,
    tasks: &mut [Value],
) {
    // Observations come from the drain's recorded pass, not a new forecast:
    // readiness never takes the admission lock or writes reservations.
    let admission_forecast = status_state
        .as_ref()
        .and_then(|state| state.pull_drain.drain_last_pass.as_ref())
        .and_then(|pass| pass.admission_forecast.as_ref());
    annotate_readiness_forecasts(admission_forecast, drain_phase, tasks);
}

pub(super) fn project_readiness_forecasts(
    runtime: &Host,
    snapshot: &BacklogSnapshot,
    status_state: &Option<PipelineState>,
    status_run_id: Option<&str>,
    drain_live: bool,
    drain_phase: &str,
    tasks: &mut [Value],
) -> (Option<Value>, Option<Value>) {
    // Observations come from the drain's recorded pass, not a new forecast:
    // readiness never takes the admission lock or writes reservations. Keep
    // shadow decisions separate from actual eligibility, and retain any live
    // non-forecast hold that now takes precedence over the last pass.
    let admission_forecast = status_state
        .as_ref()
        .and_then(|state| state.pull_drain.drain_last_pass.as_ref())
        .and_then(|pass| pass.admission_forecast.as_ref());
    annotate_readiness_forecasts(admission_forecast, drain_phase, tasks);
    let project_forecast = |forecast: &orbit_types::workflow::DrainAdmissionForecast| {
        let settings = runtime.auto_concurrency_settings();
        let mut view = json!(forecast);
        view["headroom"] = json!({
            "cpu_percent": forecast.cpu_peak.as_ref().and_then(|peak| peak.percent)
                .map(|peak| f64::from(settings.admit_cpu_percent) - peak),
            "memory_percent": forecast.memory_peak.as_ref().and_then(|peak| peak.percent)
                .map(|peak| f64::from(orbit_config::AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT) - peak),
            "admit_cpu_percent": settings.admit_cpu_percent,
            "admit_memory_percent": orbit_config::AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT,
        });
        // Titles come from the admission population, which omits terminal
        // tasks. Statuses also come from the registry projection the snapshot
        // already holds, so a done task the forecast still names keeps its
        // current status (`done`, not the backlog population's silence).
        let mut titles = BTreeMap::new();
        let mut statuses = BTreeMap::new();
        for id in forecast
            .admitted
            .iter()
            .map(|task| &task.task_id)
            .chain(forecast.skipped.iter().map(|task| &task.task_id))
            .chain(forecast.head.iter().map(|head| &head.task_id))
        {
            if let Some(task) = snapshot.task_lookup.get(id) {
                titles.insert(id.clone(), task.title.clone());
                statuses.insert(id.clone(), task.status.to_string());
            } else if let Some(status) = snapshot.status_by_id.get(id) {
                statuses.insert(id.clone(), status.to_string());
            }
        }
        view["task_titles"] = json!(titles);
        view["task_statuses"] = json!(statuses);
        // The drain whose passes recorded it, and whether that drain is still
        // live: a finished drain's forecast is history, not this host's load.
        view["drain_run_id"] = json!(status_run_id);
        view["drain_live"] = json!(drain_live);
        view
    };
    let forecast_view = admission_forecast.map(&project_forecast);
    let last_forecast_view = status_state
        .as_ref()
        .and_then(|state| state.pull_drain.drain_last_forecast.as_ref())
        .map(project_forecast);
    (forecast_view, last_forecast_view)
}

/// Mark each backlog task that waits out a provider limit: `reason`
/// `provider_limit`, a `detail` naming the reading and its reset, and a
/// `provider_limit` object with the crew, provider, host and `resets_at`.
/// An entry the owner's own readings already hold as `provider_limit` gains
/// the object; any other reason is more specific and stays. Recomputed on
/// every read, so the wait clears once the task is runnable.
pub(super) fn annotate_provider_limit_waits(
    snapshot: &BacklogSnapshot,
    waits: &ProviderLimitWaits<'_>,
    tasks: &mut [Value],
) {
    for entry in tasks {
        let Some(task) = entry["task_id"]
            .as_str()
            .and_then(|id| snapshot.task_lookup.get(id))
        else {
            continue;
        };
        let reason = entry["reason"].as_str().unwrap_or_default();
        let local = reason == "provider_limit";
        if !local && !PROVIDER_LIMIT_REPLACES.contains(&reason) {
            continue;
        }
        let wait = match waits.wait_for(task) {
            Ok(Some(wait)) => wait,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(
                    task_id = %task.id,
                    "readiness cannot read the provider-limit wait: {error}"
                );
                continue;
            }
        };
        if !local {
            entry["eligible"] = json!(false);
            entry["reason"] = json!("provider_limit");
            entry["detail"] = json!(format!(
                "Crew `{}` is over a provider limit on {}: {}",
                wait.crew, wait.host, wait.reading
            ));
        }
        entry["provider_limit"] = json!(wait);
    }
}

/// Per-task forecast annotation. Shared by the bounded listing and `also_task`,
/// which must not each rebuild the forecast views.
fn annotate_readiness_forecasts(
    admission_forecast: Option<&orbit_types::workflow::DrainAdmissionForecast>,
    drain_phase: &str,
    tasks: &mut [Value],
) {
    let Some(forecast) = admission_forecast else {
        return;
    };
    for task in tasks {
        let Some(id) = task["task_id"].as_str() else {
            continue;
        };
        let skipped = forecast
            .skipped
            .iter()
            .find(|candidate| candidate.task_id == id);
        let source = skipped
            .map(|candidate| &candidate.profile_source)
            .or_else(|| {
                forecast
                    .admitted
                    .iter()
                    .find(|candidate| candidate.task_id == id)
                    .map(|candidate| &candidate.profile_source)
            });
        let Some(source) = source else { continue };
        let mut observation = skipped.map_or_else(|| json!({}), |skip| json!(skip));
        observation["mode"] = json!(forecast.mode);
        observation["forecast_at"] = json!(forecast.forecast_at);
        observation["profile_source"] = json!(source);
        observation["decision"] = json!(if skipped.is_some() {
            "skipped"
        } else {
            "admitted"
        });
        task["admission_forecast"] = observation;
        if forecast.mode == "enforce"
            && drain_phase == "draining"
            && skipped.is_some()
            && task["reason"] == "ready"
        {
            task["eligible"] = json!(false);
            task["reason"] = json!("gap_fit");
        }
    }
}
