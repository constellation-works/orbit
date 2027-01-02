use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_store::contract::TaskCreateParams as StoreTaskCreateParams;
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::identity::{Crew, all_agent_families};
use orbit_types::task::{
    GRANTED_TOOLS_FIELD, OrchestratorModelSource, REQUIRES_LABELS_FIELD, Task, TaskOrigin,
    TaskStatus, TaskType, normalize_host_labels, normalize_required_tools,
    normalize_task_dependencies, normalize_task_tags, validate_os_tags,
};
use orbit_types::tool::{TOOL_ACTION_SEPARATOR, tool_family_action, tool_requirement_name};

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::CreationCrewAssignment;
use crate::app::task::refuse_filed_readiness_waiver;
use crate::app::task::{
    SYSTEM_ACTOR_LABEL, TaskAddParams, TaskCrewPoolPort, TaskDispatchPort,
    TaskRecordUpdateParams as StoreTaskUpdateParams, TaskRecords, authored_role_value,
    build_task_comments, crew_assigned_history, effective_actor_label,
    normalize_context_files_for_write,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::host_label::refuse_unservable_labels;

const AUTO_TASK_TITLE_PREFIX: &str = "[auto-task] ";

/// Task-finding provenance in canonical precedence order. When several tags
/// are present, the first mapping wins regardless of caller-provided tag order.
const TASK_PROVENANCE_TITLE_PREFIXES: &[(&str, &str)] = &[
    ("qa-sweep", "[qa-sweep] "),
    ("security-review", "[security-review] "),
    ("code-review", "[code-review] "),
    ("friction-curation", "[friction-curation] "),
];

/// Longest explicit `orchestrator_model` a create accepts.
const MAX_ORCHESTRATOR_MODEL_LEN: usize = 128;

/// Optional creation metadata beside a task's params. The default carries none.
#[derive(Debug, Default)]
pub struct TaskAddOptions<'a> {
    /// Agent family that files the task; canonicalized with `model`.
    pub agent: Option<String>,
    /// Model id of the filing agent.
    pub model: Option<String>,
    /// Key a keyed create reserves before it writes; a retry replays its task.
    pub action_key: Option<&'a str>,
    /// Digest of the create's input, checked when a keyed create replays.
    pub request_digest: Option<&'a str>,
}

/// Validate task-scoped tool requirements against the current registry
/// and the implementing activity's disallow list.
///
/// A requirement is durable metadata, so a name an operator has disabled is
/// kept: `orbit tool enable` restores it, so that state is only a warning.
/// An unknown name, and a registered tool that is not on the agent surface
/// at all, are both rejected — activity admission refuses them and
/// `required_tools` is immutable after creation, so the record would be
/// impossible to dispatch and impossible to repair.
///
/// A name that activity disallows, and that no grant could lift, is
/// rejected with the same classification dispatch admission uses. The
/// error names the tool, the activity and the reason. An exact denial of
/// a read/repeat-safe tool can still be required, because a grant could
/// lift it later. A missing activity or allow-mode catalog does not invent
/// a refusal; a catalog that fails to load fails the call.
pub fn validate_required_tools(
    rt: &Run,
    required_tools: &[String],
) -> Result<Vec<String>, OrbitError> {
    // The activity catalog is fail-closed for the global and explicit
    // layers: one malformed file makes `v2_activity_catalog` return
    // `Err`. Nothing below needs the catalog when there is no
    // requirement to check, so skip the read entirely and keep filing
    // tasks with no `required_tools` working. [ORB-23413]
    if normalize_required_tools(required_tools.to_vec()).is_empty() {
        return Ok(Vec::new());
    }
    let warnings = validate_task_tool_names(rt.host(), "required_tools", required_tools)?;
    for name in normalize_required_tools(required_tools.to_vec()) {
        let name = tool_requirement_name(&name);
        if rt
            .host()
            .tool_registry()
            .plugin_binding(&name)
            .is_some_and(|binding| {
                binding.execution_kind == orbit_types::plugin::PluginExecutionKind::Mutating
                    && !binding.agent_callable
            })
        {
            return Err(OrbitError::InvalidInput(format!(
                "required_tools cannot require '{name}': its mutating plugin tool requires operator or runner capability and cannot be called by agent_implement; have an operator perform the step separately"
            )));
        }
    }
    let Some(disallow_list) = TaskJob(rt).required_tool_implementer_disallow_list()? else {
        return Ok(warnings);
    };
    for name in normalize_required_tools(required_tools.to_vec()) {
        if let Some(message) = TaskJob(rt).unliftable_implementer_requirement(&disallow_list, &name)
        {
            return Err(OrbitError::InvalidInput(message));
        }
    }
    Ok(warnings)
}

