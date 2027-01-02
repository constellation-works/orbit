use chrono::{DateTime, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{DrainLeafOccupancy, JobRunQuery};
use orbit_types::workflow::{
    AutoConcurrencyMode, DrainAdmissionsStop, DrainWorkerLimit, JobRun, PipelineState,
    WORKSPACE_AUTO_PIPELINE_JOB,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::app::run::PULL_DRAIN_JOB;
use crate::app::run::{
    claude_crews_without_recorded_credential, pipeline_run_blocker, read_run_state,
    reconcile_stale_job_runs, resolve_run_definition,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::crew_allowlist_names_from_input;
use crate::unit::admission::PassError;

/// The job that ships loose leaves. Its live runs are read for two things at
/// once: how many slots are occupied, and which backlog tasks are already
/// spoken for. The second matters because a leaf handed to a detached child
/// stays `backlog` until that child moves it to `in-progress` — the child's
/// own run input is the only record of the claim in between, and without it
/// the next iteration would hand the same task to a second child.
pub(super) const LEAF_JOB_NAME: &str = "task_auto_pipeline";

/// Default ceiling on concurrently live leaf runs. Matches the `max_workers`
/// the fan-out used while the drain waited on its leaves, so steady-state
/// parallelism is unchanged; what changed is that a slot reopens the moment
/// its own child finishes rather than when the slowest child in the batch does.
pub(super) const DEFAULT_MAX_ACTIVE_LEAF_RUNS: u64 = 5;

/// The live drain run, with both the ceiling it was submitted with and the one
/// an operator has since set.
pub(super) struct ActiveDrain {
    pub(super) run_id: String,
    pub(super) created_at: DateTime<Utc>,
    pub(super) input: Value,
    submitted: u32,
    pub(super) limit: Option<DrainWorkerLimit>,
    pub(super) stop: Option<DrainAdmissionsStop>,
}

impl ActiveDrain {
    pub(super) fn admissions_stopped(&self) -> bool {
        self.stop.is_some()
    }

    pub(super) fn effective_max_active_leaf_runs(&self) -> u32 {
        self.limit
            .as_ref()
            .map_or(self.submitted, |limit| limit.max_active_leaf_runs)
    }
}

/// The live pull-drain run on a replica checkout, with its admissions stop
/// and the ceiling it is admitting under [ORB-16337].
pub(crate) struct LivePullDrain {
    pub(crate) run_id: String,
    pub(super) input: Value,
    pub(crate) stop: Option<DrainAdmissionsStop>,
    /// Why its last pass requested no claim although its window was open
    /// [ORB-15637].
    pub(super) refusal: Option<String>,
    submitted: u32,
    /// An operator adjustment, when one has been accepted. It wins over
    /// `submitted`, the same way it does for a local drain.
    pub(super) limit: Option<DrainWorkerLimit>,
}

impl LivePullDrain {
    /// The ceiling this pull drain is admitting under: the operator
    /// adjustment when one is recorded, otherwise the value it was submitted
    /// with (the job default of 5 when the input omits it).
    pub(super) fn effective_max_active_leaf_runs(&self) -> u32 {
        self.limit
            .as_ref()
            .map_or(self.submitted, |limit| limit.max_active_leaf_runs)
    }
}

/// A drain waiting for the live one's slot, with what its window will do once
/// it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedDrain {
    pub run_id: String,
    pub wait_reason: &'static str,
    pub blocking_run_id: Option<String>,
    pub wait_seconds: u64,
    pub completion: String,
    pub max_active_leaf_runs: u32,
    /// `null`, with the key still present, when the window admits every crew.
    /// An allowlist this projection cannot read also shows as `null`; the
    /// drain itself refuses it when it starts.
    pub allowed_crews: Option<Vec<String>>,
    /// `0` is a single pass.
    pub for_seconds: u32,
    pub submitted_at: String,
    /// The Claude crews in the window that will start without a worker
    /// credential.
    pub uncredentialed_crews: Vec<String>,
    /// The `execution.env.pass` names its submission did not hold.
    pub env_pass_unset: Vec<String>,
}

/// A live `task_auto_pipeline` run and the tasks it is carrying.
pub(crate) struct LiveLeafRun {
    pub(crate) run_id: String,
    pub(crate) task_ids: Vec<String>,
}

/// The leaf-run ceiling a drain is admitting under right now, and its
/// source, as readiness reports it without `--concurrency`: `run_control`
/// or `run_input` for the live local drain, `pull_run_control` or
/// `pull_run_input` for a live pull drain, else `default`.
pub(crate) fn drain_concurrency_ceiling(rt: &Host) -> Result<(u64, &'static str), OrbitError> {
    let (active, _) = workspace_drains(rt)?;
    let pull = live_pull_drain(rt.stored())?;
    Ok(drain_ceiling(active.as_ref(), pull.as_ref()))
}

/// The auto-concurrency mode the live local drain admits under (its own
/// override, else the host's configured mode) and `live_drain`; with no
/// live local drain, the configured mode and `configured`.
pub(crate) fn drain_auto_concurrency_mode(
    rt: &Host,
) -> Result<(AutoConcurrencyMode, &'static str), OrbitError> {
    let (active, _) = workspace_drains(rt)?;
    Ok(match active {
        Some(drain) => (super::mode::effective_mode(rt, &drain.input)?, "live_drain"),
        None => (super::mode::effective_mode(rt, &json!({}))?, "configured"),
    })
}

/// Reads the engine-injected drain `run_id` from an activity input.
pub(super) fn drain_run_id(input: &Value) -> Option<&str> {
    input
        .get("run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The live worker ceiling an operator has set on *this* drain [ORB-11253].
///
/// The engine injects the executing run's id into every activity input, which
/// is the only handle the admission path has on the coordinator whose control
/// it must read. Absent or unreadable state degrades to the submitted ceiling:
/// a drain that cannot read its own control must keep admitting at the value it
/// was started with rather than stalling.
pub(super) fn live_worker_limit(runtime: &Stored, input: &Value) -> Option<DrainWorkerLimit> {
    let run_id = drain_run_id(input)?;
    read_drain_worker_limit(runtime, run_id)
}

pub(super) fn live_admissions_stop(runtime: &Stored, input: &Value) -> Option<DrainAdmissionsStop> {
    live_drain_state(runtime, input).and_then(|state| state.pull_drain.drain_admissions_stop)
}

/// The executing drain's own run state, read through the engine-injected run
/// id. Absent or unreadable state reads as no operator control at all.
pub(super) fn live_drain_state(runtime: &Stored, input: &Value) -> Option<PipelineState> {
    let run_id = drain_run_id(input)?;
    read_run_state(runtime, run_id).ok().flatten()
}

/// The leaf-run ceiling the live drain admits under, and where it comes
/// from: the live local drain's (an operator adjustment, else its submitted
/// value), then the live pull drain's, else the job default.
pub(super) fn drain_ceiling(
    active: Option<&ActiveDrain>,
    pull: Option<&LivePullDrain>,
) -> (u64, &'static str) {
    match (active, pull) {
        (Some(drain), _) => (
            u64::from(drain.effective_max_active_leaf_runs()),
            if drain.limit.is_some() {
                "run_control"
            } else {
                "run_input"
            },
        ),
        (None, Some(drain)) => (
            u64::from(drain.effective_max_active_leaf_runs()),
            if drain.limit.is_some() {
                "pull_run_control"
            } else {
                "pull_run_input"
            },
        ),
        (None, None) => (DEFAULT_MAX_ACTIVE_LEAF_RUNS, "default"),
    }
}

/// Report the running coordinator separately from runs waiting for its slot,
/// oldest first. The job's active-run limit permits one running drain and
/// pending successors.
pub(super) fn workspace_drains(
    runtime: &Host,
) -> Result<(Option<ActiveDrain>, Vec<QueuedDrain>), OrbitError> {
    let mut runs = runtime
        .stored()
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(WORKSPACE_AUTO_PIPELINE_JOB)?;
    // The rows worker admission counts: pending and running, not retrying.
    let scheduler_rows = runs.clone();
    runs.extend(
        runtime
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(WORKSPACE_AUTO_PIPELINE_JOB.to_string()),
                state: Some(orbit_types::workflow::JobRunState::Retrying),
                include_steps: false,
                ..JobRunQuery::default()
            })?,
    );
    let mut queued = Vec::new();
    let mut active = None;
    for run in runs {
        if run.state == orbit_types::workflow::JobRunState::Pending {
            queued.push(((run.scheduled_at, run.created_at, run.run_id.clone()), run));
            continue;
        }
        if !matches!(
            run.state,
            orbit_types::workflow::JobRunState::Running
                | orbit_types::workflow::JobRunState::Retrying
        ) {
            continue;
        }
        if active.is_some() {
            continue;
        }
        let input = run.input.unwrap_or_else(|| json!({}));
        let submitted = input
            .get("max_active_leaf_runs")
            .and_then(json_u32)
            .unwrap_or(DEFAULT_MAX_ACTIVE_LEAF_RUNS as u32);
        let state = runtime
            .stored()
            .stores()
            .jobs()
            .read_run_state(&run.run_id)
            .ok()
            .flatten();
        let limit = state
            .as_ref()
            .and_then(|state| state.pull_drain.drain_worker_limit.clone());
        let stop = state.and_then(|state| state.pull_drain.drain_admissions_stop);
        active = Some(ActiveDrain {
            run_id: run.run_id,
            created_at: run.created_at,
            input,
            submitted,
            limit,
            stop,
        });
    }
    // In the order the job's queue starts them.
    queued.sort_by(|(left, _), (right, _)| left.cmp(right));
    let queued = queued
        .into_iter()
        .map(|(_, run)| queued_drain(runtime, &run, &scheduler_rows))
        .collect();
    Ok((active, queued))
}

/// Why a queued drain has not started, read the way the detached worker's
/// admission reads it: its own launcher, then the job's `max_active_runs`
/// against the pending and running rows ahead of it.
fn queued_wait(
    run: &JobRun,
    scheduler_rows: &[JobRun],
    max_active_runs: Option<u32>,
) -> (&'static str, Option<String>) {
    use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
    let owner = run.pid.map(|_| run_owner_liveness(run));
    if owner == Some(RunOwnerLiveness::Stopped) {
        return ("stalled_launcher", None);
    }
    // Without the definition the ceiling is unknown, so no blocker is named.
    let Some(max_active_runs) = max_active_runs else {
        return ("unknown_liveness", None);
    };
    if !scheduler_rows.iter().any(|row| row.run_id == run.run_id) {
        return ("unknown_liveness", None);
    }
    match pipeline_run_blocker(scheduler_rows, &run.run_id, max_active_runs) {
        Some(blocker) => {
            let alive =
                blocker.pid.is_some() && run_owner_liveness(blocker) == RunOwnerLiveness::Alive;
            (
                if alive {
                    "live_predecessor"
                } else {
                    "unknown_liveness"
                },
                Some(blocker.run_id.clone()),
            )
        }
        None if owner == Some(RunOwnerLiveness::Alive) => ("slot_free", None),
        None => ("unknown_liveness", None),
    }
}

/// One drain waiting for the live one's slot, with what its window will do
/// once it starts: the ceiling, completion policy, crews and window length it
/// was submitted with, the `execution.env.pass` names its submission did not
/// hold (names only), and the Claude crews in its window that will start
/// without a worker credential.
fn queued_drain(runtime: &Host, run: &JobRun, scheduler_rows: &[JobRun]) -> QueuedDrain {
    let max_active_runs = resolve_run_definition(runtime, run)
        .ok()
        .map(|(_, spec)| spec.max_active_runs);
    let (wait_reason, blocking_run_id) = queued_wait(run, scheduler_rows, max_active_runs);
    let wait_seconds = Utc::now()
        .signed_duration_since(run.created_at)
        .num_seconds();
    let input = run.input.as_ref();
    let field = |key: &str| input.and_then(|input| input.get(key));
    // An unreadable allowlist is reported as unrestricted; the drain itself
    // refuses it when it starts.
    let allowed_crews = input
        .and_then(|input| crew_allowlist_names_from_input(input).ok())
        .unwrap_or_default();
    let env_pass_unset = runtime
        .stored()
        .stores()
        .jobs()
        .read_run_state(&run.run_id)
        .ok()
        .flatten()
        .map(|state| state.env_pass_unset)
        .unwrap_or_default();
    let uncredentialed_crews =
        claude_crews_without_recorded_credential(runtime.base(), &allowed_crews, &env_pass_unset);
    QueuedDrain {
        run_id: run.run_id.clone(),
        wait_reason,
        blocking_run_id,
        // A clock step back reads as no wait.
        wait_seconds: u64::try_from(wait_seconds).unwrap_or(0),
        completion: field("completion")
            .and_then(Value::as_str)
            .unwrap_or("review")
            .to_string(),
        max_active_leaf_runs: field("max_active_leaf_runs")
            .and_then(json_u32)
            .unwrap_or(DEFAULT_MAX_ACTIVE_LEAF_RUNS as u32),
        allowed_crews: (!allowed_crews.is_empty()).then_some(allowed_crews),
        for_seconds: field("for_seconds").and_then(json_u32).unwrap_or(0),
        submitted_at: run.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        uncredentialed_crews,
        env_pass_unset,
    }
}

/// The running `workspace_pull_pipeline` run, if any. `orbit run auto --stop`
/// stops its admissions along with the auto coordinator's, so readiness must
/// show it or a replica's operator cannot tell a live drain from an idle one.
pub(crate) fn live_pull_drain(runtime: &Stored) -> Result<Option<LivePullDrain>, OrbitError> {
    let runs = runtime
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(PULL_DRAIN_JOB)?;
    Ok(runs
        .into_iter()
        .find(|run| run.state == orbit_types::workflow::JobRunState::Running)
        .map(|run| {
            let input = run.input.unwrap_or_else(|| json!({}));
            let submitted = input
                .get("max_active_leaf_runs")
                .and_then(json_u32)
                .unwrap_or(DEFAULT_MAX_ACTIVE_LEAF_RUNS as u32);
            let state = runtime
                .stores()
                .jobs()
                .read_run_state(&run.run_id)
                .ok()
                .flatten();
            let refusal = state
                .as_ref()
                .and_then(|state| state.pull_drain.drain_last_pass.as_ref())
                .and_then(|pass| pass.admission_refusal.clone());
            let limit = state
                .as_ref()
                .and_then(|state| state.pull_drain.drain_worker_limit.clone());
            LivePullDrain {
                run_id: run.run_id,
                input,
                stop: state.and_then(|state| state.pull_drain.drain_admissions_stop),
                refusal,
                submitted,
                limit,
            }
        }))
}

fn read_drain_worker_limit(runtime: &Stored, run_id: &str) -> Option<DrainWorkerLimit> {
    runtime
        .stores()
        .jobs()
        .read_run_state(run_id)
        .ok()
        .flatten()
        .and_then(|state| state.pull_drain.drain_worker_limit)
}

/// A durable run-input ceiling. The generic job surface persists every
/// `--input key=value` as a JSON string, so `"7"` must parse the same as `7`
/// ([ORB-11273]). Matches `job_input_u32` on the worker-limit write path.
pub(super) fn json_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(number) => number.as_u64().and_then(|value| u32::try_from(value).ok()),
        Value::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }
}

