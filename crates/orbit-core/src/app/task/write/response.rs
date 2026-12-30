//! The one task-write response projection every surface serves.
//!
//! A write (`add`, `update`, `artifact.put`, and the dashboard's
//! approve/reject/comment mutations) answers a task record plus the
//! metadata the write itself established. Which record, and which
//! extras, is a policy this module owns; a surface only parses its
//! input, selects its existing profile, and renders the result
//! (the CLI's stderr warnings, the remote route's `host` stamp).
//!
//! The profiles preserve the contracts each surface already had:
//!
//! - [`TaskWriteResponsePolicy::FullRecord`] — `task_record_json`:
//!   sidecars, `review` and `pilot_warnings`. The local CLI and the
//!   HTTP mutations serve it.
//! - [`TaskWriteResponsePolicy::DashboardFullRecord`] — the full
//!   record plus the dashboard extras (linked pull requests,
//!   `status_transitions`, `job_run_navigable`,
//!   `readiness.preparing`, `active_triage`). Only HTTP serves it.
//! - [`TaskWriteResponsePolicy::Compact`] — [`task_base_json`] plus
//!   OS and crew enrichments, no sidecar hydration. The tool host
//!   (MCP) and therefore a routed remote CLI answer serve it.
//! - [`TaskWriteResponsePolicy::Projected`] — the caller's explicit
//!   `fields`/`field` projection. A `fields` array always answers an
//!   object keyed by field name, even for one field; the `field`
//!   alias answers one field's bare value. Only the tool host selects
//!   it; the CLI rehydrates the full record and HTTP has no selector.
//!
//! Writes never carry the show-only `block`, `next_step`,
//! `final_recovery` or `owed_criteria` guidance: those stay on
//! [`crate::app::task::task_show_json`].

use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskStatus, ordered_external_refs_for_show, task_base_json};
use orbit_types::workflow::{
    FINAL_RECOVERY_CREWS_CONFIG_KEY, FINAL_RECOVERY_CREWS_KEY, JobRunState,
};
use serde_json::{Map, Value, json};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::port::TaskAutomation;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::BLOCKED_TASK_RECOVERY_JOB;
use crate::app::task::DeliveryAttentionRead;
use crate::app::task::ESCALATION_TRIAGE_JOB;
use crate::app::task::query::task_reference_targets;
use crate::app::task::screened::ScreenedTaskWrite;
use crate::app::task::{
    PullRequestLinks, TaskAutomationPort, TaskOsReadout, TaskRow, TaskRunReadPort,
    task_record_json, task_show_field_json_with_row,
};
use crate::app::task::{task_status_transition_allowed, task_status_transition_required_field};
use crate::runtime::Run;
use crate::runtime::Stored;

const STATUS_ORDER: [TaskStatus; 9] = [
    TaskStatus::InProgress,
    TaskStatus::Review,
    TaskStatus::Blocked,
    TaskStatus::Proposed,
    TaskStatus::Backlog,
    TaskStatus::Someday,
    TaskStatus::Done,
    TaskStatus::Rejected,
    TaskStatus::Archived,
];

/// The `artifact.put` result key naming the artifacts the write stored: each
/// entry carries `path`, `size` and `media_type`.
pub(crate) const STORED_ARTIFACTS_KEY: &str = "stored_artifacts";

/// Which existing write profile a surface serves. See the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskWriteResponsePolicy {
    /// `task_record_json` with sidecars.
    FullRecord,
    /// The full record plus the dashboard extras.
    DashboardFullRecord,
    /// Base record plus OS/crew enrichments, no sidecars.
    Compact,
    /// Only the named show fields.
    Projected(TaskFieldProjection),
}

impl TaskWriteResponsePolicy {
    /// The tool host's policy for a write: the requested projection
    /// when one was supplied, otherwise [`Self::Compact`].
    pub(crate) fn from_fields(fields: Option<&TaskFieldProjection>) -> Self {
        match fields {
            Some(projection) => Self::Projected(projection.clone()),
            None => Self::Compact,
        }
    }
}