/// Validate durable requirement names against the current registry, as
/// [`validate_required_tools`] describes. Grants use the stricter
/// [`validate_granted_tools`](crate::app::task::validate_granted_tools) rule.
pub(crate) fn validate_task_tool_names(
    rt: &Host,
    field: &str,
    names: &[String],
) -> Result<Vec<String>, OrbitError> {
    task::refuse_run_bound_tool_names(rt, field, names)?;
    let mut warnings = Vec::new();
    for name in normalize_required_tools(names.to_vec()) {
        // A family action names its family's registry entry. An operation
        // behind a family, as a definition written before tool families
        // names it, reads as that family action [ORB-23280].
        let name = tool_requirement_name(&name).into_owned();
        let name = match name.split_once(TOOL_ACTION_SEPARATOR) {
            Some(_) => match tool_family_action(&name) {
                Some((family, _)) => family.name.to_string(),
                None => {
                    return Err(ungrantable_required_tool(
                        rt,
                        format!("{field} contains unknown tool family action '{name}'"),
                    ));
                }
            },
            None => name,
        };
        if !rt.tool_registry().has(&name) {
            return Err(ungrantable_required_tool(
                rt,
                format!("{field} contains unregistered tool '{name}'"),
            ));
        }
        if !rt.tool_registry().is_active(&name) {
            return Err(ungrantable_required_tool(
                rt,
                format!(
                    "{field} contains tool '{name}', which is an admin/human-only \
                     operation that is never granted to an agent"
                ),
            ));
        }

        let stored_disabled = rt
            .stored()
            .stores()
            .host_store()
            .read()
            .and_then(|snapshot| snapshot.tool().get(&name))?
            .is_some_and(|tool| !tool.enabled);
        if stored_disabled {
            warnings.push(format!(
                "{field} includes registered tool '{name}', which is currently disabled"
            ));
        }
    }

    Ok(warnings)
}

/// Reject one requirement an agent could never be granted, suggesting the
/// agent-facing tool names instead.
fn ungrantable_required_tool(rt: &Host, message: String) -> OrbitError {
    let mut agent_facing_names = rt
        .tool_registry()
        .schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect::<Vec<_>>();
    agent_facing_names.sort();

    OrbitError::invalid_input_with_suggestions(message, agent_facing_names)
}

/// Refuse the first task ID of a machine that has no identity yet: it would
/// mint under the historical `ORB` prefix, and no identity could then choose
/// another. A store that already minted or registered IDs keeps adding tasks,
/// since its prefix is fixed and `orbit init` cannot give it an identity.
fn refuse_first_id_without_identity(rt: &Run) -> Result<(), OrbitError> {
    let global_root = rt.base().global_root();
    if !matches!(
        inspect_machine_identity(&global_root)?,
        MachineIdentityState::Absent
    ) {
        return Ok(());
    }
    let registry = task_registry_path(&global_root);
    if registry.exists()
        && TaskRegistryStore::open_read_only(&registry)?
            .allocated_task_prefix()?
            .is_some()
    {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(
        "cannot add the first task before this machine has an identity: its ID would use the \
         historical 'ORB' prefix, and `orbit init --task-prefix <PREFIX>` could then no longer \
         choose another. Run `orbit init` first."
            .to_string(),
    ))
}

