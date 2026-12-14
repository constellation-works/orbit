use orbit_common::OrbitError;
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, AdmissionOrdering, AdmissionRequest, AdmissionTaskGuidance,
    ExecutorCapability, JobRunQuery,
};
use orbit_store::{AdmissionCall, TaskCoordination};
use orbit_types::task::{NO_DRAIN_TAG, Task, TaskComment, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::{
    CLAIMED_MODE_DENIED_TOOLS, is_claimed_leaf_reachable_tool, is_claimed_owner_tool,
};
use orbit_types::workflow::JobRunState;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::run::PublishedResume;
use crate::app::task;
use crate::app::task::ci_sweep_resolution::{CiSweepResolution, repair_candidate};
use crate::app::task::pilot::PilotAdmissionHold;
use crate::app::task::standing_baseline_hold_from_history;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::recorded_task_ids;
use crate::unit::crew_pool;
use crate::unit::distributed::{
    DistributedAdmissionPort, DistributedAutoTaskPort, DistributedExperimentPort,
    owner_binary_version,
};
use crate::unit::host_label;

struct AdmissionPrepass {
    backlog: Vec<Task>,
    admission_holds: BTreeMap<String, String>,
    owner_local_carriers: BTreeSet<String>,
    history_by_task: BTreeMap<String, Vec<TaskHistoryEntry>>,
}

struct AdmissionContext<'a> {
    rt: &'a Run,
    identity: &'a AdmissionIdentity,
    request: &'a AdmissionRequest,
}