/// A caller's `fields`/`field` projection and its single-field shape.
///
/// `keyed_single` is true when the fields came from the `fields`
/// array: even a one-element array then answers an object keyed by
/// field name. It is false for the `field` alias, which answers one
/// field's bare value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskFieldProjection {
    /// The requested field names, in request order.
    pub fields: Vec<String>,
    /// Whether a one-element projection stays keyed by field name.
    pub keyed_single: bool,
}

impl TaskFieldProjection {
    /// A projection from the given source shape.
    pub fn new(fields: Vec<String>, keyed_single: bool) -> Self {
        Self {
            fields,
            keyed_single,
        }
    }
}

/// What a write established beside the stored task: advisory
/// `warnings`, the `context_files_unverified` selectors a relaxed
/// owning-run write stored, and the optional redaction report a
/// tool answer carried.
///
/// Each field is inserted only under its existing rule — warnings
/// and unverified selectors only when non-empty, the redaction
/// report only when one was applied — so a strict write's response
/// is the bare record. The projection never invents a report:
/// a surface that has none (HTTP) leaves it unset, and persistence
/// redaction and its audit are untouched.
#[derive(Debug, Clone, Default)]
pub struct TaskWriteMetadata {
    /// Advisory signals about the stored task.
    pub warnings: Vec<String>,
    /// Selectors stored without a verified target.
    pub context_files_unverified: Vec<String>,
    /// The `redactions` value to carry with `redactions_applied`.
    pub redactions: Option<Value>,
    /// The artifacts an `artifact.put` stored, as `stored_artifacts`.
    pub stored_artifacts: Option<Value>,
}

impl TaskWriteMetadata {
    /// The metadata a screened write established.
    pub fn from_screened(written: &ScreenedTaskWrite) -> Self {
        Self {
            warnings: written.warnings.clone(),
            context_files_unverified: written.context_files_unverified.clone(),
            redactions: None,
            stored_artifacts: None,
        }
    }

    /// The metadata a tool answer carries, for a surface that renders
    /// an already-returned write (the local and routed CLI).
    pub fn from_tool_answer(answer: &Value) -> Self {
        let strings = |key: &str| {
            answer
                .get(key)
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        Self {
            warnings: strings("warnings"),
            context_files_unverified: strings("context_files_unverified"),
            redactions: (answer.get("redactions_applied") == Some(&Value::Bool(true)))
                .then(|| answer.get("redactions").cloned().unwrap_or(Value::Null)),
            stored_artifacts: answer.get(STORED_ARTIFACTS_KEY).cloned(),
        }
    }

    /// Insert this metadata into a response under the nonempty rule.
    /// A non-object response (a bare single-field projection) is
    /// left as it is, as the tool host always left it.
    pub fn insert_into(&self, response: &mut Value) {
        let Some(object) = response.as_object_mut() else {
            return;
        };
        if !self.context_files_unverified.is_empty() {
            object.insert(
                "context_files_unverified".to_string(),
                json!(self.context_files_unverified),
            );
        }
        if !self.warnings.is_empty() {
            object.insert("warnings".to_string(), json!(self.warnings));
        }
        if let Some(redactions) = &self.redactions {
            object.insert("redactions_applied".to_string(), Value::Bool(true));
            object.insert("redactions".to_string(), redactions.clone());
        }
        if let Some(stored) = &self.stored_artifacts {
            object.insert(STORED_ARTIFACTS_KEY.to_string(), stored.clone());
        }
    }
}

/// Workspace-wide reads a dashboard page already made for its rows, lent to
/// the detail it bundles so one request reads each of them once. Every
/// field left `None` is read by the detail itself, as a standalone detail
/// does; a lent value must come from the same request and the same runtime.
#[derive(Default)]
pub(crate) struct DashboardPageReads<'a> {
    /// Whether open decisions use deferred board summaries.
    pub defer_decision_options: bool,
    /// The page's origin-remote reader for unlinked pull-request refs.
    pub pull_request_links: Option<&'a PullRequestLinks>,
    /// The page's [`active_task_triage_map`].
    pub active_triage: Option<&'a BTreeMap<String, Value>>,
    /// The page's [`tasks_in_pilot_preparation`], filled on first use.
    pub preparing: Option<&'a OnceCell<BTreeSet<String>>>,
    /// The page's delivery-attention read from the same rows
    /// (`delivery_attention_map`); a task without an entry has no attention,
    /// and one listed as unavailable has unknown attention.
    pub delivery_attention: Option<&'a DeliveryAttentionRead>,
    /// The page's cached awaiting-approval state from the same rows
    /// (`awaiting_approval_state_map`); omitted when absent.
    pub awaiting_approval: Option<&'a BTreeMap<String, Value>>,
}