pub fn add_task(rt: &Run, params: TaskAddParams) -> Result<Task, OrbitError> {
    add_task_with_options(rt, params, TaskAddOptions::default()).map(|(task, _)| task)
}

/// Create a task with its options, returning it with the warnings the create
/// raised.
pub fn add_task_with_options(
    rt: &Run,
    mut params: TaskAddParams,
    options: TaskAddOptions<'_>,
) -> Result<(Task, Vec<String>), OrbitError> {
    let TaskAddOptions {
        agent,
        model,
        action_key,
        request_digest: digest,
    } = options;
    rt.stored().ensure_coordination_task_write_permitted()?;
    refuse_first_id_without_identity(rt)?;
    // A requirement from a definition written before tool families is
    // stored as its family action, so the new task never holds an old
    // name [ORB-23552].
    if let Some(required_tools) =
        orbit_types::tool::family_action_tool_names(&params.required_tools)
    {
        params.required_tools = required_tools;
    }
    let required_tool_warnings = validate_required_tools(rt, &params.required_tools)?;
    task::refuse_run_bound_tool_names(rt.host(), GRANTED_TOOLS_FIELD, &params.granted_tools)?;
    task::validate_granted_tools(rt, &params.granted_tools)?;

    // [ORB-00417] Redact secrets at the single task-creation choke point
    // (shared by the dashboard POST, CLI `task add`, and the MCP task tool)
    // so a pasted key never lands in the task registry or the audit trail.
    // `redact_all` is idempotent, so read-time redaction still composes.
    params.title = redact_all(&params.title);
    params.description = redact_all(&params.description);
    params.plan = redact_all(&params.plan);
    for criterion in params.acceptance_criteria.iter_mut() {
        *criterion = redact_all(criterion);
    }
    if params
        .comment
        .as_deref()
        .is_some_and(orbit_types::workflow::ResidentComment::is_resident_comment)
    {
        return Err(OrbitError::InvalidInput(
            "resident records require an existing mandate assignment; \
                append them after creating the task"
                .into(),
        ));
    }
    params.comment = params.comment.map(|comment| redact_all(&comment));

    let mut normalized_tags = normalize_task_tags(params.tags.clone());
    if let Some(hold) = &mut params.hold {
        hold.validate()?;
        hold.reason = redact_all(&hold.reason);
        hold.until = redact_all(&hold.until);
        let tag = orbit_types::task::NO_DRAIN_TAG;
        if !normalized_tags.iter().any(|value| value == tag) {
            normalized_tags.push(tag.into());
        }
    }
    validate_os_tags(&normalized_tags)?;
    refuse_filed_readiness_waiver(&normalized_tags)?;
    // A label requirement no registered serving host carries is refused
    // before anything is stored, naming the labels and the known sets.
    let requires_labels =
        normalize_host_labels(params.requires_labels.clone(), REQUIRES_LABELS_FIELD)?;
    refuse_unservable_labels(rt.stored(), &normalized_tags, &requires_labels)?;
    let provenance_prefix = provenance_title_prefix(&normalized_tags);
    // A system filer, or a sweep finding its provenance tag marks, is
    // automation unless the caller stated an origin. Any other filing
    // without one stays unset.
    let origin = params.origin.or_else(|| {
        (params.system_created || provenance_prefix.is_some()).then_some(TaskOrigin::Automation)
    });
    params.title = title_with_provenance_prefix(&params.title, provenance_prefix);

    let (canonical_agent, canonical_model) = rt
        .base()
        .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let actor = rt.base().actor().clone();
    let effective_label = effective_actor_label(
        &actor.label,
        canonical_agent.as_deref(),
        canonical_model.as_deref(),
    )?;
    let (task_type, initial_status) =
        infer_task_create_type_and_status(params.task_type, params.status, TaskStatus::Proposed)?;
    let uses_system_identity = params.system_created;
    let create_label = if uses_system_identity {
        "system".to_string()
    } else {
        effective_label.clone()
    };
    let planned_by = authored_role_value(params.plan.as_str(), &create_label);
    let comments = build_task_comments(params.comment.clone(), create_label.as_str())?;
    let dependencies = normalize_task_dependencies(params.dependencies.clone())?;
    // A task may name a human crew: it then waits for that operator, and
    // no drain, follower or pilot picks it up.
    rt.host().canonical_task_crew_name(params.crew.as_deref())?;
    // [ORB-12717] Crew is initially decided here, and never by a later status
    // transition. A caller-supplied crew is kept verbatim; otherwise the
    // purpose pool its tags name, then the complexity pools (then
    // `default_crew`), choose one for this task.
    let mut crew_assignment = TaskJob(rt).creation_crew(
        Some(params.complexity),
        params.crew.as_deref(),
        &normalized_tags,
        &requires_labels,
        &params.context_files,
        &mut creation_crew_ticket(rt, action_key),
    )?;
    // A crew the system chose from a setting records that setting rather
    // than `explicit` [ORB-15195].
    if let Some(assignment) = crew_assignment.as_mut()
        && params.crew.is_some()
        && let Some(source) = params.crew_source.take()
    {
        assignment.source = source;
    }
    params.crew = crew_assignment
        .as_ref()
        .map(|assignment| assignment.crew.clone());
    if let Some(crew) = params.crew.as_deref()
        && !rt.host().is_human_crew(Some(crew))
    {
        // An explicit crew is kept, including one this host cannot run: it
        // waits for a host that can. An empty intersection with the task's
        // `os:` tags is refused here, before the task is stored.
        task::refuse_unsatisfiable_os_crew(rt.host(), &normalized_tags, crew)?;
    }
    let orchestrator = rt.host().canonical_crew(params.orchestrator.as_deref())?;
    params.orchestrator = orchestrator.as_ref().map(|crew| crew.name.clone());
    if params.orchestrator.is_some()
        && !matches!(initial_status, TaskStatus::Proposed | TaskStatus::Backlog)
    {
        return Err(OrbitError::InvalidInput(format!(
            "initial status {initial_status} cannot carry an orchestrator; orchestrator can only be set while proposed or backlog"
        )));
    }
    let record_actor = task::current_task_write_provenance().and_then(|write| write.actor);
    let created_by_model = creation_creator_model(
        uses_system_identity,
        canonical_model
            .as_deref()
            .or_else(|| record_actor.as_ref()?.model.as_deref()),
    );
    let (orchestrator_model, orchestrator_model_source) =
        creation_orchestrator_model(orchestrator.as_ref(), params.orchestrator_model.as_deref())?
            .unzip();

    // Context selectors are stored relative to the repository root. The
    // former `--workspace-path` hint changed validation roots without
    // being persisted, leaving every reader with a different root.
    let context_files = normalize_context_files_for_write(
        params.context_files.clone(),
        &rt.base().paths().repo_root,
    )?;
    if let Some(outside) = params
        .context_creation
        .authorize
        .iter()
        .find(|selector| !context_files.contains(selector))
    {
        return Err(OrbitError::InvalidInput(format!(
            "creation authorization for `{outside}` does not match a selector this task stores"
        )));
    }

    let (task, replayed) = rt.stored().stores().task_records().create_guarded(
        StoreTaskCreateParams {
            write_provenance: Some({
                let mut provenance = task::record_actor::write_provenance(&create_label);
                if record_actor.is_none() {
                    let actor = rt.host().local_record_actor();
                    if actor.job_run_id.is_some()
                        || (!uses_system_identity
                            && canonical_agent.is_none()
                            && canonical_model.is_none()
                            && (actor.actor_kind == orbit_types::identity::RecordActorKind::Human
                                || actor.actor_kind
                                    == orbit_types::identity::RecordActorKind::Routine
                                || actor.os_user.is_some()))
                    {
                        provenance.actor = Some(Box::new(actor));
                    }
                }
                provenance
            }),
            actor: create_label.clone(),
            parent_id: params.parent_id.clone(),
            title: params.title.clone(),
            description: params.description.clone(),
            acceptance_criteria: params.acceptance_criteria.clone(),
            dependencies: dependencies.clone(),
            relations: params.relations.clone(),
            tags: normalized_tags.clone(),
            hold: params.hold.clone(),
            required_tools: normalize_required_tools(params.required_tools.clone()),
            granted_tools: normalize_required_tools(params.granted_tools.clone()),
            requires_labels: requires_labels.clone(),
            not_before: params.not_before,
            plan: params.plan.clone(),
            execution_summary: String::new(),
            context_files,
            repo_root: None,
            created_by: Some(create_label.clone()),
            created_by_model: created_by_model.clone(),
            planned_by,
            implemented_by: None,
            status: initial_status,
            priority: params.priority,
            complexity: Some(params.complexity),
            task_type,
            external_refs: params.external_refs.clone(),
            source_task_id: params.source_task_id.clone(),
            crew: params.crew.clone(),
            crew_source: crew_assignment
                .as_ref()
                .map(|assignment| assignment.source.clone()),
            orchestrator: params.orchestrator.clone(),
            orchestrator_model: orchestrator_model.clone(),
            orchestrator_model_source,
            origin,
            rule_fingerprint: params.rule_fingerprint.clone(),
            comments: comments.clone(),
            context_creation: params.context_creation.authorize.clone(),
            creation_decision: params.creation_decision.clone(),
            initial_artifacts: params.initial_artifacts.clone(),
        },
        action_key,
        digest,
    )?;
    let task = match &crew_assignment {
        Some(assignment) if !replayed => {
            record_creation_crew_provenance(rt.stored(), task, assignment, digest)?
        }
        _ => task,
    };

    Ok((task, required_tool_warnings))
}