impl AdmissionContext<'_> {
    fn prepass(&self) -> Result<AdmissionPrepass, OrbitError> {
        let Self { rt, identity, .. } = *self;
        // Do this before the admission section: reconciliation writes task
        // declarations, which that section deliberately fences.
        crate::app::port::DistributedAdmission(rt).reconcile_pull_recovery_context()?;
        let live_runs = live_local_delivery_runs(rt.host())?;
        let owner_local_carriers = live_runs.keys().cloned().collect::<BTreeSet<_>>();
        let mut admission_holds = live_runs
            .into_iter()
            .map(|(task, run)| {
                (
                    task,
                    format!("live local delivery run {run} is carrying it"),
                )
            })
            .collect::<BTreeMap<_, _>>();
        for (task, runs) in crate::app::automation::active_task_pilot_preparations(rt)? {
            admission_holds.entry(task).or_insert_with(|| {
                format!(
                    "active task-pilot preparation holds it: {}",
                    runs.into_iter().collect::<Vec<_>>().join(", ")
                )
            });
        }
        // Backlog holds are read before the admission section, which stalls
        // every task write on the host [ORB-14724]. The section re-checks
        // pilot holds only for the candidate it is about to claim, from the
        // bundle it read, so one applied after this read is still honoured.
        let backlog = task::list_tasks_filtered(
            rt.stored(),
            Some(TaskStatus::Backlog),
            None,
            None,
            None,
            None,
            None,
        )?;
        let resolution = if backlog.iter().any(repair_candidate) {
            CiSweepResolution::load(rt.stored())?
        } else {
            None
        };
        // A native-host finding holds only an executor whose OS or machine
        // cannot produce the evidence, so it is judged against the requesting
        // executor.
        let machine_id = Some(identity.location().machine_id.as_str());
        let now = chrono::Utc::now();
        // Each backlog task's bundle is read at most once in this pre-pass:
        // the lazy history loader below memoizes per task and the map it
        // fills feeds the provider and baseline holds after the loop.
        let mut history_by_task: BTreeMap<String, Vec<TaskHistoryEntry>> = BTreeMap::new();
        for task in &backlog {
            if let Some(resolution) = &resolution
                && resolution
                    .archive_if_green(rt.stored(), task, None)?
                    .is_some()
            {
                continue;
            }
            self.prepass_task(
                machine_id,
                now,
                task,
                &mut admission_holds,
                &mut history_by_task,
            )?;
        }
        Ok(AdmissionPrepass {
            backlog,
            admission_holds,
            owner_local_carriers,
            history_by_task,
        })
    }

    fn prepass_task(
        &self,
        machine_id: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
        task: &Task,
        admission_holds: &mut BTreeMap<String, String>,
        history_by_task: &mut BTreeMap<String, Vec<TaskHistoryEntry>>,
    ) -> Result<(), OrbitError> {
        let Self {
            rt,
            identity,
            request,
        } = *self;
        if let Some(hold) = no_drain_pull_hold(task) {
            admission_holds.insert(task.id.clone(), hold);
            return Ok(());
        }
        // Operator work: no follower claims a human crew's task.
        if let Some(hold) = human_crew_pull_hold(rt.host(), task) {
            admission_holds.insert(task.id.clone(), hold);
            return Ok(());
        }
        let history_cache: RefCell<Option<Vec<TaskHistoryEntry>>> = RefCell::new(None);
        let load_history = || -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            if let Some(cached) = history_cache.borrow().as_ref() {
                return Ok(cached.clone());
            }
            let history = task::get_task_history(rt.stored(), &task.id)?;
            *history_cache.borrow_mut() = Some(history.clone());
            Ok(history)
        };
        if let Some(wait) = task::recovery_wait_in(rt, task, &load_history()?, now)? {
            admission_holds.insert(task.id.clone(), wait.detail());
            return Ok(());
        }
        // A task scheduled ahead is claimed by no follower until its
        // time; the first request after it may take it.
        if let Some(hold) = crate::app::task::schedule_hold_in(task, now, &load_history)? {
            admission_holds.insert(task.id.clone(), hold.detail());
            if let Some(cached) = history_cache.borrow().as_ref() {
                history_by_task.insert(task.id.clone(), cached.clone());
            }
            return Ok(());
        }
        // A task an auto-task job step minted is claimed only while its
        // step still admits it (ORB-20158).
        if let Some(hold) =
            crate::app::port::DistributedAutoTask(rt).step_bound_claim_hold(task, &load_history)
        {
            admission_holds.insert(task.id.clone(), hold);
            if let Some(cached) = history_cache.borrow().as_ref() {
                history_by_task.insert(task.id.clone(), cached.clone());
            }
            return Ok(());
        }
        let comments = task::get_task_comments(rt.stored(), &task.id)?;
        match crate::app::task::pilot::pilot_admission_hold_in(
            rt.host(),
            task,
            &comments,
            &load_history,
        )? {
            Some(PilotAdmissionHold::StaleAssessment(detail)) => {
                admission_holds.insert(task.id.clone(), detail);
            }
            Some(PilotAdmissionHold::HostOperational(hold)) => {
                crate::app::task::pilot::record_host_operational_hold(rt.host(), &task.id, &hold)?;
                admission_holds.insert(task.id.clone(), hold.detail());
            }
            Some(PilotAdmissionHold::OperatorValidation(hold)) => {
                crate::app::task::pilot::record_operator_validation_hold(
                    rt.host(),
                    &task.id,
                    &hold,
                )?;
                admission_holds.insert(task.id.clone(), hold.detail());
            }
            Some(PilotAdmissionHold::FootprintUnresolved(detail)) => {
                admission_holds.insert(task.id.clone(), detail);
            }
            Some(PilotAdmissionHold::NativeOs(hold)) => {
                if let Some(wait) = hold.wait_on(task, request.os, machine_id) {
                    admission_holds.insert(task.id.clone(), wait);
                }
            }
            _ => {}
        }
        if identity.is_remote()
            && !admission_holds.contains_key(&task.id)
            && let Some(hold) = crate::app::task::pilot::explicit_owner_host_claim_hold(
                &crate::app::task::pilot::OwnerHostClaimContext {
                    owner_machine_id: rt.stored().automation_machine_identity(),
                    workspace_owner_machine_id: rt.base().workspace_owner_machine_id(),
                    audit: &|receipt| {
                        crate::app::task::pilot::task_pilot_audit(rt.stored(), &task.id, receipt)
                    },
                },
                task,
                &comments,
                &load_history,
                machine_id,
            )?
        {
            admission_holds.insert(task.id.clone(), hold);
        }
        // A requeue preserved the owner-local publication this task's next
        // run adopts and completes. A claim carries only candidates claims
        // kept, so a claimed leaf would implement it again and open a second
        // pull request beside the published one.
        if let Some(hold) = published_resume_pull_hold(crate::app::run::published_resume(rt, task))
        {
            admission_holds.insert(task.id.clone(), hold);
            if let Some(cached) = history_cache.borrow().as_ref() {
                history_by_task.insert(task.id.clone(), cached.clone());
            }
            return Ok(());
        }
        // Exclude unsatisfiable requirements before candidate bundle reads;
        // the transaction checks newly added tasks again below.
        // Owner-local activity admission keeps its existing authority.
        if identity.is_remote()
            && let Some(why) = claimed_tool_hold(rt.base(), task)
        {
            admission_holds.entry(task.id.clone()).or_insert(why);
        }
        // [ORB-15573] A standing provider hold keeps the task from an
        // executor that would run it as an excluded crew: its own, or the
        // executor's default for a task naming none. Another executor, or
        // this owner's own draw, takes it on a crew the hold leaves.
        match load_history() {
            Ok(history) => {
                if let Some(why) =
                    pull_provider_hold(rt.base(), task, request, machine_id, &history)
                {
                    admission_holds.entry(task.id.clone()).or_insert(why);
                }
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read provider failure hold: {error}");
            }
        }
        if let Some(cached) = history_cache.borrow().as_ref() {
            history_by_task.insert(task.id.clone(), cached.clone());
        }
        Ok(())
    }

    fn validation_hold(
        &self,
        machine_id: Option<&str>,
        task: &Task,
        comments: &[TaskComment],
        history: &[TaskHistoryEntry],
    ) -> Result<Option<String>, OrbitError> {
        let Self {
            rt,
            identity,
            request,
        } = *self;
        if let Some(hold) = no_drain_pull_hold(task) {
            return Ok(Some(hold));
        }
        if task::task_close_in_progress(rt.stored(), &task.id)? {
            return Ok(Some("the operator is closing this task".into()));
        }
        // [ORB-32026] A task an Orbit upgrade refused waits while
        // that upgrade is still pending on this owner.
        if let Some(hold) =
            crate::app::task::upgrade_readmission_deferral(&rt.base().paths().global_dir, history)
        {
            return Ok(Some(hold));
        }
        // Re-read under the section: the crew may have been changed
        // to a human crew since the backlog read.
        if let Some(hold) = human_crew_pull_hold(rt.host(), task) {
            return Ok(Some(hold));
        }
        if let Some(wait) = task::recovery_wait_in(rt, task, history, chrono::Utc::now())? {
            return Ok(Some(wait.detail()));
        }
        // Re-read under the section: a `not_before` set after the
        // backlog read above still holds the candidate.
        if let Some(hold) =
            crate::app::task::schedule_hold_in(task, chrono::Utc::now(), &|| Ok(history.to_vec()))?
        {
            return Ok(Some(hold.detail()));
        }
        // Re-read under the section: the step may have expired or
        // its definition held since the backlog read.
        if let Some(hold) = crate::app::port::DistributedAutoTask(rt)
            .step_bound_claim_hold(task, &|| Ok(history.to_vec()))
        {
            return Ok(Some(hold));
        }
        if identity.is_remote()
            && let Some(why) = claimed_tool_hold(rt.base(), task)
        {
            return Ok(Some(why));
        }
        let hold = match crate::app::task::pilot::pilot_admission_hold_in(
            rt.host(),
            task,
            comments,
            &|| Ok(history.to_vec()),
        )? {
            Some(PilotAdmissionHold::StaleAssessment(detail)) => Some(detail),
            Some(PilotAdmissionHold::HostOperational(hold)) => Some(hold.detail()),
            Some(PilotAdmissionHold::OperatorValidation(hold)) => Some(hold.detail()),
            Some(PilotAdmissionHold::FootprintUnresolved(detail)) => Some(detail),
            Some(PilotAdmissionHold::NativeOs(hold)) => hold.wait_on(task, request.os, machine_id),
            _ => None,
        };
        if hold.is_some() || !identity.is_remote() {
            return Ok(hold);
        }
        crate::app::task::pilot::explicit_owner_host_claim_hold(
            &crate::app::task::pilot::OwnerHostClaimContext {
                owner_machine_id: rt.stored().automation_machine_identity(),
                workspace_owner_machine_id: rt.base().workspace_owner_machine_id(),
                audit: &|receipt| {
                    crate::app::task::pilot::task_pilot_audit(rt.stored(), &task.id, receipt)
                },
            },
            task,
            comments,
            &|| Ok(history.to_vec()),
            machine_id,
        )
    }
}

