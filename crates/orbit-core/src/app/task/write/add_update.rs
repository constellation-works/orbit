//! The `add` and `update` task write handlers and the update write's lifecycle guards.

use orbit_common::governance::authorization::{
    TASK_LINK_DELIVERY_OPERATION_ID, TASK_LINK_DELIVERY_REMEDY, TASK_REPILOT_REMEDY,
};
use orbit_common::governance::task::TASK_CLI_OPTIONS_PARAM;
use orbit_common::protocol::tool_input::{
    optional_csv_or_string_list_alias, optional_raw_string, optional_string,
    optional_string_list_alias, reject_unknown_tool_fields, required_string,
};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{ExternalRef, NOT_BEFORE_FIELD, Task, TaskStatus};
use serde_json::{Map, Value};

use super::artifact_param::{
    ToolUpdateExtras, allows_missing_context, assemble_task_update_from_input,
    screened_write_response, update_object_fields, write_response_fields,
};
use crate::app::port::TaskJob;
use crate::app::port::TaskResident;
use crate::app::task::input::{
    parse_artifacts, parse_optional_task_origin, parse_relations, parse_task_complexity,
    parse_task_hold, parse_task_type,
};
use crate::app::task::pilot::{TaskPilotRefusal, TaskPilotSubmitError};
use crate::app::task::{self, parse_task_create_status, parse_task_status};
use crate::app::task::{TaskCreateCaller, TaskCreateInput};
use crate::app::task::{TaskDispatchPort, TaskResidentPort, TaskResidentTicket, ToolCaller};
use crate::app::task::{TaskUpdateIdentity, TaskWriteScreen, is_operator_rescue_close};
use crate::app::tool_fields::{optional_bool_alias, parse_task_priority};
use crate::runtime::Run;

/// The CLI-only options `orbit task add` sends.
const ADD_CLI_OPTIONS: &[&str] = &[
    "parent_id",
    "plan",
    "external_refs",
    "status",
    "source_task_id",
];

/// The CLI-only options `orbit task update` sends.
const UPDATE_CLI_OPTIONS: &[&str] = &["approve", "force", "discard_candidate", "artifacts"];

/// The fields an approval write may carry besides its options: approval is
/// one transition the domain derives from the current status, so it takes no
/// edit and no explicit `status`.
const APPROVE_ALLOWED_FIELDS: &[&str] = &[
    "id",
    "note",
    "comment",
    "lands_nothing",
    "model",
    "workspace",
    "fields",
    "field",
    TASK_CLI_OPTIONS_PARAM,
];

const APPROVAL_ALLOWED_FIELDS: &[&str] = &[
    "id",
    "status",
    "note",
    "comment",
    "model",
    "workspace",
    "fields",
    "field",
];

/// The persisted identity travels beside the caller's response projection so
/// redaction audit attribution does not depend on which fields were requested.
pub(in crate::app::task) struct TaskWriteOutput {
    pub response: Value,
    pub persisted_id: String,
}

/// The CLI-only options of a request the CLI built; `None` for any other
/// caller. The tool entry refuses the field from every other caller.
fn cli_options<'a>(input: &'a Value, allowed: &[&str]) -> Result<Option<&'a Value>, OrbitError> {
    let Some(options) = input.get(TASK_CLI_OPTIONS_PARAM) else {
        return Ok(None);
    };
    if !options.is_object() {
        return Err(OrbitError::InvalidInput(format!(
            "`{TASK_CLI_OPTIONS_PARAM}` must be an object"
        )));
    }
    reject_unknown_tool_fields(options, allowed)?;
    Ok(Some(options))
}

/// The screen for a write: a CLI request keeps the operator command's binding
/// to the managed run that spawned this process, unless the tool host bound
/// the call to a reservation owner.
pub(super) fn write_screen(
    env: &orbit_common::Env,
    cli: bool,
    allow_missing_context: bool,
    owner: Option<orbit_tools::ReservationOwnerContext>,
) -> TaskWriteScreen {
    match owner {
        Some(owner) => TaskWriteScreen::bound(allow_missing_context, Some(owner.owner_run_id)),
        None if cli => TaskWriteScreen::from_process(env, allow_missing_context),
        None => TaskWriteScreen::unbound(allow_missing_context),
    }
}

