//! Task eligibility and recorded admission-forecast projections.

use orbit_types::task::{ExecutorOsLimit, TaskStatus, unmet_task_dependencies_with_index};
use orbit_types::workflow::PipelineState;
use std::collections::{BTreeMap, BTreeSet};

use super::hosts::{self, FollowerEvidence, FollowerEvidenceStatus};
use super::report::{
    ReadinessConflict, ReadinessDependency, ReadinessForecast, ReadinessForecastHeadroom,
    ReadinessPublishedDelivery, ReadinessTask, ReadinessTaskForecast,
};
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
    BlockingClaim, CPU_LIGHT_BUDGET_FULL, ClaimHolders, DeferralReason, LightBudget, ResourceGate,
    is_cpu_light,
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
) -> Vec<ReadinessTask> {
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
            let mut entry = ReadinessTask {
                task_id: task.id.clone(),
                status: task.status.to_string(),
                reason: "not_backlog".to_string(),
                latest_delivery_hold: latest_holds.get(&task.id).cloned(),
                latest_delivery_hold_error: hold_errors.get(&task.id).cloned(),
                ..ReadinessTask::default()
            };
            if task.status != TaskStatus::Backlog {
                entry.detail = Some(Some(not_backlog_detail(task.status, &task.id)));
                return entry;
            }
            // [ORB-14624] Which tasks a CPU-only throttle still admits, and
            // which sort ahead because their frozen batch nears its deadline.
            let cpu_light = is_cpu_light(task);
            entry.cpu_light = cpu_light;
            entry.frozen_batch_deadline = snapshot.expiring_batches.get(&task.id).copied();
            // The next run adopts and completes a preserved publication, so
            // no context lock holds it back; whatever else it waits on is
            // reported as for any task.
            entry.published_delivery =
                snapshot
                    .published_resumes
                    .get(&task.id)
                    .map(|resume| ReadinessPublishedDelivery {
                        source_run_id: resume.source_run_id.clone(),
                        pull_request: resume.pull_request.clone(),
                        detail: "Resumes its published delivery: the next run adopts the \
                                 existing branch and pull request before it edits, so other \
                                 tasks' context locks do not hold it back. It takes them \
                                 before any edit.",
                    });
            let unmet = unmet_task_dependencies_with_index(
                task,
                &snapshot.status_by_id,
                &snapshot.reference_index,
            );
            if !unmet.is_empty() {
                entry.reason = "unmet_dependency".to_string();
                entry.dependencies = unmet
                    .into_iter()
                    .map(|dependency| ReadinessDependency {
                        task_id: dependency.id,
                        status: dependency.status,
                    })
                    .collect();
                // Admission checks dependencies first, so a task that also
                // waits for another host's OS would show only its dependency.
                if let Some(wait) =
                    crew_pool::task_host_os_wait(runtime, task, pools, host_os_limits)
                {
                    entry.host_scope = Some("local");
                    entry.host_os_wait = Some(format!(
                        "On this {} host: {wait}",
                        crate::runtime::host_os(runtime.base()).map_or("unknown", |os| os.as_str())
                    ));
                    entry.executor_evidence = Some(follower_evidence.task_follower_evidence(task));
                    entry.host_fleet = task::task_host_fleet_note(runtime.host(), task);
                }
                entry.host_labels_wait = task_host_labels_wait(runtime.base(), task);
                return entry;
            }
            if let Some(excluded) = excluded_by_id.get(task.id.as_str()) {
                entry.reason = excluded.reason.code();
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
                        entry.detail = Some(excluded.detail.clone());
                    }
                    // Waits, never runnable: lifts by itself on the first
                    // pass after `not_before`, which the entry names.
                    BacklogTaskExclusionReason::Scheduled => {
                        entry.detail = Some(excluded.detail.clone());
                        if let Some(not_before) = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| task.not_before)
                        {
                            entry.not_before =
                                Some(orbit_types::task::format_not_before(not_before));
                        }
                    }
                    BacklogTaskExclusionReason::UnassessedComplexity => {
                        entry.reason = "task_pilot_preparation_required".to_string();
                    }
                    BacklogTaskExclusionReason::HostOsMismatch => {
                        // Retagging, or a host of the named OS, clears it; the
                        // detail names which.
                        entry.detail = Some(excluded.detail.clone());
                        let host_os = crate::runtime::host_os(runtime.base());
                        entry.host_os = Some(host_os);
                        entry.host_scope = Some("local");
                        entry.host_os_wait = Some(format!(
                            "On this {} host: {}",
                            host_os.map_or("unknown", |os| os.as_str()),
                            excluded
                                .detail
                                .as_deref()
                                .unwrap_or("OS requirement is not satisfied")
                        ));
                        let evidence = follower_evidence.task_follower_evidence(task);
                        let compatible =
                            matches!(evidence.status, FollowerEvidenceStatus::CompatibleRecent);
                        entry.executor_evidence = Some(evidence);
                        if compatible {
                            // Diagnostic only: the local exclusion remains in
                            // the snapshot and no follower is declared ready.
                            entry.reason = "follower_admission_pending".to_string();
                            if !snapshot.published_resumes.contains_key(&task.id) {
                                let conflicts = hosts::follower_footprint_conflicts(
                                    runtime.base(),
                                    task,
                                    holders,
                                );
                                if !conflicts.is_empty() {
                                    let blocking_ids = conflicts
                                        .iter()
                                        .map(|conflict| conflict.blocking_task_id.as_str())
                                        .collect::<BTreeSet<_>>();
                                    let claims =
                                        claim_holders.blocking_claims(blocking_ids.iter().copied());
                                    let run_ids = blocking_ids
                                        .iter()
                                        .flat_map(|id| {
                                            claimed_by_task.get(*id).into_iter().flatten().cloned()
                                        })
                                        .chain(claims.iter().map(|claim| claim.run_id.clone()))
                                        .collect::<BTreeSet<_>>();
                                    entry.reason = "context_lock_conflict".to_string();
                                    entry.blocking_claims = Some(claims);
                                    entry.run_ids = Some(run_ids.into_iter().collect());
                                    entry.conflicts = Some(
                                        conflicts
                                            .into_iter()
                                            .map(|conflict| ReadinessConflict::Lock {
                                                requested_file: conflict.requested_selector,
                                                blocking_selector: Some(conflict.blocking_selector),
                                                locking_task_id: conflict.blocking_task_id,
                                                provenance: Some(conflict.provenance.as_str()),
                                            })
                                            .collect(),
                                    );
                                }
                            }
                        }
                        // Which registered hosts run the OS it needs, and
                        // whether each is pulling here.
                        entry.host_fleet = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| task::task_host_fleet_note(runtime.host(), task));
                    }
                    BacklogTaskExclusionReason::HostLabelsMissing => {
                        // A host carrying the labels clears it: this one once
                        // `machine.labels` declares them, or a follower that
                        // does. The detail names the labels this host lacks.
                        entry.detail = Some(excluded.detail.clone());
                        entry.placement_wait = snapshot
                            .task_lookup
                            .get(&excluded.id)
                            .and_then(|task| task_placement_wait(runtime.stored(), task));
                    }
                    // Operator work: the human crew it waits for, never
                    // `crew_not_allowed`, whatever the allowlist says.
                    BacklogTaskExclusionReason::HumanCrew => {
                        entry.crew = Some(excluded.crew.clone());
                        entry.detail = Some(excluded.detail.clone());
                    }
                    BacklogTaskExclusionReason::CrewNotAllowed | BacklogTaskExclusionReason::CrewEnvUnset => {
                        entry.detail = Some(excluded.detail.clone());
                        entry.crew = Some(excluded.crew.clone());
                        entry.allowed_crews = Some(allowlist.as_ref().map(allowed_crew_names));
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
                        entry.blocking_task_ids =
                            Some(reserved_for.into_iter().map(str::to_string).collect());
                        entry.conflicts = Some(
                            excluded
                                .conflicts
                                .iter()
                                .map(|conflict| ReadinessConflict::Reserved {
                                    requested_file: conflict.requested_file.clone(),
                                    reserved_by_task_id: conflict.locking_task_id.clone(),
                                })
                                .collect(),
                        );
                        entry.detail = Some(excluded.detail.clone());
                    }
                    BacklogTaskExclusionReason::ContextLockConflict
                    | BacklogTaskExclusionReason::GroupMemberConflict => {
                        entry.conflicts = Some(
                            excluded
                                .conflicts
                                .iter()
                                .map(|conflict| ReadinessConflict::Lock {
                                    requested_file: conflict.requested_file.clone(),
                                    blocking_selector: None,
                                    locking_task_id: conflict.locking_task_id.clone(),
                                    provenance: None,
                                })
                                .collect(),
                        );
                        entry.blocking_claims = named_claims(
                            claim_holders.blocking_claims(
                                excluded
                                    .conflicts
                                    .iter()
                                    .map(|conflict| conflict.locking_task_id.as_str()),
                            ),
                        );
                        // [ORB-14310] Present when this task reserves its
                        // surface against lower-ranked overlapping work.
                        entry.detail = excluded.detail.clone().map(Some);
                        // [ORB-25510] A proven circular wait with a red PR
                        // that holds a selector its recovery added.
                        entry.shared_base_repair =
                            snapshot.shared_base_waits.get(&excluded.id).cloned();
                    }
                }
                return entry;
            }
            if let Some(run_ids) = claimed_by_task.get(&task.id) {
                entry.reason = "claimed_by_live_child".to_string();
                entry.run_ids = Some(run_ids.clone());
            } else if let Some(detail) = leaf_load_failed.get(&task.id) {
                // The live drain will not start this task again. Eligible stays
                // false, so the task cannot take a projected slot.
                entry.reason = "leaf_load_failed".to_string();
                entry.detail = Some(Some(detail.clone()));
            } else if let Some(shutdown) = host_shutdown_holding.as_ref() {
                entry.reason = HOST_SHUTDOWN_SCHEDULED.to_string();
                entry.detail = Some(Some(shutdown.describe()));
            } else if let Some(throttle) = resource
                .throttle
                .as_ref()
                .filter(|_| !(gate == ResourceGate::LightOnly && cpu_light))
            {
                entry.reason = RESOURCE_THROTTLED.to_string();
                entry.detail = Some(Some(throttle.describe()));
            } else if admissions_stopped {
                entry.reason = "admissions_stopped".to_string();
            } else if admitted.contains(&task.id) {
                entry.eligible = true;
                entry.reason = "ready".to_string();
            } else if let Some(deferred) = selection
                .deferred_for(&task.id)
                .filter(|deferred| deferred.reason == DeferralReason::AwaitingFootprint)
            {
                // [ORB-15191] Reported ahead of capacity: the task waits for
                // its pilot whether or not a slot is free.
                entry.reason = deferred.reason.as_str().to_string();
                entry.detail = Some(deferred.detail.clone());
            } else if gate == ResourceGate::LightOnly && light_budget.remaining() == 0 {
                entry.reason = CPU_LIGHT_BUDGET_FULL.to_string();
                entry.detail = Some(Some(light_budget.full_detail()));
            } else if !examined.contains(&task.id) {
                entry.reason = "outside_candidate_pool".to_string();
            } else if let Some(deferred) = selection.deferred_for(&task.id) {
                // [ORB-11973] A slot was free and this task did not take it,
                // which is a different problem from having no slot at all.
                // [ORB-15191] A task with no footprint waiting to go alone
                // says so, with the fix.
                entry.reason = deferred.reason.as_str().to_string();
                entry.detail = deferred.detail.clone().map(Some);
                if matches!(
                    deferred.reason,
                    DeferralReason::Conflict | DeferralReason::PerfLaneBusy
                ) {
                    let blocking_task_ids = deferred.blocking_task_ids();
                    entry.blocking_claims = named_claims(
                        claim_holders
                            .blocking_claims(blocking_task_ids.iter().map(String::as_str)),
                    );
                    entry.blocking_task_ids = Some(blocking_task_ids);
                    entry.conflicts = Some(
                        deferred
                            .conflicts
                            .iter()
                            .map(|conflict| ReadinessConflict::Deferred {
                                requested_selector: conflict.requested_selector.clone(),
                                blocking_selector: conflict.blocking_selector.clone(),
                                blocking_task_id: conflict.blocking_task_id.clone(),
                                provenance: conflict.provenance.as_str(),
                            })
                            .collect(),
                    );
                }
            } else {
                entry.reason = "capacity_saturated".to_string();
                entry.active_run_ids =
                    Some(live_leaves.iter().map(|run| run.run_id.clone()).collect());
            }
            entry
        })
        .collect()
}

