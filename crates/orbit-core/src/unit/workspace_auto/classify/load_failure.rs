//! Tasks this drain must not re-admit after its own leaf failed at job load,
//! exited before claiming its run because the effective configuration is
//! invalid, or failed in `worktree_setup` on input it refused before admitting
//! the task.

use chrono::{DateTime, Utc};
use orbit_config::{ConfigRoots, config_layers_fingerprint};
use orbit_store::V2AuditEventFilter;
use orbit_types::task::Task;
use orbit_types::workflow::{ChildDispatchPhase, JobRunState, JobTargetType};
use std::collections::BTreeMap;

use super::setup_failure::{dependency_is_readable, pre_admission_setup_failures};
use crate::app::run::{WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE, read_run_state};
use crate::runtime::Stored;
use crate::unit::admission::PassError;
use crate::unit::workspace_auto::drains::LEAF_JOB_NAME;

/// Audit envelope of an activity that has started. The run projection turns
/// this event into an activity step; failure finalization does not copy that
/// step onto the job record.
const STARTED_STEP_EVENT_TYPE: &str = "step.started";

const STARTED_STEP_BODY_KIND: &str = "step_started";

/// Why this drain is holding a task's leaf until the underlying condition
/// changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LeafLoadFailureKind {
    /// The leaf ended `failed` before any activity step started.
    JobLoad,
    /// The leaf's worker exited before claiming its run because the effective
    /// configuration failed admission (`worker_startup_config_invalid`).
    StartupConfig,
    /// The leaf's delivery run failed in `worktree_setup` on input it refused
    /// before admitting the task (`pre_admission_setup_failed`).
    SetupBeforeAdmission {
        /// The task whose record could not be read, where that is the cause.
        unreadable_task_id: Option<String>,
    },
}

/// One task held for the rest of this drain after its leaf failed at load or
/// at worker startup on an invalid effective configuration, or in
/// `worktree_setup` before admission.
#[derive(Debug, Clone)]
pub(in crate::unit::workspace_auto) struct LeafLoadFailureHold {
    pub(super) task_id: String,
    pub(super) leaf_run_id: String,
    pub(super) kind: LeafLoadFailureKind,
    pub(super) error: String,
    pub(super) finished_at: DateTime<Utc>,
}

impl LeafLoadFailureHold {
    /// Detail the pass records and readiness projects for this hold.
    pub(in crate::unit::workspace_auto) fn leaf_load_failure_detail(&self) -> String {
        match &self.kind {
            LeafLoadFailureKind::JobLoad => format!(
                "leaf {} failed at job load: {}",
                self.leaf_run_id, self.error
            ),
            LeafLoadFailureKind::StartupConfig => format!(
                "leaf {} failed at worker startup: {}",
                self.leaf_run_id, self.error
            ),
            LeafLoadFailureKind::SetupBeforeAdmission { unreadable_task_id } => {
                let unreadable = unreadable_task_id
                    .as_ref()
                    .map(|id| format!(" because task {id} cannot be read"))
                    .unwrap_or_default();
                format!(
                    "leaf {} failed at worktree setup before admission{unreadable}: {}",
                    self.leaf_run_id, self.error
                )
            }
        }
    }

    /// The task whose unreadable record this hold waits on, if that is why.
    pub(super) fn unreadable_task_id(&self) -> Option<&str> {
        match &self.kind {
            LeafLoadFailureKind::SetupBeforeAdmission { unreadable_task_id } => {
                unreadable_task_id.as_deref()
            }
            _ => None,
        }
    }
}

