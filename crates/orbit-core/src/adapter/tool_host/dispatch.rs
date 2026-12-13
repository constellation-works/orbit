use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::{required_string, required_untrimmed_string};
use orbit_tools::{OrbitBuiltinAction, OrbitTaskScope};
use orbit_types::task::{TaskWriteProvenance, TaskWriteSurface};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::JobRunTrigger;
use serde_json::{Value, json};
use std::time::Instant;

use crate::Core;
use crate::app::resident::{self, ResidentActionTicket, ResidentCallAdmission};
use crate::app::task;
use crate::app::task::{
    TaskMutationAudit, audit_status_for_task_mutation_error, with_task_write_provenance,
};
use crate::app::task::{TaskResidentTicket, ToolCall, ToolCaller};
use crate::app::tool_call;
use crate::app::{
    agent, attention, auto_task, automation, codebase, drain, experiment, friction, notice,
    remote_command, run, search, workspace,
};
use crate::runtime::authorization::resolved_caller_capabilities;

/// The `task.mutation` row a call owes beyond its outcome.
struct MutationAudit {
    verb: &'static str,
    detail: Value,
    /// Recorded when the call's result names no target of its own.
    requested_target: Option<String>,
}

/// How a transport-successful task mutation settled: the task it wrote and,
/// when the store refused it with a response the caller still receives, the
/// status and reason to record instead of success.
#[derive(Clone)]
pub(in crate::adapter::tool_host) struct MutationOutcome {
    pub(in crate::adapter::tool_host) target: Option<String>,
    pub(in crate::adapter::tool_host) unapplied: Option<(AuditEventStatus, String)>,
}

impl MutationOutcome {
    fn applied(target: Option<String>) -> Self {
        Self {
            target,
            unapplied: None,
        }
    }
}

/// Provenance for a run this call submits [ORB-13016].
///
/// The MCP adapter mints an origin session id for every session it serves;
/// `orbit tool run` and in-process callers carry none, so they stay `cli`.
fn submission_trigger(session_context: &ToolSessionContext) -> JobRunTrigger {
    if session_context.origin_session_id.is_some() {
        JobRunTrigger::mcp()
    } else {
        JobRunTrigger::cli()
    }
}

/// Native commands have no transport; `tool run` supplies a local one.
/// MCP (including local stdio) always mints an origin session id.
fn session_write_surface(session: &ToolSessionContext) -> TaskWriteSurface {
    session.write_surface.unwrap_or_else(|| {
        if session.origin_session_id.is_some() || session.transport == Some(McpTransport::SshMcp) {
            TaskWriteSurface::Mcp
        } else {
            TaskWriteSurface::Cli
        }
    })
}

fn session_write_provenance(
    session: &ToolSessionContext,
    surface: TaskWriteSurface,
) -> TaskWriteProvenance {
    let caller = match surface {
        TaskWriteSurface::Mcp => session.resolved_session_caller(),
        TaskWriteSurface::Cli | TaskWriteSurface::Web => session
            .write_caller
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| session.remote_caller_machine_id().map(ToOwned::to_owned)),
    };
    TaskWriteProvenance::new(Some(surface), caller)
}

