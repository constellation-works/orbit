//! Bounded authoritative run lineage and current task-intent evidence.

use chrono::{DateTime, Utc};
use orbit_automation::members::incidents::{IncidentFacts, incident_key};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::TaskCandidates;
use orbit_types::task::{Task, TaskEnvelopeV2, TaskStatus};
use orbit_types::workflow::{JobRun, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::task::blocked_by_failed_run;
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::run::show_job_run;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) type IncidentMembers = BTreeMap<String, Vec<String>>;

struct Diagnosis {
    workspace: String,
    episode: String,
    cause: Option<String>,
    failure: bool,
    recovery_settled: bool,
    coupled: bool,
    cancelled: bool,
    evidence: Value,
}

impl Diagnosis {
    fn facts(&self) -> IncidentFacts {
        IncidentFacts {
            workspace: self.workspace.clone(),
            episode: Some(self.episode.clone()),
            cause: self.cause.clone(),
            failure: self.failure,
            recovery_settled: self.recovery_settled,
            current_failure_coupling: self.coupled,
            cancellation: self.cancelled,
        }
    }
}

/// Bounded reuse of incident inventory work for one `Host` evaluation.
///
/// Lifetime: one `members::evaluate` call. `Host::observe` may populate the
/// session; `Host::admission` reuses that snapshot only after a freshness
/// check against current blocked-task identities, related-run owner/state,
/// retry children, child-dispatch tokens, and live liveness probes. Liveness
/// is never cached by run ID across a changed owner/state observation. A
/// failed freshness check rebuilds. Candidate fingerprint `observe` stays a
/// fresh read so `material_changed` does not depend on the session.
#[derive(Clone, Debug, Default)]
pub(crate) struct IncidentSession {
    cached: Option<IncidentMembers>,
    freshness: Option<FreshnessSnapshot>,
    building: FreshnessSnapshot,
    recording: bool,
}

impl IncidentSession {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn inventory(&mut self, runtime: &Run) -> Result<IncidentMembers, AutomationError> {
        if let Some(cached) = self.cached.clone()
            && self.fresh(runtime.stored())?
        {
            return Ok(cached);
        }

        let built = self.rebuild(runtime)?;
        self.cached = Some(built.clone());
        Ok(built)
    }

    fn rebuild(&mut self, runtime: &Run) -> Result<IncidentMembers, AutomationError> {
        self.recording = true;
        self.building = FreshnessSnapshot::default();
        let built = self.rebuild_inner(runtime);
        self.recording = false;
        let members = built?;
        self.freshness = Some(std::mem::take(&mut self.building));
        Ok(members)
    }

    fn rebuild_inner(&mut self, runtime: &Run) -> Result<IncidentMembers, AutomationError> {
        let listed = blocked_candidates(runtime.stored())?;
        self.building.tasks = listed.items.iter().map(envelope_identity).collect();

        let mut members: IncidentMembers = BTreeMap::new();
        let mut unsettled = BTreeSet::new();

        for candidate in &listed.items {
            let task = match task::get_task(runtime.stored(), &candidate.id) {
                Ok(task) => task,
                Err(OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }) => continue,
                Err(error) => return Err(error.into()),
            };
            let diagnosis = match diagnose(runtime, &task, self) {
                Ok(diagnosis) => diagnosis,
                Err(error) if is_skippable_diagnosis_error(&error) => continue,
                Err(error) => return Err(error),
            };
            let facts = diagnosis.facts();
            if let Ok(key) = incident_key(&facts) {
                members.entry(key).or_default().push(task.id);
            } else if let Ok(key) = incident_key(&IncidentFacts {
                recovery_settled: true,
                ..facts
            }) {
                // An unsettled member is keyed as if settled, so its whole
                // incident is withheld below.
                unsettled.insert(key);
            }
        }

        // An incident with any still-unsettled member is not yet diagnosable at all.
        members.retain(|key, _| !unsettled.contains(key));

