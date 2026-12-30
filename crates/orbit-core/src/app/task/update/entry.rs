use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_engine::TaskActivityUpdate;
use orbit_types::identity::{all_agent_families, infer_agent_family_from_model};
use orbit_types::task::{CrewSource, Task, TaskHistoryEntry, TaskStatus};

use crate::app::task::CreationCrewAssignment;
use crate::app::task::decision::{ActAllows, ActCouncils};
use crate::app::task::is_automation_actor;
use crate::app::task::what_landed::TaskLanding;
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskRow, TaskUpdateIdentity, TaskUpdateParams};
use crate::runtime::Run;

/// Which lifecycle rules a status change on this write must satisfy
/// [ORB-12245].
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum StatusAuthority {
    /// In-process callers that own their own transition rules: the delivery
    /// pipeline's activities, which compare-and-set against the status they
    /// observed, and Core use cases such as an archive.
    #[default]
    Internal,
    /// Attributed operator and agent surfaces — the CLI `task update`, the
    /// dashboard, and the registered `orbit.task.update` tool. The lifecycle
    /// table and local run ownership decide, except that an operator's move of
    /// a human crew's task skips the table and its evidence gates.
    Lifecycle,
    /// A human overriding the table or local run ownership from the bare CLI or the dashboard,
    /// recorded in task history as
    /// [`FORCED_STATUS_EVENT`](crate::app::task::transition::FORCED_STATUS_EVENT).
    Forced,
}

#[derive(Default)]
pub(super) struct TaskUpdateContext {
    pub(super) status_note: Option<String>,
    pub(super) status_decision: Option<orbit_types::task::TaskDecision>,
    pub(super) actor_override: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) model: Option<String>,
    pub(super) artifact_owner: Option<String>,
    pub(super) expected_status: Option<TaskStatus>,
    pub(super) status_authority: StatusAuthority,
    pub(super) calling_run_id: Option<String>,
    /// Trusted entrypoint authority; task/tool input cannot populate it.
    pub(super) operator_decision_authority: bool,
    /// The write comes from a surface whose caller is not a proven operator.
    /// It is held to an agent's rules whether or not it names one.
    pub(super) unproven_caller: bool,
    /// Orbit's own deterministic writer: artifacts record
    /// [`ArtifactWriter::System`](orbit_types::task::ArtifactWriter::System).
    /// Only `update_task_as_system` sets it.
    pub(super) system_writer: bool,
    /// A move into `in-progress` by a caller that is not a trusted operator
    /// starts work, so it is written as a `started` event and the store runs
    /// the execution-claim footprint guard, as the tool surface does. Only the
    /// attributed CLI entry point sets it.
    pub(super) guard_work_start: bool,
    /// The write comes from the agent-callable tool surface, whose approval
    /// of a proposal is narrower than an operator's.
    pub(super) tool_surface: bool,
    /// A close from review as done must show a landing or state a reason.
    /// Set by the entry points a person or an agent closes a task through;
    /// Orbit's own completions and answered decisions carry their evidence.
    pub(super) asks_landing: bool,
    /// Landing observed before an enclosing resident audit lock, including an absent observation.
    pub(super) observed_landing: Option<Option<TaskLanding>>,
    /// Published backlog-return preservation authenticated before an enclosing
    /// task write lock (for decision answers), so no forge or remote Git call
    /// runs under the lock.
    pub(super) authenticated_backlog_preservation: Option<Option<TaskHistoryEntry>>,
}

/// What an applied update established for its caller.
pub(crate) struct AppliedTaskUpdate {
    pub(crate) task: Task,
    /// The post-write row, when the write left it current.
    pub(crate) row: Option<TaskRow>,
    /// Task-pilot blocker warnings, when this write approved a proposal.
    pub(crate) approval_warnings: Vec<String>,
}