/// `claims`, or `None` so a wait no live claim holds reports no key.
fn named_claims(claims: Vec<BlockingClaim>) -> Option<Vec<BlockingClaim>> {
    (!claims.is_empty()).then_some(claims)
}

/// Annotate each task from the recorded admission pass without copying the
/// forecast views. The `also_task` projection uses this so it does not rebuild
/// those views a second time.
pub(super) fn annotate_readiness_task_forecasts(
    status_state: &Option<PipelineState>,
    drain_phase: &str,
    tasks: &mut [ReadinessTask],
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
    tasks: &mut [ReadinessTask],
) -> (Option<ReadinessForecast>, Option<ReadinessForecast>) {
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
        let headroom = ReadinessForecastHeadroom {
            cpu_percent: forecast
                .cpu_peak
                .as_ref()
                .and_then(|peak| peak.percent)
                .map(|peak| f64::from(settings.admit_cpu_percent) - peak),
            memory_percent: forecast
                .memory_peak
                .as_ref()
                .and_then(|peak| peak.percent)
                .map(|peak| f64::from(orbit_config::AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT) - peak),
            admit_cpu_percent: settings.admit_cpu_percent,
            admit_memory_percent: orbit_config::AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT,
        };
        // Titles come from the admission population, which omits terminal
        // tasks. Statuses also come from the registry projection the snapshot
        // already holds, so a done task the forecast still names keeps its
        // current status (`done`, not the backlog population's silence).
        let mut task_titles = BTreeMap::new();
        let mut task_statuses = BTreeMap::new();
        for id in forecast
            .admitted
            .iter()
            .map(|task| &task.task_id)
            .chain(forecast.skipped.iter().map(|task| &task.task_id))
            .chain(forecast.head.iter().map(|head| &head.task_id))
        {
            if let Some(task) = snapshot.task_lookup.get(id) {
                task_titles.insert(id.clone(), task.title.clone());
                task_statuses.insert(id.clone(), task.status.to_string());
            } else if let Some(status) = snapshot.status_by_id.get(id) {
                task_statuses.insert(id.clone(), status.to_string());
            }
        }
        ReadinessForecast {
            forecast: forecast.clone(),
            headroom,
            task_titles,
            task_statuses,
            drain_run_id: status_run_id.map(str::to_string),
            drain_live,
        }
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
    tasks: &mut [ReadinessTask],
) {
    for entry in tasks {
        let Some(task) = snapshot.task_lookup.get(&entry.task_id) else {
            continue;
        };
        let reason = entry.reason.as_str();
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
            entry.eligible = false;
            entry.reason = "provider_limit".to_string();
            entry.detail = Some(Some(format!(
                "Crew `{}` is over a provider limit on {}: {}",
                wait.crew, wait.host, wait.reading
            )));
        }
        entry.provider_limit = Some(wait);
    }
}