/// Explicit owner maintenance used by `doctor admission-receipts --compact`.
/// Retains full receipts for unsettled claims and permanent tombstones for
/// compacted requests; claim-mutation pruning remains independent.
pub fn compact_admission_receipts(
    rt: &Stored,
) -> Result<orbit_store::contract::AdmissionReceiptMaintenance, OrbitError> {
    crate::unit::distributed::contract::ensure_distributed_owner_workspace(rt)?;
    super::identity::admission_claims(rt)?.compact_admission_receipts()
}

/// One admission on this owner's commit boundary. Shared by the routed
/// tool above and the owner-local drain adapter, so both reach the same
/// transaction with the same owner version and repository roots.
pub(crate) fn admit_pull_request(
    rt: &Run,
    claims: &TaskCoordination,
    identity: &AdmissionIdentity,
    request: &AdmissionRequest,
) -> Result<AdmissionLookup, OrbitError> {
    let context = AdmissionContext {
        rt,
        identity,
        request,
    };
    let AdmissionPrepass {
        backlog,
        admission_holds,
        owner_local_carriers,
        history_by_task,
    } = context.prepass()?;
    let machine_id = Some(identity.location().machine_id.as_str());
    // Match local dispatch's expiry boost and its best-effort fallback:
    // unreadable deadlines affect ordering, never admission eligibility.
    let expiring_tasks = match crate::app::automation::expiring_frozen_batch_tasks(
        rt.stored(),
        chrono::Utc::now(),
    ) {
        Ok(expiring) => expiring.into_keys().collect(),
        Err(error) => {
            tracing::warn!(
                "could not read frozen batch deadlines; pull backlog keeps its ordinary order: {error}"
            );
            Default::default()
        }
    };
    // The owner's own repair pull takes a stopped landing's repair and
    // nothing from the backlog, which its local drain admits through the
    // owner wave [ORB-17303].
    let repairs_only = crate::unit::distributed::owner_repair::is_owner_repair_pull(
        rt.stored(),
        identity,
        request,
    )?;
    // [ORB-17304] The backlog is ordered against the live executor
    // census, the requester declaring itself by this request.
    let census = (!repairs_only)
        .then(|| {
            crate::app::port::DistributedAdmission(rt).pull_requester_census(
                &identity.location().machine_id,
                ExecutorCapability::of_request(request),
            )
        })
        .flatten();
    #[cfg(feature = "test-support")]
    crate::unit::distributed::admission_checkpoint::notify();
    claims.admit_task(AdmissionCall {
        identity,
        request,
        ordering: &AdmissionOrdering {
            affinity: orbit_types::task::ADMISSION_AFFINITY,
            census,
            expiring_tasks,
            gates: Some(crate::unit::distributed::contract::owner_validation_gates(
                rt.base(),
            )),
            tag_instructions: Some(crate::unit::tag_instruction::captured_tag_instructions(
                rt.base(),
                &request.ship,
            )),
            executor_host_os: rt.host().executor_host_os_limits()?,
            tag_label_requirements: rt.base().tag_label_requirements().clone(),
            repairs_only,
            crew_pools: crew_pool::dispatch_crew_pools(rt.host()),
            honor_owner_local_perf_lane: requester_honors_owner_local_perf_lane(
                rt.stored(),
                identity,
            ),
            owner_local_carriers,
        },
        owner_version: owner_binary_version(),
        repo_root: &rt.base().paths().repo_root,
        orbit_dir: &crate::runtime::data_root(rt.base()),
        admission_holds: &admission_holds,
        held: &baseline_held_tasks(rt.stored(), &backlog, &history_by_task),
        validation_hold: &|task, comments, history| {
            context.validation_hold(machine_id, task, comments, history)
        },
        effective_task: Some(&|task: &Task| crew_pool::fresh_claim_crew_task(rt, task, request)),
        guidance_capture: Some(&|task: &Task| {
            Ok(AdmissionTaskGuidance {
                experiments: crate::app::port::DistributedExperiment(rt.host())
                    .capture_pull_experiments(task, &request.ship)?,
                artifacts: Vec::new(),
            })
        }),
    })
}