/// Append the `crew_assigned` history entry to a task just inserted.
///
/// The create contract carries no history, so this is a second write
/// after the insert has committed. Failing the create here would leave the
/// task behind, and an unkeyed retry would insert a duplicate, so the
/// created task is returned without the entry; `crew_source` on the task
/// still records where its crew came from. A desktop create reports the
/// committed id as an accepted write instead.
fn record_creation_crew_provenance(
    rt: &Stored,
    task: Task,
    assignment: &CreationCrewAssignment,
    digest: Option<&str>,
) -> Result<Task, OrbitError> {
    let update = rt.stores().task_records().update(
        &task.id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            // Creation is the first assignment: no crew preceded it.
            append_history: vec![crew_assigned_history(
                orbit_types::task::CrewAssignmentState::default(),
                assignment,
            )],
            ..Default::default()
        },
    );
    match update {
        Ok(task) => Ok(task),
        Err(error) if digest.is_some() => Err(OrbitError::DesktopWriteAccepted {
            task_id: task.id,
            reason: format!("creation provenance refresh failed: {error}"),
        }),
        Err(error) => {
            tracing::warn!(task_id = %task.id, %error,
                    "task created but its crew_assigned history entry could not be written");
            Ok(task)
        }
    }
}

/// Tickets for the creation-time crew draw.
///
/// An idempotent create (an auto-task mint) reserves its task id against a
/// digest of these very parameters, so a retried mint that drew a different
/// crew would be refused as a changed input. A keyed create therefore draws
/// from the action key, which makes the retry reproduce the first draw; an
/// ordinary create draws from the system RNG.
fn creation_crew_ticket<'a>(
    runtime: &'a Run,
    action_key: Option<&str>,
) -> impl FnMut() -> Result<u64, OrbitError> + use<'a> {
    let mut keyed =
        action_key.map(|key| TaskJob(runtime).seeded_crew_draw_tickets(format!("crew:{key}")));
    move || match &mut keyed {
        Some(ticket) => ticket(),
        None => TaskJob(runtime).random_crew_draw_ticket(),
    }
}