/// Run `run` under the session's write provenance and, when `audit` is set and
/// the caller is a session, record its `task.mutation` row. `settle` names the
/// task a transport-successful result wrote and whether the store applied it.
fn run_audited_task_mutation<T>(
    core: &Core,
    session_context: &ToolSessionContext,
    (agent, model): (Option<&str>, Option<&str>),
    audit: Option<MutationAudit>,
    settle: impl FnOnce(&T) -> MutationOutcome,
    run: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let runtime = core.runtime();
    let surface = session_write_surface(session_context);
    let provenance = session_write_provenance(session_context, surface);
    let caller = provenance.caller.clone();
    let started = Instant::now();
    let result = with_task_write_provenance(provenance, run);
    let is_session = session_context.transport.is_some()
        || session_context.origin_session_id.is_some()
        || session_context.write_surface.is_some();
    if let Some(audit) = audit
        && is_session
    {
        let (status, error_message, target_id) = match &result {
            Ok(value) => {
                let outcome = settle(value);
                let target = outcome.target.or(audit.requested_target);
                match outcome.unapplied {
                    Some((status, message)) => (status, Some(message), target),
                    None => (AuditEventStatus::Success, None, target),
                }
            }
            Err(error) => (
                audit_status_for_task_mutation_error(error),
                Some(error.to_string()),
                audit.requested_target,
            ),
        };
        let role = task::resolve_task_mutation_audit_role(runtime.base(), agent, model);
        task::record_task_mutation_audit(
            runtime.stored(),
            TaskMutationAudit {
                verb: audit.verb,
                target_id: target_id.as_deref(),
                role: &role,
                surface,
                caller: caller.as_deref(),
                status,
                duration_ms: started.elapsed().as_millis() as i64,
                error_message,
                detail: audit.detail,
                session_context: Some(session_context),
            },
        );
    }
    result
}

fn task_verb_mutation_name(verb: TaskVerb, input: &Value) -> Option<&'static str> {
    match verb {
        TaskVerb::Add => Some("add"),
        TaskVerb::Update => Some("update"),
        TaskVerb::ArtifactPut => Some("artifact_put"),
        TaskVerb::ReviewReset => Some("review_reset"),
        TaskVerb::Repilot => Some("repilot"),
        TaskVerb::Requeue => Some("requeue"),
        TaskVerb::ResumeDelivery => Some("resume_delivery"),
        TaskVerb::BlockTriage => (input.get("action").and_then(Value::as_str)
            != Some("candidates"))
        .then_some("block_triage"),
        TaskVerb::ReconcileReview => Some("reconcile_review"),
        TaskVerb::RetryHandoff => Some("retry_handoff"),
        TaskVerb::RecoverClaim => Some("recover_claim"),
        TaskVerb::RevokeHandoff => Some("revoke_handoff"),
        TaskVerb::Reject => Some("reject"),
        TaskVerb::Delete => Some("delete"),
        TaskVerb::Lint => (input.get("restore_pruned").and_then(Value::as_bool) == Some(true))
            .then_some("lint_restore_pruned"),
        TaskVerb::ArtifactGet
        | TaskVerb::LocksList
        | TaskVerb::LocksReserve
        | TaskVerb::LocksRelease
        | TaskVerb::List
        | TaskVerb::Eligible
        | TaskVerb::Show => None,
    }
}