/// The requester is this owner host, so owner-local perf work holds its lane.
/// A remote follower is a different machine: its pulls see only claims on
/// that machine.
fn requester_honors_owner_local_perf_lane(rt: &Stored, identity: &AdmissionIdentity) -> bool {
    if !identity.is_remote() {
        return true;
    }
    let machine = identity.location().machine_id.as_str();
    rt.automation_machine_identity() == Some(machine)
        || rt.base().workspace_owner_machine_id() == Some(machine)
}

/// Why a standing provider hold keeps `task` from the executor `request`
/// comes from, or `None` when the crew it would run as is not excluded.
/// [ORB-16379] The hold is read as the executor's `machine` sees it: an
/// unavailable hold placed on another host excludes there only the crews
/// it carries from an earlier standing hold.
/// From history the caller already read, so the pre-pass does not
/// read the task's bundle again for this hold.
fn pull_provider_hold(
    rt: &Base,
    task: &Task,
    request: &AdmissionRequest,
    machine: Option<&str>,
    history: &[TaskHistoryEntry],
) -> Option<String> {
    let hold = rt.provider_hold_on_from_history(task, history, machine)?;
    pull_provider_hold_detail(task, request, hold)
}

fn pull_provider_hold_detail(
    task: &Task,
    request: &AdmissionRequest,
    hold: orbit_types::workflow::ProviderFailureHold,
) -> Option<String> {
    let crew = task
        .crew
        .as_deref()
        .map(str::trim)
        .filter(|crew| !crew.is_empty())
        .or_else(|| request.crews.as_ref()?.default_crew.as_deref())?;
    hold.excludes(crew).then(|| {
        format!(
            "provider hold: run {} ended with {} on {}, so crews {} are excluded until {}; \
                 this executor would run it as `{crew}`",
            hold.run_id,
            hold.class.as_str(),
            hold.provider.as_deref().unwrap_or("its provider"),
            hold.excluded_crews.join(", "),
            hold.not_before.to_rfc3339()
        )
    })
}