/// Create a task. One a claimed worker files carries, as its first comment,
/// the claim and run that filed it [ORB-14792].
pub(in crate::app::task) fn add(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
) -> Result<TaskWriteOutput, OrbitError> {
    let cli = cli_options(input, ADD_CLI_OPTIONS)?;
    // The operator command passes its text as given, for the domain's own
    // checks, and its description defaults to empty; MCP callers must title
    // and describe the task.
    let (title, description) = match cli {
        Some(_) => (
            optional_raw_string(input, "title")?.unwrap_or_default(),
            optional_raw_string(input, "description")?.unwrap_or_default(),
        ),
        None => (
            required_string(input, &["title"], "title")?,
            required_string(input, &["description"], "description")?,
        ),
    };
    let response_fields = write_response_fields(input)?;
    // `workspace` is required for the existing MCP/CLI routing that selects
    // this runtime before dispatch reaches here; context selectors always
    // canonicalize against the repository root regardless of its value.
    let _ = required_string(input, &["workspace"], "workspace")?;
    let screen = write_screen(
        runtime.base().env(),
        cli.is_some(),
        allows_missing_context(input)?,
        // Creation was never bound to a reservation owner.
        None,
    );
    let empty = Value::Object(Map::new());
    let options = cli.unwrap_or(&empty);
    let create_input = TaskCreateInput {
        parent_id: optional_string(options, "parent_id")?,
        title,
        description,
        acceptance_criteria: optional_string_list_alias(input, &["acceptance_criteria"])?
            .unwrap_or_default(),
        dependencies: optional_csv_or_string_list_alias(input, &["dependencies"])?
            .unwrap_or_default(),
        relations: parse_relations(input)?.unwrap_or_default(),
        tags: optional_csv_or_string_list_alias(input, &["tags"])?.unwrap_or_default(),
        hold: parse_task_hold(input.get("hold"))?,
        required_tools: optional_csv_or_string_list_alias(input, &["required_tools"])?
            .unwrap_or_default(),
        not_before: optional_raw_string(input, NOT_BEFORE_FIELD)?,
        plan: optional_raw_string(options, "plan")?.unwrap_or_default(),
        context_files: optional_csv_or_string_list_alias(input, &["context_files"])?
            .unwrap_or_default(),
        priority: optional_string(input, "priority")?
            .map(|value| parse_task_priority("priority", &value))
            .transpose()?,
        complexity: parse_task_complexity(
            "complexity",
            &required_string(input, &["complexity"], "complexity")?,
        )?,
        task_type: optional_string(input, "type")?
            .map(|value| parse_task_type("type", &value))
            .transpose()?,
        status: optional_string(options, "status")?
            .map(|value| parse_task_create_status(&value))
            .transpose()?,
        external_refs: optional_string_list_alias(options, &["external_refs"])?
            .unwrap_or_default()
            .iter()
            .map(|raw| ExternalRef::parse_key(raw))
            .collect::<Result<Vec<_>, _>>()?,
        // The operator command sends `--source-task` through the CLI
        // options; the tool surface sends `source_task_id` directly.
        // Only one path ever carries it, so the first present wins.
        source_task_id: optional_string(options, "source_task_id")?
            .or(optional_string(input, "source_task_id")?),
        crew: optional_string(input, "crew")?,
        orchestrator: optional_string(input, "orchestrator")?,
        orchestrator_model: optional_string(input, "orchestrator_model")?,
        origin: parse_optional_task_origin(input, "origin")?,
    };
    let caller_inputs = TaskCreateCaller::Tool {
        // Reaching here with a grant means the tool chokepoint admitted
        // this caller as an operator.
        granted_tools: optional_csv_or_string_list_alias(input, &["granted_tools"])?
            .unwrap_or_default(),
        requires_labels: optional_csv_or_string_list_alias(input, &["requires_labels"])?
            .unwrap_or_default(),
        worker_invocation: caller.session_context.worker_invocation.as_ref(),
    };
    let params = task::assemble_task_add_params(create_input, caller_inputs)?;
    let written = task::add_task_screened(runtime, params, &screen, caller.agent, caller.model)?;
    screened_write_response(runtime, &written, response_fields.as_ref())
}