/// Build a task write's response: `task` projected under `policy`,
/// with `metadata` inserted under its rules.
pub(crate) fn task_write_response_json(
    runtime: &Run,
    task: &Task,
    policy: &TaskWriteResponsePolicy,
    metadata: &TaskWriteMetadata,
) -> Result<Value, OrbitError> {
    task_write_response_from_row(runtime, task, None, policy, metadata)
}

/// [`task_write_response_json`] using `row` for a full record when the write
/// already holds that bundle. `None` reads the sidecars, as before.
pub(crate) fn task_write_response_from_row(
    runtime: &Run,
    task: &Task,
    row: Option<&TaskRow>,
    policy: &TaskWriteResponsePolicy,
    metadata: &TaskWriteMetadata,
) -> Result<Value, OrbitError> {
    let mut response = match policy {
        TaskWriteResponsePolicy::FullRecord | TaskWriteResponsePolicy::DashboardFullRecord => {
            let status_by_id = task::dependency_status_index(runtime.stored(), [task])?;
            let loaded;
            let row = if let Some(row) = row {
                row
            } else {
                loaded = task::task_row_with_sidecars(runtime.stored(), task.clone())?;
                &loaded
            };
            let object = task_record_json(runtime, row, &status_by_id)?;
            if *policy == TaskWriteResponsePolicy::DashboardFullRecord {
                let mut value = with_dashboard_extras(runtime, &row.task, object)?;
                if let Some(object) = value.as_object_mut()
                    && let Some(awaiting) =
                        task::cached_awaited_approval(runtime, &row.task, &row.history)
                {
                    object.insert("awaiting_approval".to_string(), awaiting);
                }
                value
            } else {
                Value::Object(object)
            }
        }
        TaskWriteResponsePolicy::Compact => {
            let status_by_id = task_reference_status_index(runtime.stored(), task)?;
            let mut object = task_base_json(
                task,
                &status_by_id,
                TaskAutomation(runtime).task_pilot_state(),
            );
            TaskOsReadout::new(runtime.host())?.insert_into(task, &mut object);
            runtime.host().task_crew_read(task).insert_into(&mut object);
            Value::Object(object)
        }
        TaskWriteResponsePolicy::Projected(projection) => {
            task_fields_response_json_projected_hydrated(
                runtime,
                task,
                row,
                &projection.fields,
                projection.keyed_single,
                None,
            )?
        }
    };
    if !matches!(policy, TaskWriteResponsePolicy::Projected(_))
        && let Some(url) = crate::runtime::task_permalink_url(runtime.base(), &task.id)
        && let Some(object) = response.as_object_mut()
    {
        object.insert("url".to_string(), Value::String(url));
    }
    metadata.insert_into(&mut response);
    Ok(response)
}

/// A screened write's response under `policy`, with the write's own
/// warnings and unverified selectors as its metadata.
pub(crate) fn screened_task_write_response_json(
    runtime: &Run,
    written: &ScreenedTaskWrite,
    policy: &TaskWriteResponsePolicy,
) -> Result<Value, OrbitError> {
    task_write_response_from_row(
        runtime,
        &written.task,
        written.row.as_ref(),
        policy,
        &TaskWriteMetadata::from_screened(written),
    )
}

/// A tool write answer re-rendered in the full-record profile: the
/// stored task the answer names, re-read, plus the answer's
/// warnings, unverified selectors and redaction report. Returns
/// the metadata beside the document so the caller can render it
/// for a human (the CLI's stderr warnings).
pub(crate) fn task_write_response_from_tool_answer(
    runtime: &Run,
    answer: &Value,
) -> Result<(Value, Task, TaskWriteMetadata), OrbitError> {
    let id = answer.get("id").and_then(Value::as_str).ok_or_else(|| {
        OrbitError::Execution("task write answer did not name the task".to_string())
    })?;
    let task = task::get_task(runtime.stored(), id)?;
    let metadata = TaskWriteMetadata::from_tool_answer(answer);
    let document = task_write_response_json(
        runtime,
        &task,
        &TaskWriteResponsePolicy::FullRecord,
        &metadata,
    )?;
    Ok((document, task, metadata))
}