impl From<Task> for AppliedTaskUpdate {
    fn from(task: Task) -> Self {
        Self {
            task,
            row: None,
            approval_warnings: Vec::new(),
        }
    }
}

/// A locked write's result plus what the after-lock side effects need: the
/// status it replaced and the status note it recorded.
///
/// `row` is the post-write bundle when that write did not attach evidence.
/// A later status transition can append history outside the lock, so callers
/// drop the row when the status changed and read again for a full response.
pub(super) struct LockedTaskUpdate {
    pub(super) task: Task,
    pub(super) row: Option<TaskRow>,
    pub(super) previous_status: TaskStatus,
    pub(super) status_note: Option<String>,
    pub(super) approval_warnings: Vec<String>,
    pub(super) needs_search_index: bool,
}

pub(crate) struct ValidatedTaskFieldEdits {
    pub(crate) params: TaskUpdateParams,
    /// Set when this write assigned a crew explicitly or drew a replacement;
    /// the caller includes the draw source in the change history [ORB-12717].
    pub(crate) crew_assignment: Option<CreationCrewAssignment>,
    pub(crate) crew_source: Option<Option<CrewSource>>,
    pub(crate) crew_redraw_history: Option<TaskHistoryEntry>,
    /// Set when this write changes `granted_tools`: the stored grant it
    /// replaces and the run/claim state the change window admitted it in.
    pub(crate) granted_tools_change: Option<(Vec<String>, String)>,
}

/// Who is editing an existing task's fields [ORB-16872].
///
/// Built from the same signals as `operator_write` in `update_task_locked`:
/// decision authority, canonical agent and model, the automation-actor label,
/// and whether this process declares an agent envelope. An attributed agent
/// or model is an agent writer even when that envelope is absent, which is
/// how a user-launched MCP server calls tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskFieldWriter {
    /// May add `skip-review` and `skip-validation`.
    Operator,
    /// Attributed agent or tool writer, any writer inside an agent envelope,
    /// or a surface's caller that is not a proven operator.
    Agent,
    /// In-process machinery that is neither an operator nor an agent.
    Machinery,
}

impl ActCouncils<'_> {
    /// The holder write of an act council's approval: the answer comment, and
    /// the completion once every approved act applied. The writer is
    /// `act:council`, an automation actor; only the council's own answer entry
    /// calls this, after admitting the approval against the host's table.
    pub(crate) fn write_holder(
        &self,
        id: &str,
        params: TaskUpdateParams,
    ) -> Result<Task, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        super::locked::update_task_with_context(
            rt,
            id,
            params,
            machine_act_holder_context(orbit_types::task::ACT_COUNCIL_ACTOR),
        )
    }

    /// [`Self::write_holder`] for a caller holding the task's write lock,
    /// returning post-lock side effects to run after the lock is released.
    pub(crate) fn write_holder_deferring_effects(
        &self,
        id: &str,
        params: TaskUpdateParams,
    ) -> Result<(Task, super::locked::DeferredTaskUpdateEffects), OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let (applied, effects) = super::locked::update_task_applied_deferring_effects(
            rt,
            id,
            params,
            machine_act_holder_context(orbit_types::task::ACT_COUNCIL_ACTOR),
        )?;
        Ok((applied.task, effects))
    }
}

impl ActAllows<'_> {
    /// The holder write of a pre-approved line's settlement: the answer
    /// comment, and the completion once its run applied. The writer is
    /// `act:allow`, an automation actor; only the line's own answer entry
    /// calls this, after admitting the line against the host's list.
    pub(crate) fn write_holder(
        &self,
        id: &str,
        params: TaskUpdateParams,
    ) -> Result<Task, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        super::locked::update_task_with_context(
            rt,
            id,
            params,
            machine_act_holder_context(orbit_types::task::ACT_ALLOW_ACTOR),
        )
    }

    /// [`Self::write_holder`] for a caller holding the task's write lock,
    /// returning post-lock side effects to run after the lock is released.
    pub(crate) fn write_holder_deferring_effects(
        &self,
        id: &str,
        params: TaskUpdateParams,
    ) -> Result<(Task, super::locked::DeferredTaskUpdateEffects), OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let (applied, effects) = super::locked::update_task_applied_deferring_effects(
            rt,
            id,
            params,
            machine_act_holder_context(orbit_types::task::ACT_ALLOW_ACTOR),
        )?;
        Ok((applied.task, effects))
    }
}