pub(in crate::app::task) fn update(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
    operator: bool,
    resident_ticket: Option<&dyn TaskResidentTicket>,
) -> Result<TaskWriteOutput, OrbitError> {
    let status = input.get("status").and_then(Value::as_str).map(str::trim);
    let accept_shortfall = input
        .get("accept_shortfall")
        .filter(|value| !value.is_null());
    if accept_shortfall.is_some() && (resident_ticket.is_none() || status != Some("done")) {
        return Err(OrbitError::InvalidInput(
            "`accept_shortfall` is a resident cycle's acceptance of the partly met criteria \
             holding a landed task in review, sent with `status: \"done\"`"
                .to_string(),
        ));
    }
    let archive_superseded = optional_string(input, "archive_superseded")?;
    if archive_superseded.is_some() && (resident_ticket.is_none() || status != Some("archived")) {
        return Err(OrbitError::InvalidInput(
            "`archive_superseded` is a resident cycle's evidence for archiving a task its base \
             branch already resolved, sent with `status: \"archived\"`"
                .to_string(),
        ));
    }
    if let Some(ticket) = resident_ticket
        && status == Some("archived")
        && !optional_bool_alias(input, &["repilot"])?.unwrap_or(false)
    {
        let id = required_string(input, &["id"], "id")?;
        let resolved_commit =
            ticket.resolve_archive_commit(runtime.base(), archive_superseded.as_deref());
        return task::with_task_write_locked(runtime.stored(), &id, || {
            let current = task::get_task(runtime.stored(), &id)?;
            // The locked audit verifies the evidence and returns the archive
            // note that records it with the reason (`note`) and the action key.
            let note = ticket.task_archive_audit(
                runtime.host(),
                &current,
                archive_superseded.as_deref(),
                optional_string(input, "note")?.as_deref(),
                resolved_commit,
            )?;
            let response_fields = write_response_fields(input)?;
            let params = assemble_task_update_from_input(
                input,
                Some(TaskStatus::Archived),
                ToolUpdateExtras {
                    trusted_artifact_origin: runtime
                        .stored()
                        .artifact_origin(caller.session_context),
                    ..Default::default()
                },
            )?
            .params;
            let screen = write_screen(
                runtime.base().env(),
                false,
                allows_missing_context(input)?,
                caller.reservation_owner,
            );
            let written = task::update_task_screened_for_tool(
                runtime,
                &id,
                params,
                &screen,
                TaskUpdateIdentity {
                    agent: caller.agent,
                    model: caller.model,
                    operator,
                },
                Some(note),
            )?;
            screened_write_response(runtime, &written, response_fields.as_ref())
        });
    }
    if let Some(ticket) = resident_ticket
        && status == Some("done")
        && !optional_bool_alias(input, &["repilot"])?.unwrap_or(false)
    {
        let id = required_string(input, &["id"], "id")?;
        let snapshot = if accept_shortfall.is_none() {
            Some(task::get_task(runtime.stored(), &id)?)
        } else {
            None
        };
        let landing = if accept_shortfall.is_none() {
            Some(task::what_landed::observe_for_done(
                runtime,
                &id,
                Some(TaskStatus::Done),
            )?)
        } else {
            None
        };
        return task::with_task_write_locked(runtime.stored(), &id, || {
            let current = task::get_task(runtime.stored(), &id)?;
            if snapshot
                .as_ref()
                .is_some_and(|observed| observed != &current)
            {
                return Err(OrbitError::InvalidInput(format!(
                    "task {id} changed while landing was observed; try again"
                )));
            }
            let landed_commit = |task_id: &str| TaskResident(runtime).landed_task_commit(task_id);
            let Some(record) = ticket.task_done_audit(
                runtime.stored(),
                &current,
                accept_shortfall,
                &landed_commit,
            )?
            else {
                return update_without_repilot(runtime, caller, input, operator, landing);
            };
            // The locked audit admitted the acceptance: the update records it
            // beside its comment.
            let response_fields = write_response_fields(input)?;
            let note = optional_string(input, "note")?;
            let mut params = assemble_task_update_from_input(
                input,
                Some(TaskStatus::Done),
                ToolUpdateExtras {
                    trusted_artifact_origin: runtime
                        .stored()
                        .artifact_origin(caller.session_context),
                    shortfall_acceptance: Some(record.note),
                    ..Default::default()
                },
            )?
            .params;
            params.comment = Some(match params.comment.take() {
                Some(comment) => format!("{comment}\n\n{}", record.comment),
                None => record.comment,
            });
            let screen = write_screen(
                runtime.base().env(),
                false,
                allows_missing_context(input)?,
                caller.reservation_owner,
            );
            let written = task::update_task_screened_for_tool(
                runtime,
                &id,
                params,
                &screen,
                TaskUpdateIdentity {
                    agent: caller.agent,
                    model: caller.model,
                    operator,
                },
                note,
            )?;
            screened_write_response(runtime, &written, response_fields.as_ref())
        });
    }
    if let Some(ticket) = resident_ticket
        && (matches!(status, Some("backlog" | "in-progress"))
            || (status.is_none() && input.get("tags").is_some()))
    {
        let id = required_string(input, &["id"], "id")?;
        let status = optional_string(input, "status")?
            .map(|value| parse_task_status("status", &value))
            .transpose()?;
        let tags = optional_csv_or_string_list_alias(input, &["tags"])?;
        return task::with_task_write_locked(runtime.stored(), &id, || {
            let current = task::get_task(runtime.stored(), &id)?;
            if let Some(hold) =
                task::pilot::stable_tier_breaking_hold(runtime.host(), &current, &|| {
                    task::get_task_history(runtime.stored(), &id)
                })?
            {
                let removing_tag = tags.as_deref().is_some_and(|requested| {
                    !requested
                        .iter()
                        .any(|tag| tag.trim() == task::pilot::STABLE_TIER_BREAKING_TAG)
                });
                if matches!(status, Some(TaskStatus::Backlog | TaskStatus::InProgress))
                    || removing_tag
                {
                    return Err(OrbitError::PolicyDenied(format!(
                        "resident_held_promotion_refused: {}",
                        hold.detail()
                    )));
                }
            }
            let audit = ticket.task_update_audit(
                runtime.stored(),
                &current,
                status,
                tags.as_deref(),
                &|task| task::pilot::resident_promotion_assessment(runtime, task),
            )?;
            if let Some(audit) = audit {
                reject_fields_for_approval_transition(input)?;
                let response_fields = write_response_fields(input)?;
                let comment = match optional_string(input, "comment")? {
                    Some(comment) => format!("{comment}\n\n{audit}"),
                    None => audit,
                };
                // The locked audit already established that this proposal
                // has a clean pilot. Approval needs no advisory read.
                let task = task::transition_task_to_backlog_with_identity(
                    runtime,
                    &id,
                    optional_string(input, "note")?,
                    Some(comment),
                    caller.agent,
                    caller.model,
                )?;
                return screened_write_response(runtime, &task.into(), response_fields.as_ref());
            }
            update_tool_task(runtime, caller, input, operator)
        });
    }
    update_tool_task(runtime, caller, input, operator)
}