/// One task reduced to the requested show fields over a caller-hydrated
/// `row` and,
/// when supplied, a caller-owned status index (for example a list page's
/// `status_by_id`). With a status override no per-row status-index query
/// runs; without one the bounded [`task_reference_status_index`] is computed
/// once for the whole projection, not per field. With no row, sidecars are
/// read from the store exactly as the unhydrated projection reads them.
pub(crate) fn task_fields_response_json_projected_hydrated(
    runtime: &Run,
    task: &Task,
    row: Option<&TaskRow>,
    fields: &[String],
    keyed_single: bool,
    status_override: Option<&BTreeMap<String, TaskStatus>>,
) -> Result<Value, OrbitError> {
    let computed_status;
    let status_by_id: Option<&BTreeMap<String, TaskStatus>> = if fields
        .iter()
        .any(|field| matches!(field.as_str(), "resolved_dependencies" | "relations"))
    {
        match status_override {
            Some(index) => Some(index),
            None => {
                computed_status = task_reference_status_index(runtime.stored(), task)?;
                Some(&computed_status)
            }
        }
    } else {
        // Pilot warnings still consult the index when one is supplied.
        status_override
    };
    if fields.len() == 1 && !keyed_single {
        return task_show_field_json_with_row(runtime, task, row, &fields[0], status_by_id);
    }
    let mut object = Map::new();
    for field in fields {
        object.insert(
            field.clone(),
            task_show_field_json_with_row(runtime, task, row, field, status_by_id)?,
        );
    }
    Ok(Value::Object(object))
}

/// Resolve only the referenced task IDs needed by one task projection.
///
/// The list surface already owns a bounded status page and passes its index to
/// [`task_base_json`]. Individual task reads use the same registry projection,
/// bounded to the handful of dependency and relation targets, so they resolve
/// cross-workspace references without hydrating their bundles.
///
/// Relation targets are not always task ids — a `resolves` relation may
/// legitimately point at a friction, ADR, or learning id (e.g.
/// `F2026-05-001`). Only ids that parse as task ids are point-read; other
/// namespaces are skipped rather than sent through `get_task_row`, which
/// rejects them as invalid input instead of reporting them not found.
pub(crate) fn task_reference_status_index(
    runtime: &Stored,
    task: &Task,
) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
    let referenced_ids = task_reference_targets([task]);
    let mut status_by_id = task::task_status_index_for(runtime, &referenced_ids)?;
    task::satisfy_completed_archived_dependencies(runtime, &mut status_by_id, [task]);
    Ok(status_by_id)
}

/// Linked pull requests, lifecycle transitions, run navigability and
/// `readiness.preparing` and active triage/recovery bindings. These are
/// dashboard controls, not part of the shared task record; the dashboard
/// detail and its write responses add them, no other profile does.
fn with_dashboard_extras(
    runtime: &Run,
    task: &Task,
    object: Map<String, Value>,
) -> Result<Value, OrbitError> {
    with_dashboard_extras_from(runtime, task, object, &DashboardPageReads::default())
}