pub(super) fn execute(
    core: &Core,
    task_scope: &OrbitTaskScope,
    brokered_resident: bool,
    caller: ToolCaller<'_>,
    action: OrbitBuiltinAction,
    input: Value,
) -> Result<Value, OrbitError> {
    let runtime = core.runtime();
    let requested_field = matches!(action, OrbitBuiltinAction::Task(TaskVerb::Show))
        .then(|| task::singular_field(&input))
        .flatten();
    let (mut input, mut redaction_report) =
        super::artifact_redaction::sanitize_tool_input(action, input)?;
    let resident_response = super::artifact_redaction::ResidentResponse::for_call(
        resident::BlindSeats(runtime.host()),
        task_scope.run_id.as_deref(),
        brokered_resident,
        action,
        &mut input,
    )?;
    let consensus_input = resident::take_consensus_input(&mut input);
    let ticket = match resident::admit_resident_cycle_call(
        runtime,
        task_scope.run_id.as_deref(),
        brokered_resident,
        action.tool_name(),
        super::resident_guard::resident_guard_class(action, &input),
        &input,
        consensus_input.as_ref(),
    )? {
        ResidentCallAdmission::Proceed => None,
        ResidentCallAdmission::Ledgered(ticket) => Some(ticket),
        ResidentCallAdmission::AlreadyDone(answer) => return Ok(answer),
    };
    let mut provenance = session_write_provenance(
        caller.session_context,
        session_write_surface(caller.session_context),
    );
    let actor = runtime.host().session_record_actor(
        caller.session_context,
        task_scope.run_id.as_deref(),
        caller
            .activity
            .and_then(|activity| activity.task_id.as_deref())
            .or(task_scope.task_id.as_deref()),
        caller.agent.as_deref(),
        caller.model.as_deref(),
    );
    provenance.actor = Some(
        task::current_task_write_provenance()
            .and_then(|write| write.actor)
            .filter(|outer| {
                (outer.job_run_id.is_some() && actor.job_run_id.is_none())
                    // A council's approved call is written by the council,
                    // whichever member run's broker carried the ballot that
                    // reached the threshold.
                    || outer.label == orbit_types::task::ACT_COUNCIL_ACTOR
            })
            .unwrap_or_else(|| Box::new(actor)),
    );
    let mut result = with_task_write_provenance(provenance, || {
        execute_admitted(
            core,
            task_scope,
            caller,
            action,
            input,
            ticket.as_ref().map(|ticket| (ticket, brokered_resident)),
            &mut redaction_report,
        )
    });
    if let Some(ticket) = ticket {
        resident::close_resident_action(runtime, ticket, &mut result)?;
    }
    if let (Some(projection), Ok(response)) = (resident_response, &mut result) {
        projection.project(action, response)?;
    }
    // A council member reads blind: no ballot of its council, and no crew,
    // model or provider on any record. The run is the host's binding, or
    // the invocation a member's nested process was dispatched under.
    if let Ok(response) = &mut result
        && (task_scope
            .run_id
            .as_deref()
            .is_some_and(|run_id| runtime.stored().is_act_council_run(run_id))
            || runtime.stored().env_names_act_council(runtime.base().env()))
    {
        task::council_member_read(response, requested_field.as_deref());
    }
    result
}