/// The creator's full model id a new task records as `created_by_model`:
/// the caller's `model` input when it is more than a bare agent family, so
/// `claude-opus-5-5` is kept while `created_by` stays `claude`. A system
/// filer records none: its `created_by` is `system`, not the caller's model.
/// An id longer than [`MAX_ORCHESTRATOR_MODEL_LEN`] or holding control
/// characters is not recorded; `created_by` still takes its family.
fn creation_creator_model(system_created: bool, model: Option<&str>) -> Option<String> {
    let model = model.map(str::trim).filter(|model| !model.is_empty())?;
    let bare_family = all_agent_families()
        .iter()
        .any(|family| family.eq_ignore_ascii_case(model));
    let recordable =
        model.len() <= MAX_ORCHESTRATOR_MODEL_LEN && !model.chars().any(char::is_control);
    (!system_created && !bare_family && recordable).then(|| model.to_string())
}

/// The orchestrator model a new task records, and the rule that supplied
/// it: an explicit `orchestrator_model` input, else the configured model of
/// the resolved `orchestrator` crew, snapshotted now so a later crew-config
/// edit never rewrites it. `None` without an orchestrator. The caller's
/// `model` provenance input is never a source: it labels the writer, not
/// the orchestrator.
fn creation_orchestrator_model(
    orchestrator: Option<&Crew>,
    explicit: Option<&str>,
) -> Result<Option<(String, OrchestratorModelSource)>, OrbitError> {
    let explicit = explicit.map(str::trim).filter(|model| !model.is_empty());
    let Some(crew) = orchestrator else {
        return match explicit {
            Some(_) => Err(OrbitError::InvalidInput(
                "orchestrator_model requires an orchestrator; name the orchestrator crew too"
                    .to_string(),
            )),
            None => Ok(None),
        };
    };
    if let Some(model) = explicit {
        if model.len() > MAX_ORCHESTRATOR_MODEL_LEN || model.chars().any(char::is_control) {
            return Err(OrbitError::InvalidInput(format!(
                "orchestrator_model must be a model id of at most {MAX_ORCHESTRATOR_MODEL_LEN} bytes without control characters"
            )));
        }
        return Ok(Some((model.to_string(), OrchestratorModelSource::Explicit)));
    }
    let configured = crew.assignment.model.trim();
    Ok((!configured.is_empty())
        .then(|| (configured.to_string(), OrchestratorModelSource::CrewConfig)))
}