fn with_dashboard_extras_from(
    runtime: &Run,
    task: &Task,
    mut object: Map<String, Value>,
    page: &DashboardPageReads<'_>,
) -> Result<Value, OrbitError> {
    match page.pull_request_links {
        Some(links) => link_pull_requests(&mut object, task, links),
        None => link_pull_requests(&mut object, task, &PullRequestLinks::new(runtime.base())),
    }
    object.insert(
        "status_transitions".to_string(),
        dashboard_status_transitions(runtime, task),
    );
    // ORB-12516: whether `#runs?run_id=` can resolve this task's run *here*.
    // A run recorded against another machine lives in that host's job store, so
    // the detail names the host to inspect instead of linking to nothing. An
    // unrecorded host keeps the historical local link — the provenance line
    // still reads *unknown*, which is what the absent field means.
    object.insert(
        "job_run_navigable".to_string(),
        Value::Bool(job_run_is_locally_navigable(
            runtime.stored().automation_machine_identity(),
            task,
        )),
    );
    let triage = match page.active_triage {
        Some(map) => map.get(&task.id).cloned(),
        None => active_task_triage_map(runtime)?.remove(&task.id),
    };
    if let Some(triage) = triage {
        object.insert("active_triage".to_string(), triage);
    }
    let mut value = Value::Object(object);
    if value.get("readiness").is_some() {
        let preparing = match page.preparing {
            Some(cell) => cell
                .get_or_init(|| tasks_in_pilot_preparation(runtime))
                .contains(&task.id),
            None => tasks_in_pilot_preparation(runtime).contains(&task.id),
        };
        mark_readiness_preparing(&mut value, preparing);
    }
    Ok(value)
}

/// Fill the page of a `github-pr` ref recorded without one, so the
/// dashboard can link every delivered pull request. The refs keep the show
/// projection's current-delivery order (latest `github-pr` first).
pub(crate) fn link_pull_requests(
    object: &mut Map<String, Value>,
    task: &Task,
    links: &PullRequestLinks,
) {
    let mut external_refs = task.external_refs.clone();
    links.link(&mut external_refs);
    let external_refs = ordered_external_refs_for_show(&external_refs);
    object.insert("external_refs".to_string(), json!(external_refs));
}

/// Whether `#runs?run_id=` can resolve this task's run on the
/// machine `local_machine_id` names.
pub(crate) fn job_run_is_locally_navigable(local_machine_id: Option<&str>, task: &Task) -> bool {
    if task.job_run_id.is_none() {
        return false;
    }
    let Some(host) = task.job_run_machine.as_ref() else {
        return true;
    };
    // A recorded host has to *match* to navigate: with no local identity there
    // is nothing to prove the run is here, and an owner-local link would open
    // the wrong thing or nothing. An unrecorded host is handled above.
    local_machine_id.is_some_and(|local| local == host.machine_id)
}

/// Tasks an active task-pilot run is preparing. Their readiness gaps are about
/// to be settled by that run, so the dashboard shows them as preparing. The
/// flag is decoration on a read: a job store that cannot be read leaves every
/// task unmarked rather than failing the task read.
pub(crate) fn tasks_in_pilot_preparation(runtime: &Run) -> BTreeSet<String> {
    TaskAutomation(runtime)
        .pilot_preparation_holders()
        .map(|holders| holders.into_keys().collect())
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "task readiness: active pilot preparations unreadable");
            BTreeSet::new()
        })
}