fn update_tool_task(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
    operator: bool,
) -> Result<TaskWriteOutput, OrbitError> {
    if !optional_bool_alias(input, &["repilot"])?.unwrap_or(false) {
        return update_without_repilot(runtime, caller, input, operator, None);
    }
    runtime
        .stored()
        .admit_operator_operation("orbit.task.repilot", caller.session_context)
        .map_err(|error| match error {
            OrbitError::CapabilityDenied(message) => {
                OrbitError::CapabilityDenied(format!("{message} {TASK_REPILOT_REMEDY}"))
            }
            other => other,
        })?;
    let id = required_string(input, &["id"], "id")?;
    if let Some(status) = optional_string(input, "status")?
        && !matches!(status.as_str(), "proposed" | "backlog")
    {
        return Err(OrbitError::InvalidInput(format!(
            "`repilot: true` cannot set status to `{status}`. Apply the status edit separately and have an operator run `orbit task repilot {id}` when the task is proposed or backlog."
        )));
    }
    if let Some(crew) = optional_string(input, "crew")?
        && runtime.host().is_human_crew(Some(&crew))
    {
        return Err(OrbitError::InvalidInput(format!(
            "`repilot: true` cannot assign the task to human crew `{crew}`. Assign an agent crew before asking an operator to run `orbit task repilot {id}`."
        )));
    }
    let trigger = if caller.session_context.transport.is_some() {
        orbit_types::workflow::JobRunTrigger::mcp()
    } else {
        orbit_types::workflow::JobRunTrigger::cli()
    };
    let mut caller = Some(caller);
    let mut output = None;
    // Same reentrant task lock as decision answers and direct submission:
    // another explicit request cannot slip between this edit and its run.
    runtime
        .stored()
        .stores()
        .tasks()
        .with_task_write_lock(&id, &mut || {
            // Requirement edits can land while a pilot holds the task. Their
            // changed requirements hash makes the assessment stale for the
            // next automatic preparation pass, so do not submit a duplicate
            // run here. Selector-only edits are not enough to reopen a clean
            // assessment and must keep the live-pilot refusal.
            let job = TaskJob(runtime);
            let pilot_check = job.explicit_pilot_preflight(&id);
            let defer_to_next_pass = match &pilot_check {
                Err(TaskPilotSubmitError::Refused(TaskPilotRefusal::PilotRunning { .. })) => {
                    let task = task::get_task(runtime.stored(), &id)?;
                    task_pilot_meaning_changed(&task, input)?
                }
                _ => false,
            };
            if !defer_to_next_pass {
                pilot_check.map_err(OrbitError::from)?;
            }
            let caller = caller
                .take()
                .ok_or_else(|| OrbitError::Execution("repilot update repeated its write".into()))?;
            let written = update_without_repilot(runtime, caller, input, operator, None)?;
            if !defer_to_next_pass {
                job.request_explicit_task_pilot(&id, None, trigger.clone(), Default::default())
                    .map_err(|error| {
                        OrbitError::Execution(format!(
                            "Task edits were saved, but the pilot request failed: {error}"
                        ))
                    })?;
            }
            output = Some(written);
            Ok(())
        })?;
    output.ok_or_else(|| OrbitError::Execution("repilot update did not run".into()))
}

