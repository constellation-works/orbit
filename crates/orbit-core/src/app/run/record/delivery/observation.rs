use orbit_common::OrbitError;
use orbit_engine::activity_job::V2ActivityCatalog;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::{
    ActivityV2Spec, CommitObservation, DeliveryEvidenceGap, JobRun, JobV2, JobV2Step,
    JobV2StepBody, PipelineState, RUN_DELIVERY_SCHEMA_VERSION, RunDeliveryObservation, TargetStep,
};
use serde_json::Value;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use super::checkpoint::{
    Checkpoint, bounded_id, checkpoint, commit_gap, executed_step, inherited_checkpoint_matches,
    run_task_ids, state_belongs_to,
};
use super::parsing::{observe_commit, observe_landing, parse_commit_output, summarize};
use crate::OrbitRuntime;
use crate::app::run::JobAutomationPort;
use crate::app::run::V2JobNameCache;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Stored;

pub(super) const COMMIT_ACTIVITY: &str = "git_commit";

pub(super) const PR_LANDING_ACTIVITY: &str = "pr_complete";

pub(super) const LOCAL_LANDING_ACTIVITY: &str = "git_merge";

/// Longest run or task id this read accepts.
pub(super) const MAX_ID_LEN: usize = 128;

/// Only parent links are read; no sibling or broad-history search.
pub(super) const MAX_ANCESTOR_HOPS: usize = 64;

/// Longest PR number accepted from a checkpoint.
pub(super) const MAX_PR_NUMBER_DIGITS: usize = 12;

/// Maximum characters retained in a one-line repository unavailability reason.
const MAX_REPOSITORY_UNAVAILABLE_CHARS: usize = 240;

#[cfg(feature = "test-support")]
thread_local! {
    static DELIVERY_REPOSITORY_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One top-level host step the observation reads, located in the job
/// definition rather than guessed from a step index.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DeliveryStep {
    pub(crate) id: String,
    pub(crate) index: u32,
    pub(crate) activity: &'static str,
    definition: JobV2Step,
}

/// The delivery-relevant steps of one job definition.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DeliveryJobShape {
    pub(crate) commit: Option<DeliveryStep>,
    pub(crate) landings: Vec<DeliveryStep>,
}

impl DeliveryJobShape {
    /// Only resolved catalog targets whose spec is the deterministic host
    /// action count: an agent activity that happens to be named like one is
    /// not host evidence.
    pub(crate) fn from_job(job: &JobV2) -> Self {
        let mut shape = Self::default();
        for (index, step) in job.steps.iter().enumerate() {
            let Ok(index) = u32::try_from(index) else {
                break;
            };
            let Some(activity) = host_activity(step) else {
                continue;
            };
            let step = DeliveryStep {
                id: step.id.clone(),
                index,
                activity,
                definition: step.clone(),
            };
            if activity == COMMIT_ACTIVITY {
                if shape.commit.is_none() {
                    shape.commit = Some(step);
                }
            } else {
                shape.landings.push(step);
            }
        }
        shape
    }
}

/// The catalogs one observation resolves definitions from, each parsed at
/// most once however many runs it reads.
#[derive(Default)]
pub(super) struct DeliveryDefinitions {
    jobs: V2JobNameCache,
    activities: OnceCell<Option<V2ActivityCatalog>>,
}

/// Run and job ids by submitted task, newest run first.
pub(super) type RunsByTask = HashMap<String, Vec<(String, String)>>;

/// What a codebase scan reuses across the delivery observations it makes:
/// the repository identity, this workspace's runs indexed by submitted task,
/// and the definitions those runs resolve. Each is read once, on the first
/// observation that needs it.
#[derive(Default)]
pub(crate) struct CodebaseDeliveryScan {
    repository: OnceCell<Result<String, String>>,
    runs: OnceCell<Result<RunsByTask, String>>,
    definitions: DeliveryDefinitions,
}

/// Observe what one task-delivery run committed and landed for one task
/// of this workspace. Read-only: the run is read as stored, without the
/// stale-run reconciliation an operator read performs.
pub fn observe_run_delivery(
    rt: &OrbitRuntime,
    run_id: &str,
    task_id: &str,
) -> Result<RunDeliveryObservation, OrbitError> {
    let task_id = bounded_id(task_id, "task_id")?;
    let task = task::get_task(rt.stored(), task_id)?;
    observe_run_delivery_for_task(rt, run_id, &task)
}