pub(super) fn live_leaf_runs(runtime: &Run, action: &str) -> Result<Vec<LiveLeafRun>, PassError> {
    // Reconcile first, unscoped: occupancy now counts every live leaf
    // definition (`task_pr_pipeline`, `task_local_pipeline`, and the claimed
    // pair), not just wrappers. One orphaned `running` row — a worker killed
    // by a reboot or an OOM — would occupy a slot forever, and the drain
    // would keep shipping at a quietly lower parallelism, which is exactly
    // the kind of thing nobody notices [ORB-12649].
    reconcile_stale_job_runs(runtime, None)
        .map_err(|error| PassError::store(action, "reconcile stale job runs", error))?;
    read_live_leaf_runs(runtime.stored())
        .map_err(|error| PassError::store(action, format!("list live {LEAF_JOB_NAME} runs"), error))
}

/// The one capacity reading legacy and pull admission share [ORB-12617].
///
/// Wrapper runs alone are no longer the whole story: a pulled claim binds a
/// `task_claimed_*_pipeline` run with no wrapper above it, and an admission
/// that has been requested but has no run yet still holds a slot. Counting
/// those here — from the same store transaction the pull allocator checks — is
/// what stops the two paths from each admitting a full ceiling.
pub(super) fn shared_leaf_occupancy(runtime: &Stored) -> Result<DrainLeafOccupancy, OrbitError> {
    runtime.stores().jobs().drain_leaf_occupancy()
}

pub(crate) fn read_live_leaf_runs(runtime: &Stored) -> Result<Vec<LiveLeafRun>, OrbitError> {
    let runs = runtime
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(LEAF_JOB_NAME)?;
    Ok(runs
        .into_iter()
        .map(|run| LiveLeafRun {
            run_id: run.run_id,
            task_ids: run
                .input
                .as_ref()
                .and_then(|input| input.get("task_ids"))
                .and_then(Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect())
}