fn task_pilot_meaning_changed(task: &Task, input: &Value) -> Result<bool, OrbitError> {
    let description_changed = input
        .get("description")
        .map(|value| {
            value.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                OrbitError::InvalidInput("`description` must be a string".to_string())
            })
        })
        .transpose()?
        .is_some_and(|description| description.trim() != task.description.trim());
    let criteria_changed = optional_string_list_alias(input, &["acceptance_criteria"])?
        .is_some_and(|criteria| criteria != task.acceptance_criteria);
    Ok(description_changed || criteria_changed)
}

fn update_without_repilot(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
    operator: bool,
    observed_landing: Option<Option<task::what_landed::TaskLanding>>,
) -> Result<TaskWriteOutput, OrbitError> {
    let manual_delivery = manual_delivery_bind(runtime, caller.session_context, input)?;
    if let Some(options) = cli_options(input, UPDATE_CLI_OPTIONS)? {
        return cli_update(
            runtime,
            caller,
            input,
            options,
            manual_delivery,
            operator,
            observed_landing,
        );
    }
    let origin = runtime.stored().artifact_origin(caller.session_context);
    let ToolCaller {
        agent,
        model,
        reservation_owner,
        ..
    } = caller;
    let id = required_string(input, &["id"], "id")?;
    let response_fields = write_response_fields(input)?;
    let requested_status = optional_string(input, "status")?
        .map(|value| parse_task_status("status", &value))
        .transpose()?;
    let screen = write_screen(
        runtime.base().env(),
        false,
        allows_missing_context(input)?,
        reservation_owner,
    );
    if let Some(target) = requested_status
        && matches!(target, TaskStatus::Backlog | TaskStatus::InProgress)
    {
        // Status for the lifecycle gate is one keyed envelope under the
        // bundle's shared lock, waiting for any active writer to settle
        // rather than treating an in-flight write as absent. The locked
        // update reads the task itself.
        let current = runtime
            .stored()
            .stores()
            .tasks()
            .task_envelope(&id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, id.clone()))?;
        // The shared update below records the approval; this surface only
        // narrows what an agent-callable approval may carry.
        if current.status == TaskStatus::Proposed && target == TaskStatus::Backlog {
            reject_fields_for_approval_transition(input)?;
        }
        if starts_work(current.status, target, input, operator)? {
            reject_lands_nothing_for_start(input)?;
            if manual_delivery.is_some() {
                return Err(OrbitError::InvalidInput(format!(
                    "task '{id}' cannot link a manually opened pull request in the write that \
                     moves it to '{target}': that write approves or starts work. Link the \
                     delivery on its own or with the move to review"
                )));
            }
            let params = assemble_task_update_from_input(
                input,
                requested_status,
                ToolUpdateExtras {
                    trusted_artifact_origin: origin.clone(),
                    ..Default::default()
                },
            )?
            .params;
            let written = task::start_task_screened(
                runtime,
                &id,
                params,
                &screen,
                optional_string(input, "note")?,
                TaskUpdateIdentity {
                    agent,
                    model,
                    operator,
                },
            )?;
            return screened_write_response(runtime, &written, response_fields.as_ref());
        }
    }
    let note = optional_string(input, "note")?;
    let params = assemble_task_update_from_input(
        input,
        requested_status,
        ToolUpdateExtras {
            manual_delivery,
            trusted_artifact_origin: origin,
            ..Default::default()
        },
    )?
    .params;
    let identity = TaskUpdateIdentity {
        agent,
        model,
        operator,
    };
    let written = match observed_landing {
        Some(landing) => task::screened::update_task_screened_for_tool_observed(
            runtime, &id, params, &screen, identity, note, landing,
        )?,
        None => task::update_task_screened_for_tool(runtime, &id, params, &screen, identity, note)?,
    };
    screened_write_response(runtime, &written, response_fields.as_ref())
}