/// Active triage and recovery run bindings, read once for a dashboard page.
///
/// Preparation checkpoints bind escalation partitions; a final-recovery
/// checkpoint binds an inline recovery, and the backstop's input and prepared
/// output bind its separate run. Crew names come from those recorded choices,
/// never from the task's implementer or current configuration. A pending run
/// can name a task before drawing its crew, in which case `crew` is null.
///
/// The binding is decoration: when an active run's pipeline state cannot be
/// read, this logs a warning and returns no bindings rather than failing the
/// task read or the write that rendered it.
pub(crate) fn active_task_triage_map(runtime: &Run) -> Result<BTreeMap<String, Value>, OrbitError> {
    let workspace = match runtime.base().paths().repo_root.canonicalize() {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(%error, "task triage: workspace path unreadable");
            return Ok(BTreeMap::new());
        }
    };
    let mut by_task = BTreeMap::<String, BTreeMap<String, Value>>::new();
    let mut runs = Vec::new();
    for status in [
        JobRunState::Pending,
        JobRunState::Running,
        JobRunState::Retrying,
    ] {
        match runtime
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                state: Some(status),
                include_steps: false,
                ..Default::default()
            }) {
            Ok(found) => runs.extend(found),
            Err(error) => {
                tracing::warn!(%error, "task triage: active runs unreadable");
                return Ok(BTreeMap::new());
            }
        }
    }
    let run_ids = runs
        .iter()
        .map(|run| run.run_id.clone())
        .collect::<Vec<_>>();
    // One store call for every active run. The exact read stays exact: the
    // lenient page read would treat unreadable JSON as absent and fall back to
    // submitted bindings. An unreadable state fails only this decoration, so
    // every task stays unmarked, the way `tasks_in_pilot_preparation` degrades.
    let states = match TaskJob(runtime).stored_run_states_exact(&run_ids) {
        Ok(states) => states,
        Err(error) => {
            tracing::warn!(%error, "task triage: active run states unreadable");
            return Ok(BTreeMap::new());
        }
    };
    for run in runs {
        let mut bind = |task_id: &str, crew: Option<&str>| {
            by_task.entry(task_id.to_string()).or_default().insert(
                run.run_id.clone(),
                json!({"run_id": run.run_id, "crew": crew}),
            );
        };
        let Some(state) = states.get(&run.run_id).and_then(Option::as_ref) else {
            // Pending runs can be visible before their worker creates
            // pipeline state. Only explicit submitted bindings count.
            if let Some(input) = run.input.as_ref() {
                if run.job_id == BLOCKED_TASK_RECOVERY_JOB {
                    if let Some(id) = input.get("task_id").and_then(Value::as_str) {
                        bind(id, None);
                    }
                } else if run.job_id == ESCALATION_TRIAGE_JOB
                    && let Some(ids) = input.get("task_ids").and_then(Value::as_array)
                {
                    for id in ids.iter().filter_map(Value::as_str) {
                        bind(id, None);
                    }
                }
            }
            continue;
        };
        let recovery_crew = state
            .activity_crew_draws
            .get(FINAL_RECOVERY_CREWS_CONFIG_KEY)
            .or_else(|| state.activity_crew_draws.get(FINAL_RECOVERY_CREWS_KEY))
            .map(|draw| draw.crew.as_str());
        if let Some(recovery) = state.final_recovery.as_ref()
            && recovery.key.run_id == run.run_id
            && recovery.decision.is_none()
        {
            bind(&recovery.task_id, recovery_crew);
        }
        if run.job_id == BLOCKED_TASK_RECOVERY_JOB {
            // The run is bound on submission, including while prepare is
            // pending. Its output names the same task after preparation.
            let prepared = state.step_outputs.iter().find_map(|(index, output)| {
                (state.step_states.get(index) == Some(&JobRunState::Success)
                    && output.get("proceed").is_some())
                .then_some(output)
            });
            if prepared.and_then(|output| output.get("proceed")) == Some(&Value::Bool(false)) {
                continue;
            }
            if let Some(task_id) = prepared
                .and_then(|output| output.pointer("/recovery/task_id"))
                .or_else(|| state.initial_input.get("task_id"))
                .and_then(Value::as_str)
            {
                bind(task_id, recovery_crew);
            }
        } else if run.job_id == ESCALATION_TRIAGE_JOB {
            let prepared = state.step_outputs.iter().find_map(|(index, output)| {
                (state.step_states.get(index) == Some(&JobRunState::Success)
                    && output.get("partitions").is_some()
                    && output.get("tasks").is_some())
                .then_some(output)
            });
            if let Some(prepared) = prepared {
                if prepared.get("workspace_path").and_then(Value::as_str) != workspace.to_str() {
                    continue;
                }
                if let Some(tasks) = prepared.get("tasks").and_then(Value::as_array) {
                    for task in tasks {
                        if let Some(task_id) = task.get("task_id").and_then(Value::as_str) {
                            bind(task_id, task.get("crew").and_then(Value::as_str));
                        }
                    }
                }
            } else if let Some(ids) = state
                .initial_input
                .get("task_ids")
                .and_then(Value::as_array)
            {
                for task_id in ids.iter().filter_map(Value::as_str) {
                    bind(task_id, None);
                }
            }
        }
    }
    Ok(by_task
        .into_iter()
        .map(|(id, runs)| (id, Value::Array(runs.into_values().collect())))
        .collect())
}

