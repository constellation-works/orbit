//! The dashboard's task rows and task detail. A detail builds on the show
//! record every read surface shares
//! ([`task_show_json`](crate::app::task::task_show_json)) and adds
//! only the dashboard's own extras, through the shared core enrichment. List
//! rows and the detail both carry the same `riskiness` object, estimated
//! from one [`TaskRiskinessEstimator`] the dashboard caches and lends each read.

use orbit_types::identity::HumanCrew;
use orbit_types::task::{TaskPilotState, task_base_json};
use serde_json::{Map, Value, json};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::write::insert_delivery_attention;
use crate::app::port::TaskAgent;
use crate::app::port::TaskAutomation;
use crate::app::port::TaskJob;
use crate::app::task::DeliveryAttentionRead;
use crate::app::task::pilot;
use crate::app::task::{
    DashboardPageReads, job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    summary_status_transitions, task_detail_with_dashboard_extras, tasks_in_pilot_preparation,
};
use crate::app::task::{PullRequestLinks, TaskOsReadout, TaskRow};
use crate::app::task::{TASK_RISKINESS_ESTIMATOR_VERSION, TaskRiskinessEstimator};
use crate::app::task::{TaskAgentPort, TaskAutomationPort, TaskRunReadPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::engine::ConfiguredCrewRegistryProjection;
use crate::{OrbitError, ResolvedCrewProjection, Task, TaskStatus};

/// Marker the list rows carry so a client can tell a summary from the full
/// projection without probing for absent keys.
const TASK_SUMMARY_PROJECTION: &str = "summary";

/// The prose a summary row leaves to the detail endpoint. Everything else in
/// [`task_to_json`] is a scalar or a short list a list consumer filters on
/// (bridge's `orbit_task_list` reads `dependencies`, `resolved_dependencies`,
/// `context_files`, `parent_id` and `job_run_id` off the list rows).
const TASK_SUMMARY_OMITTED_BODIES: [&str; 4] = [
    "description",
    "plan",
    "execution_summary",
    "acceptance_criteria",
];

/// One request's worth of list-row rendering state.
///
/// DANI-10391: a list page used to render every row through
/// the full record projection, so fifty rows meant fifty serialised descriptions,
/// plans, comment and history logs, fifty crew-registry rebuilds, and one to
/// four store lookups per row (job runs behind the `done` evidence check and
/// the run-recorded crew, plus the review ledger). The dashboard reads none of
/// that until a row is expanded, and it fetches `GET /api/tasks/:id` for the
/// expansion. A summary row therefore carries the identifying and sortable
/// fields, counts in place of the bodies, the governed status targets without
/// their evidence requirement, whether the linked run is navigable on this
/// machine, and a crew resolved purely from the registry built once here —
/// never a store call per row. Navigability uses the machine id captured with
/// the registry and the row's own `job_run_id` / `job_run_machine`.
pub(super) struct TaskListProjection {
    registry: ConfiguredCrewRegistryProjection,
    os_readout: Result<TaskOsReadout, String>,
    local_machine_id: Option<String>,
    delivery_attention: DeliveryAttentionRead,
    awaiting_approval: BTreeMap<String, Value>,
    /// The branch each row's local run recorded, read once for the page.
    run_branches: BTreeMap<String, String>,
    /// Read once, on the page's first proposed or backlog row.
    preparing: OnceCell<BTreeSet<String>>,
    pilot: OnceCell<TaskPilotState>,
    active_triage: OnceCell<Result<BTreeMap<String, Value>, String>>,
    /// Reads the origin remote once, on the page's first unlinked PR ref.
    pull_request_links: PullRequestLinks,
    /// The page's riskiness model; `None` when it is unavailable.
    riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
}

impl TaskListProjection {
    pub(super) fn new(runtime: &Host) -> Self {
        Self {
            registry: runtime.base().configured_crew_registry_projection(),
            os_readout: TaskOsReadout::new(runtime).map_err(|error| error.to_string()),
            local_machine_id: runtime
                .stored()
                .automation_machine_identity()
                .map(str::to_string),
            delivery_attention: DeliveryAttentionRead::default(),
            awaiting_approval: BTreeMap::new(),
            run_branches: BTreeMap::new(),
            preparing: OnceCell::new(),
            pilot: OnceCell::new(),
            active_triage: OnceCell::new(),
            pull_request_links: PullRequestLinks::new(runtime.base()),
            riskiness: None,
        }
    }

    pub(super) fn with_riskiness(mut self, model: Option<Arc<dyn TaskRiskinessEstimator>>) -> Self {
        self.riskiness = model;
        self
    }

    /// The branch each task's run recorded (`Core::local_run_branches`),
    /// so a row can carry `job_run_branch` for the dashboard's quick filter.
    pub(super) fn with_run_branches(mut self, branches: BTreeMap<String, String>) -> Self {
        self.run_branches = branches;
        self
    }

    pub(super) fn with_delivery_attention(mut self, read: DeliveryAttentionRead) -> Self {
        self.delivery_attention = read;
        self
    }

    pub(super) fn with_awaiting_approval(mut self, map: BTreeMap<String, Value>) -> Self {
        self.awaiting_approval = map;
        self
    }

    /// The reads this page made for its rows, lent to the detail it bundles.
    /// Call after rendering the detail's own row: the active-triage map is
    /// lent only once a row has read it successfully, and the detail reads
    /// it itself otherwise.
    pub(super) fn detail_page_reads(&self) -> DashboardPageReads<'_> {
        DashboardPageReads {
            defer_decision_options: true,
            pull_request_links: Some(&self.pull_request_links),
            active_triage: self.active_triage.get().and_then(|read| read.as_ref().ok()),
            preparing: Some(&self.preparing),
            delivery_attention: Some(&self.delivery_attention),
            awaiting_approval: Some(&self.awaiting_approval),
        }
    }

    /// `runtime` is the one this projection was built from; it is read only
    /// for pilot evidence, pilot preparation and active triage/recovery bindings.
    pub(super) fn row_to_json(
        &self,
        runtime: &Run,
        row: &TaskRow,
        status_by_id: &BTreeMap<String, TaskStatus>,
    ) -> Result<Value, OrbitError> {
        let task = &row.task;
        let mut object = task_to_json(
            task,
            status_by_id,
            &self.pull_request_links,
            *self
                .pilot
                .get_or_init(|| TaskAutomation(runtime).task_pilot_state()),
        );
        object.insert(
            "not_before".into(),
            json!(task.not_before.map(orbit_types::task::format_not_before)),
        );
        // The recorded hold, so a list can say what a held task waits for.
        // Who set it and when stay on the task itself.
        if let Some(hold) = &task.hold {
            object.insert(
                "hold".into(),
                json!({"reason": hold.reason, "until": hold.until}),
            );
        }
        if let Some(at) = task.not_before {
            object.insert(
                "scheduled_hold".into(),
                json!(
                    task.status == TaskStatus::Backlog
                        && at > chrono::Utc::now()
                        && !orbit_types::task::schedule_overridden(&row.history, at)
                ),
            );
        }
        if row
            .history
            .iter()
            .any(|entry| entry.event == orbit_types::task::DECISION_REQUESTED_EVENT)
        {
            let projected = super::observe_local_task_decision_requests_in(
                runtime,
                task,
                &row.history,
                &row.comments,
                &row.artifacts,
                chrono::Utc::now(),
            )?;
            let open = super::open_decision_summaries_json(&projected.requests);
            super::insert_projected_open_decisions(
                &mut object,
                open,
                projected.unreadable_pilot_evidence,
            );
        }
        object.insert(
            "pilot_warnings".into(),
            json!(pilot::observe_task_pilot_warning_findings(
                runtime.stored(),
                task,
                &row.comments
            )),
        );
        self.os_readout
            .as_ref()
            .map_err(|error| OrbitError::Execution(error.clone()))?
            .insert_into(task, &mut object);
        for body in TASK_SUMMARY_OMITTED_BODIES {
            object.remove(body);
        }
        object.insert(
            "projection".to_string(),
            Value::String(TASK_SUMMARY_PROJECTION.to_string()),
        );
        object.insert("comment_count".to_string(), json!(row.comments.len()));
        object.insert(
            "history_count".to_string(),
            json!(super::record_json::visible_history(task, &row.history).len()),
        );
        object.insert("artifact_count".to_string(), json!(row.artifacts.len()));
        object.insert(
            "status_transitions".to_string(),
            summary_status_transitions(task),
        );
        if let Some(projection) = registry_crew_projection(&self.registry, task) {
            object.insert("resolved_crew".to_string(), Value::String(projection.name));
            object.insert("crew_model".to_string(), Value::String(projection.model));
        }
        let human = explicit_task_crew(task).and_then(|name| {
            self.registry
                .human_crews
                .iter()
                .find(|human| human.name == name)
        });
        stamp_human_crew(&mut object, human);
        // Same decision as the detail projection. The list used to omit the
        // flag, and the dashboard treats a missing value as permission to
        // link `#runs?run_id=` on this host.
        object.insert(
            "job_run_navigable".to_string(),
            Value::Bool(job_run_is_locally_navigable(
                self.local_machine_id.as_deref(),
                task,
            )),
        );
        if let Some(branch) = self.run_branches.get(&task.id) {
            object.insert("job_run_branch".to_string(), json!(branch));
        }
        insert_delivery_attention(&mut object, &task.id, Some(&self.delivery_attention));
        if let Some(awaiting) = self.awaiting_approval.get(&task.id) {
            object.insert("awaiting_approval".to_string(), awaiting.clone());
        }
        let triage = self
            .active_triage
            .get_or_init(|| {
                super::active_task_triage_map(runtime).map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(|error| OrbitError::Execution(error.clone()))?;
        if let Some(triage) = triage.get(&task.id) {
            object.insert("active_triage".to_string(), triage.clone());
        }
        object.insert(
            "riskiness".to_string(),
            task_riskiness_json(self.riskiness.as_deref(), task),
        );
        let mut value = Value::Object(object);
        if value.get("readiness").is_some() {
            let preparing = self
                .preparing
                .get_or_init(|| tasks_in_pilot_preparation(runtime))
                .contains(&task.id);
            mark_readiness_preparing(&mut value, preparing);
        }
        Ok(value)
    }
}

/// The shared base task projection with the dashboard's one change to it:
/// `links` fills the page of a `github-pr` ref recorded without one, so the
/// dashboard can link every delivered pull request.
pub(super) fn task_to_json(
    task: &Task,
    status_by_id: &BTreeMap<String, TaskStatus>,
    links: &PullRequestLinks,
    pilot: TaskPilotState,
) -> Map<String, Value> {
    let mut object = task_base_json(task, status_by_id, pilot);
    link_pull_requests(&mut object, task, links);
    object
}

/// Stamp `human_crew` (`{name, description}`) on a task object whose `crew`
/// names a human crew, and leave it off otherwise. The owning workspace's
/// registry classifies the task here, so a client never has to guess from a
/// crew name: the aggregate view mixes workspaces that configure the same
/// name as an agent crew in one and a human crew in another, and carries no
/// crew registry of its own.
pub fn stamp_human_crew(object: &mut Map<String, Value>, human: Option<&HumanCrew>) {
    object.remove("human_crew");
    if let Some(human) = human {
        object.insert(
            "human_crew".to_string(),
            json!({ "name": human.name, "description": human.description }),
        );
    }
}

/// [`stamp_human_crew`] for a task object built outside the list projection,
/// classified by `runtime`'s registry from the object's own `crew` value.
pub(super) fn stamp_human_crew_from_runtime(runtime: &Host, object: &mut Map<String, Value>) {
    let human = runtime.human_crew(object.get("crew").and_then(Value::as_str));
    stamp_human_crew(object, human.as_ref());
}

/// A task's `riskiness` object: the model's estimate, or `unavailable` with
/// a null probability when no model could be built.
pub(super) fn task_riskiness_json(
    model: Option<&dyn TaskRiskinessEstimator>,
    task: &Task,
) -> Value {
    let unavailable = || {
        json!({
            "estimator_version": TASK_RISKINESS_ESTIMATOR_VERSION,
            "state": "unavailable",
            "probability": null,
        })
    };
    let Some(model) = model else {
        return unavailable();
    };
    model.estimate_json(task).unwrap_or_else(|error| {
        tracing::warn!(task_id = %task.id, %error, "riskiness estimate not serialisable");
        unavailable()
    })
}

/// `GET /api/tasks/:id`: the show record plus the dashboard extras — linked
/// pull requests, the lifecycle transitions with their evidence requirements,
/// run navigability and `readiness.preparing` — and, for a proposed task
/// held by pilot warnings or a blocked task, `escalation_triage`: whether
/// the details panel's Triage action may submit now, and why not. A blocked
/// task, or a task whose latest delivery run is held, also carries
/// `why_stuck`. A task with a linked run carries `job_run_worktree`: the
/// run's recorded branch and worktree path on its execution machine. A task
/// that was piloted, reviewed or recovered carries `handled_by`: those hands
/// in time order, each derived from a durable record, and `recorded_crews`
/// names the crew each stored attribution field (`created_by`, `planned_by`,
/// `implemented_by`, `orchestrator`) establishes. Every task carries
/// `riskiness`, as its list row does, and an active triage/recovery binding
/// carries `active_triage` on both surfaces. A task assigned to a human crew
/// carries `human_crew` (`{name, description}`) on both surfaces and on every
/// dashboard write response.
///
/// `page` lends the workspace-wide reads a list page already made when the
/// list bundles this detail ([`TaskListProjection::detail_page_reads`]), so
/// the bundled request does not scan them twice; `GET /api/tasks/:id` passes
/// the default.
pub(super) fn task_detail_json(
    runtime: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
    riskiness: Option<&dyn TaskRiskinessEstimator>,
    page: &DashboardPageReads<'_>,
    include_candidate: bool,
) -> Result<Value, OrbitError> {
    let mut value = task_detail_with_dashboard_extras(runtime, row, status_by_id, page)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "riskiness".to_string(),
            task_riskiness_json(riskiness, &row.task),
        );
        stamp_human_crew_from_runtime(runtime.host(), object);
        let job = TaskJob(runtime);
        job.attach_task_run_detail(row, object)?;
        // Detail-only: the piloted, reviewed and recovered hands read pilot
        // runs, the review ledger and recovery invocations.
        let agent = TaskAgent(runtime.host());
        let hands = agent.task_handled_by(row);
        if !hands.is_empty() {
            object.insert("handled_by".to_string(), Value::Array(hands));
        }
        let recorded_crews = agent.task_recorded_crews(&row.task);
        if !recorded_crews.is_empty() {
            object.insert("recorded_crews".to_string(), Value::Object(recorded_crews));
        }
        if include_candidate {
            match super::task_has_discardable_candidate(runtime, &row.task) {
                Ok(published) => {
                    object.insert("published_candidate".to_string(), Value::Bool(published));
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        task_id = %row.task.id,
                        "task candidate evidence unreadable"
                    );
                }
            }
        }
        job.attach_why_stuck(row, object)?;
    }
    Ok(value)
}