/// [`observe_run_delivery`] when the caller already holds `task`.
pub(crate) fn observe_run_delivery_for_task(
    rt: &OrbitRuntime,
    run_id: &str,
    task: &orbit_types::task::Task,
) -> Result<RunDeliveryObservation, OrbitError> {
    let run_id = bounded_id(run_id, "run_id")?;
    let run = crate::app::run::show_job_run_observed(rt.stored(), run_id)?;
    if !run_task_ids(&run).contains(&task.id.as_str()) {
        return Err(OrbitError::InvalidInput(format!(
            "run '{run_id}' did not deliver task '{}' in this workspace",
            task.id
        )));
    }
    project_stored_delivery(
        rt.host(),
        &run,
        &task.id,
        || delivery_repository(rt),
        &DeliveryDefinitions::default(),
    )
}

/// [ORB-14661] Observe what a claimed leaf run committed and landed for
/// its claimed task, from this executor's own record of the leaf. The
/// claimed task lives in its owner's store, never this one, so ownership
/// is the durable admission binding the leaf to the claim on that task,
/// already authorized by the caller, in place of the task-store lookup
/// [`observe_run_delivery`] makes. The owner holds no record of the
/// leaf, so only this side can answer for it.
pub(crate) fn observe_claimed_leaf_delivery(
    rt: &OrbitRuntime,
    leaf: &crate::app::run::ClaimedLeaf,
) -> Result<RunDeliveryObservation, OrbitError> {
    let run_id = leaf.binding.bound_run_id.as_str();
    let task_id = leaf.claim.task_id.as_str();
    let run = crate::app::run::show_job_run_observed(rt.stored(), run_id)?;
    if !run_task_ids(&run).contains(&task_id) {
        return Err(OrbitError::InvalidInput(format!(
            "run '{run_id}' did not deliver its claimed task"
        )));
    }
    project_stored_delivery(
        rt.host(),
        &run,
        task_id,
        || delivery_repository(rt),
        &DeliveryDefinitions::default(),
    )
}

/// The observation of `run` for `task_id`, whose ownership the caller
/// has already established.
pub(super) fn project_stored_delivery(
    rt: &Host,
    run: &JobRun,
    task_id: &str,
    repository: impl FnOnce() -> Result<String, String>,
    definitions: &DeliveryDefinitions,
) -> Result<RunDeliveryObservation, OrbitError> {
    let run_id = run.run_id.as_str();
    let shape = delivery_shape(rt, run, definitions)?;
    let state = crate::app::run::read_run_state(rt.stored(), run_id)?;
    let (repository, repository_unavailable) = match repository() {
        Ok(identity) => (Some(identity), None),
        Err(reason) => (None, Some(reason)),
    };
    let executed = shape
        .as_ref()
        .map(|shape| super::execution::delivery_execution_records(rt.stored(), run, shape));
    let commit = match &executed {
        Some(Err(gap)) => commit_gap(*gap, shape.as_ref().and_then(|shape| shape.commit.as_ref())),
        _ => observe_stored_commit(
            rt,
            executed
                .as_ref()
                .and_then(|run| run.as_ref().ok())
                .unwrap_or(run),
            state.as_ref(),
            shape.as_ref(),
            task_id,
            definitions,
        ),
    };
    let landing = observe_landing(
        executed
            .as_ref()
            .and_then(|run| run.as_ref().ok())
            .unwrap_or(run),
        state.as_ref(),
        shape.as_ref(),
        &commit,
    );
    let delivery_status = summarize(run.state, &commit, &landing);
    Ok(RunDeliveryObservation {
        schema_version: RUN_DELIVERY_SCHEMA_VERSION,
        workspace_id: rt.base().workspace_id()?,
        repository,
        repository_unavailable,
        task_id: task_id.to_string(),
        run_id: run.run_id.clone(),
        job_id: run.job_id.clone(),
        run_state: run.state,
        run_finished_at: run.finished_at,
        delivery_status,
        commit,
        landing,
    })
}

/// Resolve catalog refs exactly as execution does, using the pinned
/// definition where one exists. An unresolved or non-host action never
/// authenticates a checkpoint.
pub(super) fn delivery_shape(
    rt: &Host,
    run: &JobRun,
    definitions: &DeliveryDefinitions,
) -> Result<Option<DeliveryJobShape>, OrbitError> {
    let Some(mut job) = run_definition(rt, &run.run_id, &run.job_id, definitions)? else {
        return Ok(None);
    };
    if !job.holds_task_delivery() {
        return Err(OrbitError::InvalidInput(format!(
            "run '{}' is not a task delivery run",
            run.run_id
        )));
    }
    let activities = definitions
        .activities
        .get_or_init(|| rt.v2_activity_catalog().ok());
    Ok(activities.as_ref().and_then(|catalog| {
        orbit_engine::resolve_job_catalog_refs_for_execution(&mut job, catalog).ok()?;
        Some(DeliveryJobShape::from_job(&job))
    }))
}