        for ids in members.values_mut() {
            ids.sort();
        }

        Ok(members)
    }

    fn fresh(&mut self, runtime: &Stored) -> Result<bool, AutomationError> {
        let Some(snapshot) = self.freshness.clone() else {
            return Ok(false);
        };

        let listed = blocked_candidates(runtime)?;
        let tasks: Vec<_> = listed.items.iter().map(envelope_identity).collect();
        if tasks != snapshot.tasks {
            return Ok(false);
        }

        for (run_id, expected) in &snapshot.runs {
            let Some(run) = get_job_run_backend(runtime, run_id)? else {
                return Ok(false);
            };
            let liveness = run_owner_liveness(&run);
            if run.state != expected.state
                || run.pid != expected.pid
                || run.pid_start_time != expected.pid_start_time
                || liveness != expected.liveness
            {
                return Ok(false);
            }

            let state = read_run_state(runtime, run_id)?;
            if child_dispatch_token(state.as_ref()) != expected.child_dispatches {
                return Ok(false);
            }
        }

        for (run_id, expected) in &snapshot.retries {
            let children = self.retries(runtime, run_id)?;
            let mut child_ids: Vec<String> =
                children.iter().map(|child| child.run_id.clone()).collect();
            child_ids.sort();
            if &child_ids != expected {
                return Ok(false);
            }
        }

        Ok(true)
    }

    fn retries(&mut self, runtime: &Stored, run_id: &str) -> Result<Vec<JobRun>, AutomationError> {
        let children = runtime.stores().jobs().job_run_retries(run_id, 51)?;
        if self.recording {
            let mut ids: Vec<String> = children.iter().map(|child| child.run_id.clone()).collect();
            ids.sort();
            self.building.retries.insert(run_id.to_string(), ids);
        }
        Ok(children)
    }

    fn note_run(
        &mut self,
        run: &JobRun,
        liveness: RunOwnerLiveness,
        state: &Option<PipelineState>,
    ) {
        if !self.recording {
            return;
        }
        self.building
            .runs
            .entry(run.run_id.clone())
            .and_modify(|identity| {
                identity.state = run.state;
                identity.pid = run.pid;
                identity.pid_start_time = run.pid_start_time.clone();
                identity.liveness = liveness;
                identity.child_dispatches = child_dispatch_token(state.as_ref());
            })
            .or_insert(RunIdentity {
                state: run.state,
                pid: run.pid,
                pid_start_time: run.pid_start_time.clone(),
                liveness,
                child_dispatches: child_dispatch_token(state.as_ref()),
            });
    }
}