/// `orbit task update`: the operator command's write. `approve` takes the
/// task's next approval step, `force` applies a status the lifecycle refuses
/// (recorded as forced), and the status change runs as a plain lifecycle
/// update rather than the tool's start body.
fn cli_update(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
    options: &Value,
    manual_delivery: Option<task::ManualDeliveryBind>,
    operator: bool,
    observed_landing: Option<Option<task::what_landed::TaskLanding>>,
) -> Result<TaskWriteOutput, OrbitError> {
    let ToolCaller {
        agent,
        model,
        reservation_owner,
        ..
    } = caller;
    let id = required_string(input, &["id"], "id")?;
    let response_fields = write_response_fields(input)?;
    let note = optional_string(input, "note")?;
    let identity = TaskUpdateIdentity {
        agent,
        model,
        operator,
    };
    if optional_bool_alias(options, &["approve"])?.unwrap_or(false) {
        reject_fields_for_approve(input)?;
        let written = task::approve_task_screened(
            runtime,
            &id,
            note,
            optional_string(input, "comment")?,
            optional_string(input, "lands_nothing")?,
            identity,
        )?;
        return screened_write_response(runtime, &written, response_fields.as_ref());
    }
    let status = optional_string(input, "status")?
        .map(|value| parse_task_status("status", &value))
        .transpose()?;
    let assembled = assemble_task_update_from_input(
        input,
        status,
        ToolUpdateExtras {
            force: optional_bool_alias(options, &["force"])?.unwrap_or(false),
            upsert_artifacts: parse_artifacts(options)?,
            discard_candidate: optional_bool_alias(options, &["discard_candidate"])?
                .unwrap_or(false),
            manual_delivery,
            ..Default::default()
        },
    )?;
    let written = task::screened::update_task_screened_with_note_observed(
        runtime,
        &id,
        assembled.params,
        &write_screen(
            runtime.base().env(),
            true,
            allows_missing_context(input)?,
            reservation_owner,
        ),
        assembled.authority,
        identity,
        (note, observed_landing),
    )?;
    screened_write_response(runtime, &written, response_fields.as_ref())
}