/// How a machine approver of an act request writes its holder: as `actor`,
/// an automation actor, with an internal status move.
fn machine_act_holder_context(actor: &'static str) -> TaskUpdateContext {
    TaskUpdateContext {
        actor_override: Some(actor.to_string()),
        status_authority: StatusAuthority::Internal,
        ..Default::default()
    }
}

/// The in-crate task setter. Status changes are *not* checked against the
/// lifecycle table here: callers are Core's own use cases, which either
/// change no status or own the transition themselves. Everything outside
/// this crate goes through a guarded entry point below.
pub(crate) fn update_task(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    super::locked::update_task_with_context(rt, id, params, TaskUpdateContext::default())
}

/// Internal status transition that preserves the caller's operator identity
/// (for example plain archival, which bypasses the lifecycle table while
/// letting an operator end a reopening hold).
pub(in crate::app::task) fn update_task_internal_with_identity(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let operator = identity.is_operator();
    super::locked::update_task_with_context(
        rt,
        id,
        params,
        TaskUpdateContext {
            agent: identity.agent,
            model: identity.model,
            status_authority: StatusAuthority::Internal,
            operator_decision_authority: operator,
            unproven_caller: !operator,
            ..Default::default()
        },
    )
}

/// Update a task for this process's own caller, held to the lifecycle.
pub(crate) fn update_task_for_process(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    let identity = TaskUpdateIdentity::of_process(rt, agent, model);
    Ok(update_task_with_identity_and_note_applied(rt, id, params, identity, None)?.task)
}

/// A fixture's update: the operator's, unless it names an agent or a model.
#[cfg(feature = "test-support")]
pub fn update_task_with_identity(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    let identity = TaskUpdateIdentity {
        agent,
        model,
        operator: true,
    };
    Ok(update_task_with_identity_and_note_applied(rt, id, params, identity, None)?.task)
}

pub(in crate::app::task) fn update_task_with_identity_and_note_applied(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    update_task_with_identity_and_note_observed(rt, id, params, identity, status_note, None)
}

pub(in crate::app::task) fn update_task_with_identity_and_note_observed(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
    observed_landing: Option<Option<TaskLanding>>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let operator = identity.is_operator();
    super::locked::update_task_applied(
        rt,
        id,
        params,
        TaskUpdateContext {
            status_note,
            agent: identity.agent,
            model: identity.model,
            status_authority: StatusAuthority::Lifecycle,
            operator_decision_authority: operator,
            unproven_caller: !operator,
            guard_work_start: true,
            asks_landing: true,
            observed_landing,
            ..Default::default()
        },
    )
}

/// Apply a person's mutation under an explicit human label, as the operator:
/// an answered decision, or a write its own governed entry point admitted.
/// Agent-facing callers name themselves in a [`TaskUpdateIdentity`], whose provenance
/// is validated as a canonical agent family.
pub fn update_task_as_human(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    actor_label: String,
) -> Result<Task, OrbitError> {
    update_task_with_label(rt, id, params, actor_label, true)
}