/// Each `backlog` task a red base still holds, mapped to why
/// [ORB-14258]. Only the clock tick's recorded verdicts are read, so no
/// Git or validation command runs on pull admission [ORB-14739]; a hold
/// that lifts a moment late only defers the task to the next request.
/// Reuses histories the pre-pass already read; a task absent from
/// `histories` is read here, once.
fn baseline_held_tasks(
    rt: &Stored,
    backlog: &[Task],
    histories: &BTreeMap<String, Vec<TaskHistoryEntry>>,
) -> BTreeMap<String, String> {
    let mut held = BTreeMap::new();
    for task in backlog {
        match histories.get(&task.id).map_or_else(
            || task::standing_baseline_hold(rt, task),
            |history| Ok(standing_baseline_hold_from_history(task, history)),
        ) {
            Ok(Some(why)) => {
                held.insert(task.id.clone(), why);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read baseline red hold: {error}");
            }
        }
    }
    held
}

/// Each task a live run on this owner holds the delivery slot of, mapped
/// to that run [ORB-13918].
///
/// A local drain admits a task by dispatching a wrapper and gate that
/// carry it in `input.task_ids`; the task stays `backlog`, and reserves
/// nothing, until the gate gets its context locks. Those runs are the only
/// record of the admission, so pull admission reads them — the same
/// `spec.task_delivery` holders `orbit run ship` refuses a duplicate
/// against — rather than handing the task to a follower as well.
fn live_local_delivery_runs(rt: &Host) -> Result<BTreeMap<String, String>, OrbitError> {
    let delivery_jobs = crate::app::run::task_delivery_job_ids(rt)?;
    let jobs = rt.stored().stores().jobs();
    let mut runs = jobs.list_job_runs_filtered(&JobRunQuery {
        active_only: true,
        include_steps: false,
        ..JobRunQuery::default()
    })?;
    // `active_only` intentionally means pending/running across the store
    // API. Retrying is also a live run state, so include it separately
    // while the runner sleeps between attempts.
    runs.extend(jobs.list_job_runs_filtered(&JobRunQuery {
        state: Some(JobRunState::Retrying),
        include_steps: false,
        ..JobRunQuery::default()
    })?);
    let mut carried = BTreeMap::new();
    for run in runs
        .into_iter()
        .filter(|run| delivery_jobs.contains(&run.job_id))
    {
        let task_ids = run
            .input
            .as_ref()
            .map(recorded_task_ids)
            .unwrap_or_default();
        for task_id in task_ids {
            carried
                .entry(task_id.to_string())
                .or_insert_with(|| run.run_id.clone());
        }
    }
    Ok(carried)
}