#[derive(Clone, Debug, Default)]
struct FreshnessSnapshot {
    tasks: Vec<TaskIdentity>,
    runs: BTreeMap<String, RunIdentity>,
    retries: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskIdentity {
    id: String,
    status: TaskStatus,
    job_run_id: Option<String>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RunIdentity {
    state: JobRunState,
    pid: Option<u32>,
    pid_start_time: Option<String>,
    liveness: RunOwnerLiveness,
    child_dispatches: Vec<(String, String, bool, Option<String>, bool)>,
}

pub(crate) fn failure_coupled(
    runtime: &Stored,
    task: &Task,
    run_id: &str,
) -> Result<bool, AutomationError> {
    if task.status != TaskStatus::Blocked
        || !runtime.task_run_is_local(task)
        || task.job_run_id.as_deref() != Some(run_id)
    {
        return Ok(false);
    }

    let history = task::get_task_history(runtime, &task.id)?;
    Ok(blocked_by_failed_run(&history, run_id))
}

/// Walk retry links to the run that started the episode, under a fixed budget.
fn root(runtime: &Stored, run: &JobRun) -> Result<String, AutomationError> {
    let mut current = run.clone();
    let mut seen = BTreeSet::new();

    for _ in 0..50 {
        if !seen.insert(current.run_id.clone()) {
            return Err(AutomationError::Deferred(
                DeferredReason::IncidentLineageCycle,
            ));
        }
        let Some(parent) = &current.retry_source_run_id else {
            return Ok(current.run_id);
        };
        current = get_job_run_backend(runtime, parent)?
            .ok_or_else(|| AutomationError::Deferred(DeferredReason::IncidentLineageMissing))?;
    }

    Err(AutomationError::Deferred(
        DeferredReason::IncidentLineageBudget,
    ))
}

pub(crate) fn observe(runtime: &Run, task: &Task) -> Result<(String, Value), AutomationError> {
    let mut session = IncidentSession::new();
    let diagnosis = diagnose(runtime, task, &mut session)?;
    Ok((incident_key(&diagnosis.facts())?, diagnosis.evidence))
}

fn diagnose(
    runtime: &Run,
    task: &Task,
    session: &mut IncidentSession,
) -> Result<Diagnosis, AutomationError> {
    if !runtime.stored().task_run_is_local(task) {
        return Err(AutomationError::Deferred(DeferredReason::ForeignRun));
    }

    let run_id = task
        .job_run_id
        .as_deref()
        .ok_or_else(|| AutomationError::Deferred(DeferredReason::HumanBlock))?;

    let mut run = show_job_run(runtime, run_id)?;
    let coupled = failure_coupled(runtime.stored(), task, run_id)?;
    let cancelled = run.state == JobRunState::Cancelled;
    let failed = matches!(run.state, JobRunState::Failed | JobRunState::Timeout);

    let mut path_settled = true;
    let mut episode = root(runtime.stored(), &run)?;

    // A blocking dispatch with a typed terminal child result is explicit
    // causality. Multiple failing children need separate obligations; ambiguous
    // wrapper evidence is withheld instead of guessing from error prose.
    let mut seen = BTreeSet::new();
    let mut exhausted = true;
    for _ in 0..50 {
        if !seen.insert(run.run_id.clone()) {
            return Err(AutomationError::Deferred(
                DeferredReason::IncidentLineageCycle,
            ));
        }

        let liveness = run_owner_liveness(&run);
        path_settled &= run.state.is_terminal() && liveness == RunOwnerLiveness::Stopped;

        let state = read_run_state(runtime.stored(), &run.run_id)?;
        session.note_run(&run, liveness, &state);
        path_settled &= state
            .as_ref()
            .is_none_or(|state| !state.child_dispatches.iter().any(|d| d.phase.is_open()));

        let children: Vec<_> = state
            .as_ref()
            .map(|state| {
                state
                    .child_dispatches
                    .iter()
                    .filter(|dispatch| {
                        dispatch.blocking
                            && matches!(
                                dispatch.child_status.as_deref(),
                                Some("failed" | "timeout")
                            )
                    })
                    .collect()
            })
            .unwrap_or_default();

        if children.len() > 1 {
            return Err(AutomationError::Deferred(
                DeferredReason::IncidentUnresolved,
            ));
        }

        let Some(child) = children.first() else {
            exhausted = false;
            break;
        };

        run = show_job_run(runtime, &child.child_run_id)?;
        episode = root(runtime.stored(), &run)?;
    }

    if exhausted {
        return Err(AutomationError::Deferred(
            DeferredReason::IncidentLineageBudget,
        ));
    }

    // Collect the whole retry tree under the episode root: an incident is only
    // settled once every run in it has stopped.
    let root_run = get_job_run_backend(runtime.stored(), &episode)?
        .ok_or_else(|| AutomationError::Deferred(DeferredReason::IncidentLineageMissing))?;

    let mut related = vec![root_run];
    let mut lineage = BTreeSet::from([episode.clone()]);
    let mut index = 0;

    while index < related.len() {
        let children = session.retries(runtime.stored(), &related[index].run_id)?;

        if children.len() > 50 || related.len() + children.len() > 1000 {
            return Err(AutomationError::Deferred(
                DeferredReason::IncidentScanBudget,
            ));
        }

        for child in children {
            if lineage.insert(child.run_id.clone()) {
                related.push(child);
            }
        }

        index += 1;
    }

    let mut settled = true;
    for related_run in &related {
        if !lineage.contains(&related_run.run_id) {
            continue;
        }
        let liveness = run_owner_liveness(related_run);
        let state = read_run_state(runtime.stored(), &related_run.run_id)?;
        session.note_run(related_run, liveness, &state);
        settled &= related_run.state.is_terminal()
            && liveness == RunOwnerLiveness::Stopped
            && state
                .as_ref()
                .is_none_or(|state| !state.child_dispatches.iter().any(|d| d.phase.is_open()));
    }

    let cause_liveness = run_owner_liveness(&run);
    let state = read_run_state(runtime.stored(), &run.run_id)?;
    session.note_run(&run, cause_liveness, &state);
    settled &= cause_liveness == RunOwnerLiveness::Stopped;
    let descendants_settled = state
        .as_ref()
        .is_none_or(|state| !state.child_dispatches.iter().any(|d| d.phase.is_open()));

    // The failing step names the cause; without one the incident stays unresolved.
    let cause = run
        .steps
        .iter()
        .find(|step| matches!(step.state, JobRunState::Failed | JobRunState::Timeout))
        .map(|step| format!("{}:{}:{}", episode, step.step_index, step.target_id));

    Ok(Diagnosis {
        workspace: runtime.base().workspace_id()?,
        episode: episode.clone(),
        cause,
        failure: failed && matches!(run.state, JobRunState::Failed | JobRunState::Timeout),
        recovery_settled: path_settled && settled && descendants_settled,
        coupled,
        cancelled: cancelled || run.state == JobRunState::Cancelled,
        evidence: json!({"episode":episode,"cause_run_id":run.run_id,"coupled_run_id":run_id,
        "task_revision":task.updated_at, "task_id":task.id}),
    })
}

fn is_skippable_diagnosis_error(error: &AutomationError) -> bool {
    match error {
        AutomationError::Deferred(
            DeferredReason::ForeignRun
            | DeferredReason::HumanBlock
            | DeferredReason::IncidentUnresolved
            | DeferredReason::IncidentLineageCycle
            | DeferredReason::IncidentLineageMissing,
        ) => true,
        AutomationError::Boundary(inner) => {
            matches!(
                inner,
                OrbitError::NotFound {
                    kind: NotFoundKind::JobRun,
                    ..
                }
            )
        }
        _ => false,
    }
}

fn envelope_identity(task: &TaskEnvelopeV2) -> TaskIdentity {
    TaskIdentity {
        id: task.id.clone(),
        status: task.status,
        job_run_id: task.job_run_id.clone(),
        updated_at: task.updated_at,
    }
}

fn child_dispatch_token(
    state: Option<&PipelineState>,
) -> Vec<(String, String, bool, Option<String>, bool)> {
    let Some(state) = state else {
        return Vec::new();
    };
    let mut rows: Vec<_> = state
        .child_dispatches
        .iter()
        .map(|dispatch| {
            (
                dispatch.child_run_id.clone(),
                dispatch.phase.as_str().to_string(),
                dispatch.blocking,
                dispatch.child_status.clone(),
                dispatch.phase.is_open(),
            )
        })
        .collect();
    rows.sort();
    rows
}

fn blocked_candidates(runtime: &Stored) -> Result<TaskCandidates, AutomationError> {
    let candidates = task::open_task_candidates(
        runtime,
        &orbit_store::contract::TaskListFilter {
            statuses: Some(vec![TaskStatus::Blocked]),
            ..Default::default()
        },
        1001,
    )?;

    if candidates.total > 1000 {
        return Err(AutomationError::Deferred(
            DeferredReason::IncidentInventoryBudget,
        ));
    }

    Ok(candidates)
}