/// [`update_task_as_human`] for a caller holding the task's write lock (a
/// decision answer): uses `authenticated_backlog_preservation` when the caller
/// already authenticated a published backlog return before the lock, and
/// returns post-lock side effects (resolves and PR closure) to run after the
/// caller releases the lock.
pub(crate) fn update_task_as_human_deferring_effects(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    actor_label: String,
    authenticated_backlog_preservation: Option<Option<TaskHistoryEntry>>,
) -> Result<(Task, super::locked::DeferredTaskUpdateEffects), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let (applied, effects) = super::locked::update_task_applied_deferring_effects(
        rt,
        id,
        params,
        TaskUpdateContext {
            actor_override: Some(actor_label),
            status_authority: StatusAuthority::Lifecycle,
            operator_decision_authority: true,
            unproven_caller: false,
            authenticated_backlog_preservation,
            ..Default::default()
        },
    )?;
    Ok((applied.task, effects))
}

/// Comment on a task from the dashboard. The comment keeps its author's label
/// whoever sends it. The label proves nothing: what the comment decides
/// follows `operator`, the session's own answer.
pub(in crate::app::task) fn comment_from_dashboard(
    rt: &Run,
    id: &str,
    message: String,
    author: String,
    operator: bool,
) -> Result<Task, OrbitError> {
    let params = TaskUpdateParams {
        comment: Some(message),
        ..Default::default()
    };
    update_task_with_label(rt, id, params, author, operator)
}

fn update_task_with_label(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    actor_label: String,
    operator: bool,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    super::locked::update_task_with_context(
        rt,
        id,
        params,
        TaskUpdateContext {
            actor_override: Some(actor_label),
            status_authority: StatusAuthority::Lifecycle,
            operator_decision_authority: operator,
            unproven_caller: !operator,
            ..Default::default()
        },
    )
}

/// Bookkeeping status move for a precedent answer or its reversal.
///
/// Internal authority, actor `precedent`, and the precedent bookkeeping
/// note. This is not the human funnel: it does not record a human-crew
/// bypass, and the note keeps the move from permanently superseding the
/// decision request.
pub(crate) fn update_task_as_precedent(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
) -> Result<Task, OrbitError> {
    update_task_as_decision_automation(rt, id, params, orbit_types::task::PRECEDENT_ACTOR)
}

/// Apply the bookkeeping write of an automation decision answer (the
/// `precedent` or `model` actor) or its reversal, writing as `actor`.
/// Status moves carry the bookkeeping note, so a reversal that restores
/// the status makes the request readable as open again.
pub(crate) fn update_task_as_decision_automation(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    actor: &str,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    super::locked::update_task_with_context(
        rt,
        id,
        params,
        TaskUpdateContext {
            status_note: Some(orbit_types::task::PRECEDENT_BOOKKEEPING_NOTE.to_string()),
            actor_override: Some(actor.to_string()),
            status_authority: StatusAuthority::Internal,
            ..Default::default()
        },
    )
}

/// [`update_task_with_identity`] past the lifecycle.
#[cfg(feature = "test-support")]
pub fn force_update_task_with_identity(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    let identity = TaskUpdateIdentity {
        agent,
        model,
        operator: true,
    };
    Ok(force_update_task_with_identity_and_note_applied(rt, id, params, identity, None)?.task)
}

/// The human escape hatch behind `orbit task update --force`: apply the
/// update even when the lifecycle table or local run ownership refuses
/// the status change, and record the override in task history.
///
/// Only the two human surfaces reach this: the task command, and the
/// dashboard's `PATCH /api/tasks/:id` with `force: true`. The registered
/// `orbit.task.update` tool refuses a `force` argument outright, and the
/// update refuses an `identity` that is not an operator's.
pub(in crate::app::task) fn force_update_task_with_identity_and_note_applied(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    force_update_task_with_identity_and_note_observed(rt, id, params, identity, status_note, None)
}

pub(in crate::app::task) fn force_update_task_with_identity_and_note_observed(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
    observed_landing: Option<Option<TaskLanding>>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let operator = identity.is_operator();
    super::locked::update_task_applied(
        rt,
        id,
        params,
        TaskUpdateContext {
            status_note,
            agent: identity.agent,
            model: identity.model,
            status_authority: StatusAuthority::Forced,
            operator_decision_authority: operator,
            unproven_caller: !operator,
            asks_landing: true,
            observed_landing,
            ..Default::default()
        },
    )
}