/// Per-task forecast annotation. Shared by the bounded listing and `also_task`,
/// which must not each rebuild the forecast views.
fn annotate_readiness_forecasts(
    admission_forecast: Option<&orbit_types::workflow::DrainAdmissionForecast>,
    drain_phase: &str,
    tasks: &mut [ReadinessTask],
) {
    let Some(forecast) = admission_forecast else {
        return;
    };
    for task in tasks {
        let skipped = forecast
            .skipped
            .iter()
            .find(|candidate| candidate.task_id == task.task_id);
        let admitted_source = match skipped {
            Some(_) => None,
            None => match forecast
                .admitted
                .iter()
                .find(|candidate| candidate.task_id == task.task_id)
            {
                Some(candidate) => Some(candidate.profile_source.clone()),
                None => continue,
            },
        };
        task.admission_forecast = Some(ReadinessTaskForecast {
            skipped: skipped.cloned(),
            mode: forecast.mode.clone(),
            forecast_at: forecast.forecast_at,
            admitted_source,
            decision: if skipped.is_some() {
                "skipped"
            } else {
                "admitted"
            },
        });
        if forecast.mode == "enforce"
            && drain_phase == "draining"
            && skipped.is_some()
            && task.reason == "ready"
        {
            task.eligible = false;
            task.reason = "gap_fit".to_string();
        }
    }
}

/// The crews `allowlist` admits, as the report names them.
pub(super) fn allowed_crew_names(allowlist: &CrewAllowlist) -> Vec<String> {
    allowlist.names().into_iter().map(str::to_string).collect()
}