/// The definition [`crate::app::run::resolve_run_definition`] resolves for a run:
/// its pinned snapshot, else the catalog job it names. `Ok(None)` when
/// the run has no snapshot and the catalog does not name the job.
///
/// A present snapshot that cannot be read or parsed is that error, not
/// `Ok(None)`. Dropping it would make the run look like it had no
/// definition, and a task whose only delivery is that run would then
/// look like a task with no recorded delivery.
pub(super) fn run_definition(
    rt: &Host,
    run_id: &str,
    job_id: &str,
    definitions: &DeliveryDefinitions,
) -> Result<Option<JobV2>, OrbitError> {
    match crate::app::run::read_run_definition_snapshot(rt.base(), run_id)? {
        Some((job, _)) => Ok(Some(job)),
        None => Ok(crate::app::run::v2_job_by_name_cached(
            rt,
            &definitions.jobs,
            job_id,
        )),
    }
}

pub(super) fn observe_stored_commit(
    rt: &Host,
    run: &JobRun,
    state: Option<&PipelineState>,
    shape: Option<&DeliveryJobShape>,
    task_id: &str,
    definitions: &DeliveryDefinitions,
) -> CommitObservation {
    let ordinary = observe_commit(run, state, shape, task_id);
    let (Some(state), Some(step)) = (state, shape.and_then(|shape| shape.commit.as_ref())) else {
        return ordinary;
    };
    if !state_belongs_to(state, run) {
        return commit_gap(DeliveryEvidenceGap::OwnershipMismatch, Some(step));
    }
    let Checkpoint::Recorded(output) = checkpoint(state, step) else {
        return ordinary;
    };
    let owner = output.get("job_run_id").and_then(Value::as_str);
    // Older checkpoints omit the owner. When a retry has no executed
    // commit record, authenticate its producer rather than attributing the
    // copied bytes (and a tail-local record's timestamp) to the retry.
    let inherited = owner.is_some_and(|id| id != run.run_id.as_str())
        || (run.retry_source_run_id.is_some() && !executed_step(run, step));
    if !inherited {
        return ordinary;
    }
    match inherited_commit(rt, run, state, step, output, task_id, definitions) {
        Ok(commit) => commit,
        Err(gap) => commit_gap(gap, Some(step)),
    }
}

/// Authenticate every parent link all the way to the root, even after
/// finding the producer, so a cycle or truncated lineage cannot hide
/// behind a matching checkpoint. Only the copied prefix through the
/// producer must contain identical checkpoint bytes.
pub(super) fn inherited_commit(
    rt: &Host,
    run: &JobRun,
    current_state: &PipelineState,
    step: &DeliveryStep,
    output: &Value,
    task_id: &str,
    definitions: &DeliveryDefinitions,
) -> Result<CommitObservation, DeliveryEvidenceGap> {
    if !inherited_checkpoint_matches(current_state, step, output) {
        return Err(DeliveryEvidenceGap::CheckpointInconsistent);
    }
    let mut seen = HashSet::from([run.run_id.clone()]);
    let mut cursor = run.retry_source_run_id.clone();
    let mut producer = None;
    let mut hops = 0;
    while let Some(parent_id) = cursor {
        if hops >= MAX_ANCESTOR_HOPS
            || bounded_id(&parent_id, "run_id").is_err()
            || !seen.insert(parent_id.clone())
        {
            return Err(DeliveryEvidenceGap::OwnershipMismatch);
        }
        hops += 1;
        // This query is scoped by the answering runtime's workspace.
        let parent = crate::app::run::show_job_run_observed(rt.stored(), &parent_id)
            .map_err(|_| DeliveryEvidenceGap::OwnershipMismatch)?;
        if parent.job_id != run.job_id || !run_task_ids(&parent).contains(&task_id) {
            return Err(DeliveryEvidenceGap::OwnershipMismatch);
        }
        let shape = delivery_shape(rt, &parent, definitions)
            .ok()
            .flatten()
            .ok_or(DeliveryEvidenceGap::JobDefinitionUnavailable)?;
        if shape.commit.as_ref() != Some(step) {
            return Err(DeliveryEvidenceGap::CheckpointInconsistent);
        }
        let parent = super::execution::delivery_execution_records(rt.stored(), &parent, &shape)?;
        let state = crate::app::run::read_run_state(rt.stored(), &parent_id)
            .ok()
            .flatten()
            .ok_or(DeliveryEvidenceGap::StateMissing)?;
        if !state_belongs_to(&state, &parent) {
            return Err(DeliveryEvidenceGap::OwnershipMismatch);
        }
        if producer.is_none() {
            if !inherited_checkpoint_matches(&state, step, output) {
                return Err(DeliveryEvidenceGap::CheckpointInconsistent);
            }
            if executed_step(&parent, step) {
                // The producer's recognized host contract checks both task
                // and run ownership. An ancestor merely named in input is
                // insufficient, even if the retry claims success.
                parse_commit_output(output, &parent.run_id, task_id)?;
                producer = Some(observe_commit(&parent, Some(&state), Some(&shape), task_id));
            }
        }
        cursor = parent.retry_source_run_id;
    }
    producer.ok_or(DeliveryEvidenceGap::OwnershipMismatch)
}