/// The visible provenance a task's tags name, applied at the shared
/// task-creation boundary used by CLI, MCP, dashboard, scheduler, and internal
/// callers. Auto-task provenance wins so scheduler-minted parent tasks keep
/// their established title convention; finding provenance otherwise follows
/// the fixed table above.
fn provenance_title_prefix(tags: &[String]) -> Option<&'static str> {
    if tags.iter().any(|tag| tag.starts_with("auto-task:")) {
        Some(AUTO_TASK_TITLE_PREFIX)
    } else {
        TASK_PROVENANCE_TITLE_PREFIXES
            .iter()
            .find_map(|(tag, prefix)| {
                tags.iter()
                    .any(|candidate| candidate == tag)
                    .then_some(*prefix)
            })
    }
}

fn title_with_provenance_prefix(title: &str, prefix: Option<&str>) -> String {
    match prefix {
        Some(prefix) if !title.starts_with(prefix) => format!("{prefix}{title}"),
        _ => title.to_string(),
    }
}

fn infer_task_create_type_and_status(
    requested_type: Option<TaskType>,
    requested_status: Option<TaskStatus>,
    default_status: TaskStatus,
) -> Result<(TaskType, TaskStatus), OrbitError> {
    if requested_status == Some(TaskStatus::Archived) {
        return Err(OrbitError::InvalidInput(
            "status 'archived' cannot be set at task creation; use the archive command".to_string(),
        ));
    }

    Ok((
        requested_type.unwrap_or(TaskType::Chore),
        requested_status.unwrap_or(default_status),
    ))
}