/// Deterministic task machinery writes as the system, even when the
/// runtime was opened by a human. Keep run ownership separate from the
/// mutation's author; agent-facing writes use `update_task_with_owner`.
pub(crate) fn update_task_as_system(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    owner: Option<String>,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    super::locked::update_task_with_context(
        rt,
        id,
        params,
        TaskUpdateContext {
            actor_override: Some(SYSTEM_ACTOR_LABEL.to_string()),
            artifact_owner: owner,
            status_authority: StatusAuthority::Lifecycle,
            system_writer: true,
            ..Default::default()
        },
    )
}

pub(crate) fn update_task_with_owner(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
    owner: Option<String>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    update_task_with_owner_observed(rt, id, params, identity, status_note, owner, None)
}

pub(crate) fn update_task_with_owner_observed(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
    owner: Option<String>,
    observed_landing: Option<Option<TaskLanding>>,
) -> Result<AppliedTaskUpdate, OrbitError> {
    let unproven_caller = !identity.is_operator();
    super::locked::update_task_applied(
        rt,
        id,
        params,
        TaskUpdateContext {
            status_note,
            agent: identity.agent,
            model: identity.model,
            artifact_owner: owner,
            status_authority: StatusAuthority::Lifecycle,
            unproven_caller,
            tool_surface: true,
            asks_landing: true,
            observed_landing,
            ..Default::default()
        },
    )
}

/// Apply an activity update on the coordination owner. Claimed workers
/// must use the engine host's owner route; replica runtimes cannot write locally.
pub fn update_task_from_activity(
    rt: &Run,
    id: &str,
    update: TaskActivityUpdate,
) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let TaskActivityUpdate {
        status,
        expected_status,
        execution_summary,
        comment,
        note,
        status_decision,
        agent,
        model,
        calling_run_id,
    } = update;
    super::locked::update_task_with_context(
        rt,
        id,
        TaskUpdateParams {
            execution_summary,
            comment,
            status: Some(status),
            ..Default::default()
        },
        TaskUpdateContext {
            status_note: note,
            status_decision,
            actor_override: Some(SYSTEM_ACTOR_LABEL.to_string()),
            agent,
            model,
            expected_status: Some(expected_status),
            calling_run_id,
            ..Default::default()
        },
    )
}

/// Classify `writer` for shared field admission.
///
/// `unproven_caller` marks a surface's caller that is not a proven operator:
/// it is held to an agent's rules, so leaving out a name gains nothing.
///
/// A non-empty canonical agent, or a model that names or infers an agent
/// family, is an agent writer. A bare label such as `human` is not: trusted
/// in-process callers store that label in the model slot without attributing
/// an agent.
pub(crate) fn task_field_writer(
    operator_decision_authority: bool,
    unproven_caller: bool,
    canonical_agent: Option<&str>,
    canonical_model: Option<&str>,
    actor_label: &str,
) -> TaskFieldWriter {
    if unproven_caller
        || agent_context_declared(&orbit_common::Env::capture())
        || attributed_agent_identity(canonical_agent, canonical_model)
    {
        TaskFieldWriter::Agent
    } else if operator_decision_authority && !is_automation_actor(actor_label) {
        TaskFieldWriter::Operator
    } else {
        TaskFieldWriter::Machinery
    }
}

/// Whether this identity is an agent family or a model string that infers one.
pub(super) fn attributed_agent_identity(agent: Option<&str>, model: Option<&str>) -> bool {
    let names_agent = |value: &str| {
        let value = value.trim();
        !value.is_empty()
            && (all_agent_families()
                .iter()
                .any(|family| value.eq_ignore_ascii_case(family))
                || infer_agent_family_from_model(value).is_some())
    };
    agent.is_some_and(names_agent) || model.is_some_and(names_agent)
}