/// This drain's leaves that failed on input which has not changed since:
/// `failed` at job load, `interrupted` before claiming their run with a typed
/// startup configuration failure, or `failed` in `worktree_setup` before the
/// task was admitted.
///
/// A hold applies only while its task is an admissible leaf and was not
/// updated after the failure. The pass and readiness call this one function,
/// so they cannot keep different tasks.
///
/// A load failure (a bad job or activity definition, an invalid catalog
/// entry, a retired declaration, a script manifest that does not resolve)
/// is finalized with a single diagnostic step whose target is the job
/// itself, or with no step at all. A leaf that then fails after real work
/// keeps that same job record: activity rows are persisted only on success.
/// A started activity is an audit `step_started` event. When that event is
/// present the leaf is not held, so ordinary handling re-admits its task.
///
/// An `interrupted` leaf is held only when the run carries the typed
/// `worker_startup_config_invalid` step code and `PipelineState`
/// `startup_config_failure` record matching the current configuration files.
/// Lost workers and upgrade pauses (`upgrade_quiesce`) carry no such fact and
/// keep ordinary re-admission. Changing either configuration file lifts the
/// hold without editing the task.
///
/// A leaf whose setup failed before admission did start activities, so its
/// fact is the typed one its delivery run recorded; see
/// [`pre_admission_setup_failures`]. Its update comparison uses the time of
/// that `step.finished` event rather than the outer wrapper's finish time, so
/// an edit made while the gate and wrapper unwind still lifts the hold. When
/// the failure names a task that could not be read, the hold also lifts once
/// that task can be read again.
pub(in crate::unit::workspace_auto) fn leaf_load_failure_holds(
    runtime: &Stored,
    action: &str,
    drain_run_id: Option<&str>,
    admissible_leaves: &[String],
    task_lookup: &BTreeMap<String, Task>,
) -> Result<BTreeMap<String, LeafLoadFailureHold>, PassError> {
    let Some(drain_run_id) = drain_run_id else {
        return Ok(BTreeMap::new());
    };
    let Some(state) = read_run_state(runtime, drain_run_id)
        .map_err(|error| PassError::store(action, "read drain state for leaf holds", error))?
    else {
        return Ok(BTreeMap::new());
    };
    let jobs = runtime.stores().jobs();
    let mut holds: BTreeMap<String, LeafLoadFailureHold> = BTreeMap::new();
    let mut current_layers_fingerprint: Option<String> = None;
    let mut readable: BTreeMap<String, bool> = BTreeMap::new();
    for dispatch in &state.child_dispatches {
        if dispatch.job_name != LEAF_JOB_NAME {
            continue;
        }
        // The settlement step already recorded this leaf's final status on
        // the dispatch. Only `failed` (job load, or setup before admission)
        // and `interrupted` (typed pre-claim startup config failure) can
        // produce a hold, so skip any
        // other terminal status without reading the store. Open dispatches,
        // missing statuses, and those two terminal states are still read, so
        // a settlement the store could not record is retried here.
        if dispatch.phase == ChildDispatchPhase::Terminal {
            match dispatch
                .child_status
                .as_deref()
                .map(str::parse::<JobRunState>)
            {
                Some(Ok(recorded))
                    if recorded.is_terminal()
                        && !matches!(recorded, JobRunState::Failed | JobRunState::Interrupted) =>
                {
                    continue;
                }
                _ => {}
            }
        }
        let Some(run) = jobs
            .get_job_run(&dispatch.child_run_id)
            .map_err(|error| PassError::store(action, "read drain leaf for load hold", error))?
        else {
            continue;
        };
        let run_finished_at = run.finished_at.unwrap_or_else(|| run.recency_at());
        // A task that left the backlog or changed after the failure is not
        // held, whatever its leaf recorded.
        let unchanged: Vec<String> = leaf_task_ids(&run)
            .into_iter()
            .filter(|task_id| {
                admissible_leaves.contains(task_id)
                    && task_lookup
                        .get(task_id)
                        .is_none_or(|task| task.updated_at <= run_finished_at)
            })
            .collect();
        if unchanged.is_empty() {
            continue;
        }
        let failures = match run.state {
            JobRunState::Failed if failed_at_load(runtime, action, &run)? => {
                let error = run
                    .steps
                    .first()
                    .and_then(|step| step.error_message.clone())
                    .or_else(|| dispatch.error.clone())
                    .unwrap_or_else(|| format!("leaf {} failed at job load", run.run_id));
                vec![(
                    LeafLoadFailureKind::JobLoad,
                    error,
                    run_finished_at,
                    unchanged,
                )]
            }
            JobRunState::Failed => {
                let mut failures = Vec::new();
                for failure in pre_admission_setup_failures(runtime, action, &run)? {
                    if let Some(id) = failure.unreadable_task_id.as_ref()
                        && *readable
                            .entry(id.clone())
                            .or_insert_with(|| dependency_is_readable(runtime, id))
                    {
                        continue;
                    }
                    // Compare against the setup failure's own timestamp rather
                    // than the outer wrapper's finish time, so an edit made
                    // while the gate and wrapper unwind still lifts the hold.
                    let held: Vec<String> = unchanged
                        .iter()
                        .filter(|task_id| {
                            failure.task_ids.contains(task_id)
                                && task_lookup
                                    .get(task_id.as_str())
                                    .is_none_or(|task| task.updated_at <= failure.failed_at)
                        })
                        .cloned()
                        .collect();
                    if held.is_empty() {
                        continue;
                    }
                    failures.push((
                        LeafLoadFailureKind::SetupBeforeAdmission {
                            unreadable_task_id: failure.unreadable_task_id,
                        },
                        failure.error,
                        failure.failed_at,
                        held,
                    ));
                }
                failures
            }
            JobRunState::Interrupted => {
                let Some(error) = startup_config_failure_hold(
                    runtime,
                    action,
                    &run,
                    &mut current_layers_fingerprint,
                )?
                else {
                    continue;
                };
                vec![(
                    LeafLoadFailureKind::StartupConfig,
                    error,
                    run_finished_at,
                    unchanged,
                )]
            }
            _ => continue,
        };
        for (kind, error, finished_at, task_ids) in failures {
            for task_id in task_ids {
                let hold = LeafLoadFailureHold {
                    task_id: task_id.clone(),
                    leaf_run_id: run.run_id.to_string(),
                    kind: kind.clone(),
                    error: truncate_error(&error),
                    finished_at,
                };
                match holds.get(&task_id) {
                    Some(existing) if existing.finished_at >= finished_at => {}
                    _ => {
                        holds.insert(task_id, hold);
                    }
                }
            }
        }
    }
    Ok(holds)
}