/// The pull hold for a task whose next run resumes the owner-local
/// publication a requeue preserved (`resume`, read by
/// `crate::app::run::published_resume`): only
/// the owner's own run adopts that branch and pull request. A record that
/// cannot be read holds the task too, since claiming it could duplicate the
/// published pull request; the owner's run refuses what it cannot
/// authenticate.
fn published_resume_pull_hold(
    resume: Result<Option<PublishedResume>, OrbitError>,
) -> Option<String> {
    match resume {
        Ok(None) => None,
        Ok(Some(resume)) => Some(format!(
            "published_resume: the next owner-local run adopts and completes pull request {} \
             that run {} published; a claim would open a second one",
            resume
                .pull_request
                .as_deref()
                .map_or_else(|| "(unrecorded)".to_string(), |pr| format!("#{pr}")),
            resume.source_run_id
        )),
        Err(error) => Some(format!(
            "published_resume: its preserved publication could not be read ({error}); the \
             owner-local run decides it"
        )),
    }
}

/// The pull hold for a task assigned to a human crew: operator work no
/// follower or owner pull claims, matching the local `human_crew` exclusion.
/// The pull hold for a task tagged `no-drain`: no follower claims it.
fn no_drain_pull_hold(task: &Task) -> Option<String> {
    task.tags.iter().any(|tag| tag == NO_DRAIN_TAG).then(|| {
        format!("{NO_DRAIN_TAG}: tagged `{NO_DRAIN_TAG}`; no automatic drain or follower admits it")
    })
}

fn human_crew_pull_hold(runtime: &Host, task: &Task) -> Option<String> {
    let human = runtime.human_crew(task.crew.as_deref())?;
    Some(format!(
        "human_crew: assigned to human crew `{}`; operator work no drain claims",
        human.name
    ))
}

/// A grant pins execution to the owner, intersected with its required labels.
/// Ungranted tasks keep the claimed implementer's existing restrictions.
fn claimed_tool_hold(runtime: &crate::runtime::Base, task: &Task) -> Option<String> {
    if let Some(grant) = host_label::granted_tools_owner_hold(task) {
        return Some(
            crate::unit::host_label::task_host_labels_wait(runtime, task).unwrap_or(grant),
        );
    }
    claimed_required_tool_hold(task)
}

/// A remote claimed implementer's restrictions, using the same deny set as
/// the engine and the same closed bridge as dispatch. Reachability is
/// [`is_claimed_leaf_reachable_tool`], derived from the claimed-owner list
/// the leaf-side refusal uses: workspace search and listing cross that
/// bridge, while every other owner workspace tool — coordination or not,
/// such as the codebase analytics a leaf's sandboxed owner route refuses
/// as `owner_route_unavailable` — cannot reach a remote leaf, so the task
/// stays in the backlog for the owner.
fn claimed_required_tool_hold(task: &Task) -> Option<String> {
    task.required_tools.iter().find_map(|tool| {
        let restriction = if CLAIMED_MODE_DENIED_TOOLS.contains(&tool.as_str()) {
            "denied in claimed mode; the implementer returns task state through its output"
        } else if is_claimed_leaf_reachable_tool(tool) {
            return None;
        } else if crate::runtime::is_coordination_tool(tool) && !is_claimed_owner_tool(tool) {
            "owner coordination outside the closed claimed-owner bridge"
        } else {
            "owner-only outside the closed claimed-owner bridge"
        };
        Some(format!("required tool `{tool}` is {restriction}"))
    })
}