/// Observe what a delivery run committed and landed for one task: the
/// named run, or, when none is named, the newest task-delivery run this
/// workspace recorded with the task among its submitted `task_ids`.
///
/// The run is chosen from the same evidence the observation checks — the
/// run's own submitted input and a job that holds task delivery — so the
/// default never picks a run the explicit form would refuse.
pub fn observe_task_delivery(
    rt: &OrbitRuntime,
    task_id: &str,
    run_id: Option<&str>,
) -> Result<RunDeliveryObservation, OrbitError> {
    if let Some(run_id) = run_id {
        return observe_run_delivery(rt, run_id, task_id);
    }
    let (task_id, observation) = find_task_delivery_with_task_id(rt, task_id)?;
    observation.ok_or_else(|| no_task_delivery_run(&task_id))
}

/// Find this workspace's latest delivery observation for one task, if a
/// delivery run was submitted with it.
pub(crate) fn find_task_delivery(
    rt: &OrbitRuntime,
    task_id: &str,
) -> Result<Option<RunDeliveryObservation>, OrbitError> {
    find_task_delivery_with_task_id(rt, task_id).map(|(_, observation)| observation)
}

fn find_task_delivery_with_task_id(
    rt: &OrbitRuntime,
    task_id: &str,
) -> Result<(String, Option<RunDeliveryObservation>), OrbitError> {
    let task_id = bounded_id(task_id, "task_id")?;
    let task = task::get_task(rt.stored(), task_id)?;
    // Filter submitted task bindings before hydrating run inputs, newest
    // first. No global cap: newer non-delivery jobs must not hide the
    // latest delivery run. Steps are not needed to choose the run.
    let runs = crate::app::run::record::query::list_job_runs_filtered_backend(
        rt.stored(),
        &JobRunQuery {
            task_id: Some(task.id.clone()),
            include_steps: false,
            ..JobRunQuery::default()
        },
    )?;
    let run_id = latest_delivery_run_id(
        rt.host(),
        runs.iter()
            .filter(|run| run_task_ids(run).contains(&task.id.as_str()))
            .map(|run| (run.run_id.as_str(), run.job_id.as_str())),
        &DeliveryDefinitions::default(),
    )?;
    let Some(run_id) = run_id else {
        return Ok((task.id, None));
    };
    let task_id = task.id;
    let observation = observe_run_delivery(rt, &run_id, &task_id)?;
    Ok((task_id, Some(observation)))
}