/// Return the recorded startup configuration error while the configuration
/// files that led to the interruption are unchanged.
///
/// Decided strictly from the typed step error code and persisted
/// `PipelineState.startup_config_failure` record — never from diagnostic
/// message text. A lost worker, an upgrade pause (`upgrade_quiesce`), a leaf
/// that claimed its run or started a step, and a failure whose recorded
/// fingerprint no longer matches the current files all return `Ok(None)`.
fn startup_config_failure_hold(
    runtime: &Stored,
    action: &str,
    run: &orbit_types::workflow::JobRun,
    current_layers_fingerprint: &mut Option<String>,
) -> Result<Option<String>, PassError> {
    if run.pid.is_some()
        || !job_record_shows_only_load_diagnostic(run)
        || !run.steps.iter().any(|step| {
            step.error_code.as_deref() == Some(WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE)
        })
    {
        return Ok(None);
    }
    if audit_records_started_step(runtime, action, &run.run_id)? {
        return Ok(None);
    }
    let Some(failure) = read_run_state(runtime, &run.run_id)
        .map_err(|error| {
            PassError::store(action, "read leaf state for startup config hold", error)
        })?
        .and_then(|state| state.startup_config_failure)
    else {
        return Ok(None);
    };
    let current = current_layers_fingerprint.get_or_insert_with(|| {
        let roots = ConfigRoots::new(runtime.base().global_root(), runtime.base().shared_root());
        config_layers_fingerprint(&roots)
    });
    if failure.config_fingerprint != *current {
        return Ok(None);
    }
    Ok(Some(failure.error))
}

/// Whether `run` failed before any activity step started.
///
/// The job record is the same shape for a load failure and for a later
/// failure: one job-targeted diagnostic, or none. A started activity leaves
/// an audit `step_started` event with a step id, which is what the run
/// projection reconstructs as an activity step. The oldest matching envelope
/// is enough; the pass does not read the rest of a long trail.
fn failed_at_load(
    runtime: &Stored,
    action: &str,
    run: &orbit_types::workflow::JobRun,
) -> Result<bool, PassError> {
    if !job_record_shows_only_load_diagnostic(run) {
        return Ok(false);
    }
    Ok(!audit_records_started_step(runtime, action, &run.run_id)?)
}

/// The job-record shape shared by a load failure and a post-step failure.
fn job_record_shows_only_load_diagnostic(run: &orbit_types::workflow::JobRun) -> bool {
    match run.steps.as_slice() {
        [] => true,
        [step] => step.target_type == JobTargetType::Job && step.target_id == run.job_id,
        _ => false,
    }
}

/// Whether the run's audit trail records an activity that started.
fn audit_records_started_step(
    runtime: &Stored,
    action: &str,
    run_id: &str,
) -> Result<bool, PassError> {
    let rows = crate::runtime::list_v2_audit_events(
        runtime,
        V2AuditEventFilter {
            run_id: Some(run_id.to_string()),
            source: Some("v2_envelope".to_string()),
            event_type: Some(STARTED_STEP_EVENT_TYPE.to_string()),
            body_kinds: vec![STARTED_STEP_BODY_KIND.to_string()],
            limit: Some(1),
            oldest_first: true,
            ..Default::default()
        },
    )
    .map_err(|error| PassError::store(action, "read leaf audit for load hold", error))?;
    Ok(rows
        .iter()
        .any(|row| payload_names_started_step(&row.payload_json)))
}

/// A `step_started` envelope the run projection would turn into a step.
fn payload_names_started_step(payload: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return false;
    };
    value
        .get("step_id")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|step_id| !step_id.is_empty())
}

pub(super) fn leaf_task_ids(run: &orbit_types::workflow::JobRun) -> Vec<String> {
    run.input
        .as_ref()
        .and_then(|input| input.get("task_ids"))
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn truncate_error(error: &str) -> String {
    const MAX_BYTES: usize = 512;
    let trimmed = error.trim();
    if trimmed.len() <= MAX_BYTES {
        return trimmed.to_string();
    }
    let mut cut = MAX_BYTES;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &trimmed[..cut])
}