/// Registry-only crew resolution for summary rows: the task's explicit crew
/// when the registry still configures it, otherwise the configured default,
/// otherwise nothing.
///
/// This is the dashboard-only display rule the shared read contract
/// (`Core::task_crew_read`, which the detail serves) names as its
/// exception: the run-recorded crew needs a job-run read, which is exactly the
/// per-row lookup the list path gives up, so a summary row never reports
/// `crew_unresolved` and shows the default for a crew this host no longer
/// configures. The dashboard reads `resolved_crew` only for a task with no
/// explicit crew, and flags a stale explicit crew itself.
fn registry_crew_projection(
    registry: &ConfiguredCrewRegistryProjection,
    task: &Task,
) -> Option<ResolvedCrewProjection> {
    let explicit = explicit_task_crew(task);
    let selected = explicit
        .filter(|name| {
            let base = orbit_types::identity::crew_reference_base(name);
            registry.crews.iter().any(|crew| crew.name == base)
        })
        .or(registry.default_crew.as_deref())?;
    let base = orbit_types::identity::crew_reference_base(selected);
    registry
        .crews
        .iter()
        .find(|crew| crew.name == base)
        .map(|crew| ResolvedCrewProjection {
            name: selected.to_string(),
            model: crew.model.clone(),
        })
}

fn explicit_task_crew(task: &Task) -> Option<&str> {
    task.crew
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