/// The manual delivery link an update states with `delivery_pr` and
/// `delivery_head` together, and `delivery_reading` when there is one. The
/// link states no base: the pull request must target the task's own delivery
/// branch.
///
/// Stating any of them is the governed link operation. The caller is admitted
/// here against its session and the process envelope, after the tool
/// chokepoint's floor, so the one decision is recorded and the link carries
/// how its writer was admitted: as an operator, or as an agent session the
/// host's `machine.delivery.agent_link` setting lets link.
fn manual_delivery_bind(
    runtime: &Run,
    session: &orbit_types::tool::ToolSessionContext,
    input: &Value,
) -> Result<Option<task::ManualDeliveryBind>, OrbitError> {
    let stated = |field: &str| input.get(field).is_some_and(|value| !value.is_null());
    if !["delivery_pr", "delivery_head", "delivery_reading"]
        .into_iter()
        .any(stated)
    {
        return Ok(None);
    }
    let actor = task::current_task_write_provenance().and_then(|write| write.actor);
    let by_setting = match actor.as_deref() {
        Some(actor) => runtime
            .host()
            .admit_delivery_link_by_setting(session, actor)?,
        None => false,
    };
    let operator = (!by_setting)
        .then(|| {
            runtime
                .stored()
                .admit_operator_operation(TASK_LINK_DELIVERY_OPERATION_ID, session)
                .map_err(|error| match error {
                    OrbitError::CapabilityDenied(message) => OrbitError::CapabilityDenied(format!(
                        "{message} {TASK_LINK_DELIVERY_REMEDY}"
                    )),
                    other => other,
                })
        })
        .transpose()?;
    let pull_request = input
        .get("delivery_pr")
        .filter(|value| !value.is_null())
        .map(|value| {
            value.as_u64().filter(|number| *number > 0).ok_or_else(|| {
                OrbitError::InvalidInput(
                    "`delivery_pr` takes the pull request's positive number".to_string(),
                )
            })
        })
        .transpose()?;
    let (Some(pull_request), Some(head_sha)) =
        (pull_request, optional_string(input, "delivery_head")?)
    else {
        return Err(OrbitError::InvalidInput(
            "linking a manually opened pull request takes `delivery_pr` and `delivery_head` \
             together (`--delivery-pr <number> --delivery-head <commit>`)"
                .to_string(),
        ));
    };
    let bind = match operator {
        Some(authorizer) => {
            task::ManualDeliveryBind::admitted(pull_request, head_sha, authorizer.provenance)?
        }
        None => task::ManualDeliveryBind::agent_session(
            pull_request,
            head_sha,
            session.remote_caller_machine_id().map(str::to_string),
        ),
    };
    Ok(Some(
        bind.with_reading(optional_string(input, "delivery_reading")?),
    ))
}

fn reject_fields_for_approve(input: &Value) -> Result<(), OrbitError> {
    let mut extras = update_object_fields(input)?
        .keys()
        .filter(|field| !APPROVE_ALLOWED_FIELDS.contains(&field.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if let Some(options) = input.get(TASK_CLI_OPTIONS_PARAM).and_then(Value::as_object) {
        extras.extend(
            options
                .keys()
                .filter(|option| option.as_str() != "approve")
                .cloned(),
        );
    }
    if extras.is_empty() {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "`approve` takes the task's next approval step and cannot be combined with field edits or a status: {}",
        extras.join(", ")
    )))
}

/// Whether this write takes the start body.
///
/// Every `in-progress` write goes through `start_task` so crew resolution and
/// `TaskStarted` survive, and so a non-pickup source is refused the same way
/// with or without extra fields. Field edits on a start write are absorbed by
/// the start body. The one exception is an operator's rescue close of a
/// `blocked` task, which starts no work and takes the ordinary governed
/// update, as every other status write does.
fn starts_work(
    from: TaskStatus,
    to: TaskStatus,
    input: &Value,
    operator: bool,
) -> Result<bool, OrbitError> {
    if to != TaskStatus::InProgress {
        return Ok(false);
    }
    Ok(!is_operator_rescue_close(
        from,
        to,
        optional_raw_string(input, "execution_summary")?.as_deref(),
        operator,
    ))
}

fn reject_fields_for_approval_transition(input: &Value) -> Result<(), OrbitError> {
    let fields = update_object_fields(input)?;
    let extras = fields
        .keys()
        .filter(|field| !APPROVAL_ALLOWED_FIELDS.contains(&field.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if extras.is_empty() {
        return Ok(());
    }

    Err(OrbitError::InvalidInput(format!(
        "status 'backlog' on a proposed task runs the guarded approval transition and cannot be combined with field edits: {}",
        extras.join(", ")
    )))
}

fn reject_lands_nothing_for_start(input: &Value) -> Result<(), OrbitError> {
    if update_object_fields(input)?.contains_key("lands_nothing") {
        return Err(OrbitError::InvalidInput(
            "`lands_nothing` is only valid when closing a task in review as done; remove it from a start request"
                .to_string(),
        ));
    }
    Ok(())
}