/// Add `readiness.preparing` to a projection that carries readiness.
pub(crate) fn mark_readiness_preparing(value: &mut Value, preparing: bool) {
    if let Some(readiness) = value.get_mut("readiness").and_then(Value::as_object_mut) {
        readiness.insert("preparing".to_string(), Value::Bool(preparing));
    }
}

fn governed_status_targets(task: &Task) -> impl Iterator<Item = TaskStatus> {
    let current = task.status;
    STATUS_ORDER.into_iter().filter(move |target| {
        *target != current && task_status_transition_allowed(current, *target)
    })
}

fn dashboard_status_transitions(runtime: &Run, task: &Task) -> Value {
    let transitions = governed_status_targets(task)
        .map(
            |target| match task_status_transition_required_field(runtime, task, target) {
                Ok(field) => json!({ "status": target.to_string(), "required_field": field }),
                Err(error) => {
                    tracing::warn!(
                        task_id = %task.id, %error, "task transition requirements unavailable"
                    );
                    json!({
                        "status": target.to_string(),
                        "required_field_error": "Transition requirements are unavailable."
                    })
                }
            },
        )
        .collect();
    Value::Array(transitions)
}

/// The governed targets alone, for a summary row. `required_field` is deliberately absent rather
/// than `null`: the `done` requirement depends on the task's job run, which the
/// list path no longer reads, so a client that needs the requirement asks the
/// detail endpoint instead of treating "unknown" as "none".
pub(crate) fn summary_status_transitions(task: &Task) -> Value {
    Value::Array(
        governed_status_targets(task)
            .map(|target| json!({ "status": target.to_string() }))
            .collect(),
    )
}

/// The dashboard detail record for `row`: the show record plus the
/// dashboard extras. Kept beside the write projection so the detail
/// and a mutation response enrich a record the same way.
///
/// `page` lends the reads a list page already made for its rows (see
/// [`DashboardPageReads`]). Board details defer decision options; an ordinary
/// standalone detail keeps the locally stored task-show options.
pub(crate) fn task_detail_with_dashboard_extras(
    runtime: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
    page: &DashboardPageReads<'_>,
) -> Result<Value, OrbitError> {
    let mut object = task::observe_task_show_json(runtime, row, status_by_id)?;
    // Task-show details keep locally stored options. Board reads, including
    // the dashboard's selected-task refresh, keep deferred decision summaries.
    if !page.defer_decision_options
        && row
            .history
            .iter()
            .any(|entry| entry.event == orbit_types::task::DECISION_REQUESTED_EVENT)
    {
        let projected = task::observe_local_task_decision_requests_in(
            runtime,
            &row.task,
            &row.history,
            &row.comments,
            &row.artifacts,
            chrono::Utc::now(),
        )?;
        let open = task::open_decisions_compact_json(&projected.requests);
        task::insert_projected_open_decisions(
            &mut object,
            open,
            projected.unreadable_pilot_evidence,
        );
    }
    let mut value = with_dashboard_extras_from(runtime, &row.task, object, page)?;
    if let Some(object) = value.as_object_mut() {
        match page.delivery_attention {
            Some(read) => insert_delivery_attention(object, &row.task.id, Some(read)),
            None => {
                let read = TaskJob(runtime).task_row_delivery_attention(row)?;
                insert_delivery_attention(object, &row.task.id, Some(&read));
            }
        }
        let awaiting = match page.awaiting_approval {
            Some(map) => map.get(&row.task.id).cloned(),
            None => task::cached_awaited_approval(runtime, &row.task, &row.history),
        };
        if let Some(awaiting) = awaiting {
            object.insert("awaiting_approval".to_string(), awaiting);
        }
    }
    Ok(value)
}

/// Add a task's delivery attention, or `delivery_attention_error` when its
/// stored delivery history could not be read, to a projected row or detail.
pub(in crate::app::task) fn insert_delivery_attention(
    object: &mut Map<String, Value>,
    task_id: &str,
    read: Option<&DeliveryAttentionRead>,
) {
    let Some(read) = read else { return };
    if let Some(attention) = read.attention.get(task_id) {
        object.insert("delivery_attention".to_string(), attention.clone());
    }
    if let Some(error) = read.unavailable.get(task_id) {
        object.insert("delivery_attention_error".to_string(), error.clone());
    }
}