fn execute_admitted(
    core: &Core,
    task_scope: &OrbitTaskScope,
    caller: ToolCaller<'_>,
    action: OrbitBuiltinAction,
    input: Value,
    resident_call: Option<(&ResidentActionTicket, bool)>,
    redaction_report: &mut super::artifact_redaction::ArtifactRedactionReport,
) -> Result<Value, OrbitError> {
    let runtime = core.runtime();
    // Only the authenticated broker can substitute the resident ledger
    // for checks on operator-only operations.
    let resident_action_key = resident_call
        .filter(|(_, brokered)| *brokered)
        .map(|(ticket, _)| ticket.resident_action_key());
    let ToolCaller {
        session_context,
        agent,
        model,
        reservation_owner,
        activity,
    } = caller;
    if session_context.worker_invocation.is_some()
        && let OrbitBuiltinAction::Task(verb) = action
        && task_verb_mutation_name(verb, &input).is_some()
        && let Some(run_id) = task_scope.run_id.as_deref()
    {
        run::ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
    }
    if let Some(mut result) =
        super::worker_tools::execute(runtime, session_context, action, &input)?
    {
        super::artifact_redaction::finish_tool_response(
            runtime.stored(),
            action,
            &mut result,
            redaction_report,
            session_context
                .worker_invocation
                .as_ref()
                .map(|binding| binding.task_id.as_str()),
            agent.as_deref(),
            model.as_deref(),
        )?;
        return Ok(result);
    }
    // An operator is a caller holding operator capability and naming no
    // agent identity; only such a caller can close out a rescued blocked
    // task without starting work on it.
    let operator = agent.is_none()
        && model.is_none()
        && resolved_caller_capabilities(runtime.base().env(), session_context)
            .contains(&McpCapability::Operator);
    let agent_for_audit = agent.clone();
    let model_for_audit = model.clone();
    let mut persisted_task_id = None;
    let mut response = match action {
        OrbitBuiltinAction::AutoTask(AutoTaskVerb::Mint)
            if input.get("acknowledge_unconditional").is_some() =>
        {
            let name = required_string(&input, &["name"], "name")?;
            // The guarded receipt echoes the selector exactly as the caller sent it (ORB-33741).
            let workspace = required_untrimmed_string(&input, &["workspace"], "workspace")?;
            let acknowledge_unconditional = input["acknowledge_unconditional"]
                .as_bool()
                .ok_or_else(|| {
                    OrbitError::InvalidInput("acknowledge_unconditional must be a boolean".into())
                })?;
            auto_task::exec(
                core,
                auto_task::Command::AcknowledgedMint {
                    name,
                    workspace,
                    acknowledge_unconditional,
                },
            )
            .map(auto_task::Outcome::into_value)
        }
        OrbitBuiltinAction::AutoTask(verb) => auto_task::exec(
            core,
            auto_task::Command::Operation(
                verb,
                auto_task::Input::from_tool_entry(input, tool_call::Caller::default()),
            ),
        )
        .map(auto_task::Outcome::into_value),
        OrbitBuiltinAction::DesktopAutomation => {
            super::desktop::automation::control(runtime, input, submission_trigger(session_context))
        }
        OrbitBuiltinAction::DesktopRead => {
            super::desktop::task::read(runtime, session_context, input)
        }
        OrbitBuiltinAction::DesktopTaskSnapshot => {
            super::desktop::task::snapshot(runtime, session_context, input)
        }
        OrbitBuiltinAction::DesktopTaskWrite => run_audited_task_mutation(
            core,
            session_context,
            (agent_for_audit.as_deref(), model_for_audit.as_deref()),
            Some(MutationAudit {
                verb: "desktop_write",
                detail: json!({"tool": "orbit.desktop.task.write"}),
                requested_target: input
                    .get("operation")
                    .and_then(|operation| operation.get("id"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            }),
            |(_, outcome): &(Value, MutationOutcome)| outcome.clone(),
            || super::desktop::task::write(runtime, session_context, input, agent, model),
        )
        .map(|(value, _)| value),
        OrbitBuiltinAction::Agents(verb) => agent::exec(
            core,
            agent::Command::Operation(
                verb,
                agent::Input::from_tool_entry(
                    input,
                    tool_call::Caller {
                        session: session_context.clone(),
                        ..tool_call::Caller::default()
                    },
                ),
            ),
        )?
        .into_value(),
        OrbitBuiltinAction::Attention(_) => attention::exec(
            core,
            attention::Command::Query(attention::Input::from_tool_entry(
                input,
                tool_call::Caller {
                    session: session_context.clone(),
                    run_id: task_scope.run_id.clone(),
                    ..tool_call::Caller::default()
                },
            )),
        )
        .and_then(|outcome| match outcome {
            attention::Outcome::Envelope(value) => Ok(value),
            attention::Outcome::Waited(_) | attention::Outcome::NextPress(_) => {
                Err(OrbitError::Execution(
                    "the attention read answered with another outcome".to_string(),
                ))
            }
        }),
        OrbitBuiltinAction::Codebase(verb) => codebase::exec(
            core,
            codebase::Command::Operation(
                verb,
                codebase::Input::from_tool_entry(input, tool_call::Caller::default()),
            ),
        )?
        .into_value(),
        OrbitBuiltinAction::Automation(verb) => automation::exec(
            core,
            automation::Command::Operation(
                verb,
                automation::Input::from_tool_entry(input, tool_call::Caller::default()),
            ),
        )
        .map(automation::Outcome::into_value),
        OrbitBuiltinAction::Decision(verb) => {
            if matches!(
                verb,
                DecisionVerb::Submit | DecisionVerb::Raise | DecisionVerb::PluginRaise
            ) && let Some(run_id) = task_scope.run_id.as_deref()
            {
                run::ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
            }
            run_audited_task_mutation(
                core,
                session_context,
                (agent_for_audit.as_deref(), model_for_audit.as_deref()),
                matches!(
                    verb,
                    DecisionVerb::Submit | DecisionVerb::Raise | DecisionVerb::PluginRaise
                )
                .then(|| MutationAudit {
                    verb: match verb {
                        DecisionVerb::Submit => "decision_submit",
                        DecisionVerb::PluginRaise => "decision_plugin_raise",
                        _ => "decision_raise",
                    },
                    detail: json!({"tool": "orbit.decision"}),
                    requested_target: None,
                }),
                |value: &Value| {
                    MutationOutcome::applied(
                        value
                            .get("task_id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                    )
                },
                || {
                    task::exec(
                        core,
                        task::Command::Decision(
                            verb,
                            task::Input::from_tool_entry(
                                input,
                                ToolCall {
                                    caller: ToolCaller {
                                        session_context,
                                        agent,
                                        model,
                                        reservation_owner,
                                        activity,
                                    },
                                    operator,
                                    resident_action_key,
                                    resident_ticket: resident_call
                                        .map(|(ticket, _)| ticket as &dyn TaskResidentTicket),
                                },
                            ),
                        ),
                    )
                    .and_then(task::Outcome::into_tool_answer)
                    .map(|(answer, _)| answer)
                },
            )
        }
        OrbitBuiltinAction::Experiment(verb) => experiment::exec(
            core,
            experiment::Command::new(
                verb,
                experiment::Input::from_tool_entry(
                    input,
                    tool_call::Caller {
                        agent,
                        model,
                        ..tool_call::Caller::default()
                    },
                ),
            ),
        )
        .map(experiment::Outcome::into_value),
        OrbitBuiltinAction::CommandExec => remote_command::exec(
            core,
            remote_command::Command::Exec {
                input,
                agent,
                model,
            },
        )
        .map(remote_command::Outcome::into_value),
        OrbitBuiltinAction::Drain(verb) => {
            run::exec(core, drain::tool(session_context, verb, input)).map(|outcome| outcome.value)
        }
        // ADR-0209 bearing 1 [ORB-10358]: the friction handler table is the
        // friction app, keyed by the registry's verb enum. This entry already
        // authorized and audited the call.
        OrbitBuiltinAction::Friction(verb) => friction::exec(
            core,
            friction::Command::new(
                verb,
                friction::Input::from_tool_entry(input, model, session_context.clone()),
            ),
        )
        .map(friction::Outcome::into_value),
        OrbitBuiltinAction::ConfigSet => {
            match crate::app::config::exec(core, crate::app::config::Command::ResidentSet(input))? {
                crate::app::config::Outcome::ResidentSet(value) => Ok(value),
                _ => Err(OrbitError::Execution(
                    "config set answered with another command's outcome".into(),
                )),
            }
        }
        OrbitBuiltinAction::PipelineInvoke => {
            let trigger = submission_trigger(session_context);
            let command = if resident_action_key.is_some() && input["default_input"] == true {
                run::Command::resident_catalog_invoke_default(input, agent.or(model), trigger)
            } else {
                run::Command::pipeline_invoke(input, agent, model, reservation_owner, trigger)
            };
            run::exec(core, command).map(|outcome| outcome.value)
        }
        OrbitBuiltinAction::PipelineCancel => {
            run::exec(core, run::Command::pipeline_cancel(input, agent.or(model)))
                .map(|outcome| outcome.value)
        }
        OrbitBuiltinAction::PipelineWait => {
            run::exec(core, run::Command::pipeline_wait(input, agent, model))
                .map(|outcome| outcome.value)
        }
        OrbitBuiltinAction::Search(verb) => {
            let mut input = input;
            orbit_common::governance::search::normalize_legacy_input(&mut input);
            search::exec(
                core,
                search::Command::Operation(
                    verb,
                    search::Input::from_tool_entry(
                        input,
                        tool_call::Caller {
                            session: session_context.clone(),
                            ..Default::default()
                        },
                    ),
                ),
            )?
            .into_value()
        }
        OrbitBuiltinAction::Task(verb) => {
            let mutation_verb = task_verb_mutation_name(verb, &input);
            if mutation_verb.is_some()
                && let Some(run_id) = task_scope.run_id.as_deref()
            {
                run::ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
            }
            let input_task_id = input
                .get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let audit = mutation_verb.map(|mutation_verb| {
                let mut detail = serde_json::Map::new();
                detail.insert("tool".into(), json!(verb.tool_name()));
                if let Some(requested_status) = input.get("status").and_then(Value::as_str) {
                    detail.insert("status".into(), json!(requested_status));
                }
                MutationAudit {
                    verb: mutation_verb,
                    detail: Value::Object(detail),
                    requested_target: input_task_id.clone(),
                }
            });
            let comment_checkpoint = (verb == TaskVerb::Update)
                .then(|| {
                    input
                        .get("comment")
                        .and_then(Value::as_str)
                        .filter(|comment| crate::app::resident::is_checkpoint_comment_json(comment))
                        .map(ToOwned::to_owned)
                })
                .flatten();
            let result = run_audited_task_mutation(
                core,
                session_context,
                (agent_for_audit.as_deref(), model_for_audit.as_deref()),
                audit,
                |(_, written_id): &(Value, Option<String>)| {
                    MutationOutcome::applied(written_id.clone())
                },
                || {
                    task::exec(
                        core,
                        task::Command::Operation(
                            verb,
                            task::Input::from_tool_entry(
                                input,
                                ToolCall {
                                    caller: ToolCaller {
                                        session_context,
                                        agent,
                                        model,
                                        reservation_owner,
                                        activity,
                                    },
                                    operator,
                                    resident_action_key,
                                    resident_ticket: resident_call
                                        .map(|(ticket, _)| ticket as &dyn TaskResidentTicket),
                                },
                            ),
                        ),
                    )
                    .and_then(task::Outcome::into_tool_answer)
                },
            );
            if let Some(comment) = comment_checkpoint.as_deref()
                && let Some(target_id) = input_task_id.as_deref()
            {
                let parsed = serde_json::from_str::<Value>(comment).ok();
                match &result {
                    Ok(_) => resident::clear_resident_checkpoint_refusal_on_accept(
                        runtime.stored(),
                        target_id,
                        task_scope.run_id.as_deref(),
                        parsed.as_ref(),
                    ),
                    Err(error) => resident::record_resident_checkpoint_refusal_if_live(
                        runtime.stored(),
                        target_id,
                        task_scope.run_id.as_deref(),
                        parsed.as_ref(),
                        error,
                    ),
                }
            }
            let (response, written) = result?;
            persisted_task_id = written;
            Ok(response)
        }
        OrbitBuiltinAction::Workflow(verb) => run::exec(
            core,
            run::Command::workflow(
                session_context,
                verb,
                input,
                agent,
                model,
                submission_trigger(session_context),
            ),
        )
        .map(|outcome| outcome.value),
        OrbitBuiltinAction::Notice(verb) => notice::exec(
            core,
            notice::Command::Operation(
                verb,
                notice::Input::from_tool_entry(
                    input,
                    tool_call::Caller {
                        session: session_context.clone(),
                        run_id: task_scope.run_id.clone(),
                        task_id: task_scope.task_id.clone(),
                        activity: activity.cloned(),
                        agent: None,
                        model,
                    },
                ),
            ),
        )?
        .into_value(),
        OrbitBuiltinAction::Resident(verb) => resident::exec(
            core,
            resident::Command::Operation(
                verb,
                resident::Input::from_tool_entry(
                    input,
                    tool_call::Caller {
                        session: session_context.clone(),
                        run_id: task_scope.run_id.clone(),
                        task_id: task_scope.task_id.clone(),
                        activity: None,
                        agent,
                        model,
                    },
                ),
            ),
        )
        .map(resident::Outcome::into_value),
        OrbitBuiltinAction::WorkspaceClaim(verb) => workspace::exec(
            core,
            workspace::Command::Claim {
                verb,
                input,
                agent,
                model,
            },
        )
        .and_then(|outcome| match outcome {
            workspace::Outcome::Answer(answer) => Ok(answer),
            _ => Err(OrbitError::Execution(
                "workspace claim returned an unrelated outcome".to_string(),
            )),
        }),
    }?;
    super::artifact_redaction::finish_tool_response(
        runtime.stored(),
        action,
        &mut response,
        redaction_report,
        persisted_task_id.as_deref(),
        agent_for_audit.as_deref(),
        model_for_audit.as_deref(),
    )?;
    Ok(response)
}