/// [`observe_task_delivery`] for one task of a codebase scan, which
/// read `task_id` from this workspace's own task listing: that listing
/// establishes the task's ownership, so the task is not read again. The
/// run is still read, and must name the task, before any evidence is.
/// Everything `scan` holds is resolved once across the scan, including
/// a failed resolution.
pub(crate) fn observe_codebase_task_delivery(
    rt: &OrbitRuntime,
    task_id: &str,
    scan: &CodebaseDeliveryScan,
) -> Result<RunDeliveryObservation, OrbitError> {
    tracing::debug!(task_id, codebase_delivery_observation = true);
    let task_id = bounded_id(task_id, "task_id")?;
    let runs = scan
        .runs
        .get_or_init(|| delivery_runs_by_task(rt.stored()).map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| OrbitError::Store(error.clone()))?;
    let run_id = latest_delivery_run_id(
        rt.host(),
        runs.get(task_id)
            .into_iter()
            .flatten()
            .map(|(run_id, job_id)| (run_id.as_str(), job_id.as_str())),
        &scan.definitions,
    )?
    .ok_or_else(|| no_task_delivery_run(task_id))?;
    let run = crate::app::run::show_job_run_observed(rt.stored(), &run_id)?;
    if !run_task_ids(&run).contains(&task_id) {
        return Err(OrbitError::InvalidInput(format!(
            "run '{run_id}' did not deliver task '{task_id}' in this workspace"
        )));
    }
    project_stored_delivery(
        rt.host(),
        &run,
        task_id,
        || {
            scan.repository
                .get_or_init(|| delivery_repository(rt))
                .clone()
        },
        &scan.definitions,
    )
}

/// Every run of this workspace by the tasks it was submitted with, newest
/// first, from one listing without steps.
pub(super) fn delivery_runs_by_task(rt: &Stored) -> Result<RunsByTask, OrbitError> {
    let mut by_task = RunsByTask::new();
    let runs = crate::app::run::record::query::list_job_runs_filtered_backend(
        rt,
        &JobRunQuery {
            include_steps: false,
            ..JobRunQuery::default()
        },
    )?;
    for run in &runs {
        for task_id in run_task_ids(run).into_iter().collect::<HashSet<_>>() {
            by_task
                .entry(task_id.to_string())
                .or_default()
                .push((run.run_id.clone(), run.job_id.clone()));
        }
    }
    Ok(by_task)
}

#[cfg(feature = "test-support")]
pub(crate) fn delivery_repository_reads() -> u64 {
    DELIVERY_REPOSITORY_READS.with(std::cell::Cell::get)
}

#[cfg(feature = "test-support")]
pub(crate) fn add_delivery_repository_reads(delta: u64) {
    if delta > 0 {
        DELIVERY_REPOSITORY_READS.with(|reads| reads.set(reads.get().saturating_add(delta)));
    }
}

pub(super) fn delivery_repository(rt: &OrbitRuntime) -> Result<String, String> {
    rt.delivery_repository
        .get_or_init(|| {
            #[cfg(feature = "test-support")]
            DELIVERY_REPOSITORY_READS.with(|reads| reads.set(reads.get() + 1));

            crate::app::port::JobAutomation(rt)
                .source_repository()
                .map_err(|error| one_line_unavailable_reason(&error.to_string()))
        })
        .clone()
}

fn one_line_unavailable_reason(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("repository identity unavailable");
    if line.chars().count() <= MAX_REPOSITORY_UNAVAILABLE_CHARS {
        return line.to_string();
    }
    let cut: String = line
        .chars()
        .take(MAX_REPOSITORY_UNAVAILABLE_CHARS - 1)
        .collect();
    format!("{}…", cut.trim_end())
}

/// The first of `runs`, the task's runs newest first as `(run_id,
/// job_id)`, whose definition holds task delivery. A direct-path run
/// judges its own pinned snapshot; catalog-backed runs of one job share
/// the catalog's verdict.
///
/// A pinned snapshot that cannot be read or parsed fails this lookup.
/// Skipping that run would report no delivery, which is the answer for
/// a task that was never submitted by one.
pub(super) fn latest_delivery_run_id<'a>(
    rt: &Host,
    runs: impl Iterator<Item = (&'a str, &'a str)>,
    definitions: &DeliveryDefinitions,
) -> Result<Option<String>, OrbitError> {
    for (run_id, job_id) in runs {
        if run_definition(rt, run_id, job_id, definitions)?
            .is_some_and(|job| job.holds_task_delivery())
        {
            return Ok(Some(run_id.to_string()));
        }
    }
    Ok(None)
}

pub(super) fn host_activity(step: &JobV2Step) -> Option<&'static str> {
    let JobV2StepBody::Target(TargetStep {
        spec: ActivityV2Spec::Deterministic(spec),
        activity_name: Some(name),
        ..
    }) = &step.body
    else {
        return None;
    };
    [COMMIT_ACTIVITY, PR_LANDING_ACTIVITY, LOCAL_LANDING_ACTIVITY]
        .into_iter()
        .find(|activity| name == activity && spec.action == *activity)
}

fn no_task_delivery_run(task_id: &str) -> OrbitError {
    OrbitError::TaskDeliveryUnavailable(task_id.to_string())
}
