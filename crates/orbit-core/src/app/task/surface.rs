//! Task commands from a command line or a server: each command's operation
//! identity, the registry verbs sent as fields, and the hand-written task
//! commands. Every flow calls the runtime method the surface called before.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    DASHBOARD_TASK_ANSWER_LIST, DASHBOARD_TASK_CLOSE, DASHBOARD_TASK_NEXT_STEP_RUN,
    DASHBOARD_TASK_PILOT_ADMISSION, DASHBOARD_TASK_POST_DEPLOY, DASHBOARD_TASK_REOPEN,
    DASHBOARD_TASK_REQUEUE, DASHBOARD_TASK_SETTLE_MERGED, DESKTOP_TASK_EDIT, GovernedOperation,
    agent_context_declared,
};
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_registry::workspace_registry;
use orbit_tools::ToolContext;
use orbit_types::task::{TaskWriteProvenance, TaskWriteSurface};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    Archive, Command, DashboardAction, DashboardOperation, DashboardWrite, Outcome, Publication,
    Read, Rechecked, SettleMerged, Shown, TaskRunReadPort, Written,
};
use crate::Core;
use crate::app::exec::Caller;
use crate::app::exec::Operation;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::ApplyToolAllowlist;
use crate::app::task::{
    StandingActCommand, StandingActs, TaskWriteMetadata, TaskWriteResponsePolicy,
    task_write_response_from_tool_answer, task_write_response_json, with_task_write_provenance,
};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::{Base, Run};

/// The operation `command` performs: the names its governance rows and its
/// audit row are keyed on. The audit names are the ones the command line
/// recorded for the same command.
pub(super) fn operation(command: &Command<'_>) -> Operation {
    let unlisted = |subcommand: &str| Operation::command("task", subcommand);
    match command {
        Command::Operation(verb, input) => {
            let fields = input.fields();
            let operation = Operation::of(*verb, fields).without_tool_row();
            let operation = match verb {
                // A lock listing or reservation names no task.
                TaskVerb::LocksList | TaskVerb::LocksReserve => operation.target(None, None),
                TaskVerb::LocksRelease => operation.target(
                    Some("reservation"),
                    fields
                        .get("reservation_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                ),
                TaskVerb::Add
                | TaskVerb::Update
                | TaskVerb::ArtifactPut
                | TaskVerb::ArtifactGet
                | TaskVerb::List
                | TaskVerb::Eligible
                | TaskVerb::Show
                | TaskVerb::Lint
                | TaskVerb::ReviewReset
                | TaskVerb::Repilot
                | TaskVerb::Requeue
                | TaskVerb::ResumeDelivery
                | TaskVerb::BlockTriage
                | TaskVerb::ReconcileReview
                | TaskVerb::RetryHandoff
                | TaskVerb::RecoverClaim
                | TaskVerb::RevokeHandoff
                | TaskVerb::Reject
                | TaskVerb::Delete => operation,
            };
            match input.dashboard_write() {
                Some(write) => apply_dashboard_governance(operation, write),
                None => operation,
            }
        }
        Command::Decision(verb, input) => Operation::of(*verb, input.fields()).without_tool_row(),
        Command::Archive(archive) => {
            unlisted("archive").target(Some("task"), Some(archive.id.clone()))
        }
        Command::Contention => unlisted("locks-contention"),
        Command::RecheckBlocked { .. } => unlisted("recheck-blocked"),
        Command::SettleMerged(settle) => match settle {
            SettleMerged::All => unlisted("settle-merged"),
            SettleMerged::Task { id } | SettleMerged::RecoveredClaim { id, .. } => {
                unlisted("settle-merged").target(Some("task"), Some(id.clone()))
            }
        },
        Command::Export { .. } => unlisted("export"),
        Command::Import { archive, .. } => {
            unlisted("import").target(None, Some(archive.to_str().unwrap_or_default().to_string()))
        }
        Command::Reindex { .. } => unlisted("reindex"),
        Command::Publication(publication) => match publication {
            Publication::Publish { .. } => {
                unlisted("publication-publish").target(Some("workspace"), None)
            }
            Publication::Status => unlisted("publication-status").target(Some("workspace"), None),
            Publication::Inspect(_) => {
                unlisted("publication-inspect").target(Some("publication"), None)
            }
            Publication::Restore { .. } => {
                unlisted("publication-restore").target(Some("workspace"), None)
            }
        },
        Command::Record(write) => {
            let operation = unlisted(write.verb).target(None, write.target_id.clone());
            apply_dashboard_governance(operation, write.as_ref())
        }
        Command::Read(read) => unlisted(match read {
            Read::Pages { .. } => "list",
            Read::Row { .. } | Read::Detail { .. } => "show",
            Read::Rows(_) => "list",
            Read::Locks => "locks-list",
            Read::CompletionByComplexity => "completion-by-complexity",
            Read::NextStep { .. } => "next-step-show",
            Read::AwaitedApproval { .. } => "awaited-approval",
        }),
        Command::StandingAct(command) => {
            let (subcommand, id) = match command {
                StandingActCommand::List => ("act-list", None),
                StandingActCommand::Add(_) => ("act-add", None),
                StandingActCommand::Update { id, .. } => ("act-update", Some(id)),
                StandingActCommand::SetEnabled { id, enabled: true } => ("act-on", Some(id)),
                StandingActCommand::SetEnabled { id, enabled: false } => ("act-off", Some(id)),
                StandingActCommand::Remove { id } => ("act-remove", Some(id)),
            };
            Operation::command("decision", subcommand)
                .target(Some("standing_act"), id.map(ToString::to_string))
        }
        Command::CouncilShow => Operation::command("decision", "council-show"),
        Command::CouncilReport => Operation::command("decision", "council-report"),
        Command::ActCheck { .. } => Operation::command("decision", "act-check"),
    }
}

/// The governed operation a dashboard task write requires, for early session
/// admission before request parsing or workspace work.
pub(super) fn dashboard_operation(operation: DashboardOperation) -> Operation {
    let subcommand = match operation {
        DashboardOperation::Close => "close",
        DashboardOperation::Reopen => "reopen",
        DashboardOperation::AnswerList => "answer_list",
        DashboardOperation::Requeue => "requeue",
        DashboardOperation::SettleMerged => "settle_merged",
        DashboardOperation::PilotAdmission => "pilot_admission",
        DashboardOperation::PostDeploy => "post_deploy",
        DashboardOperation::NextStepRun => "next_step_run",
        DashboardOperation::Propose => "propose",
    };
    Operation::dashboard_read("task", subcommand).requires(governed_dashboard_operation(operation))
}

pub(super) fn governed_dashboard_operation(
    operation: DashboardOperation,
) -> &'static GovernedOperation {
    match operation {
        DashboardOperation::Close => &DASHBOARD_TASK_CLOSE,
        DashboardOperation::Reopen => &DASHBOARD_TASK_REOPEN,
        DashboardOperation::AnswerList => &DASHBOARD_TASK_ANSWER_LIST,
        DashboardOperation::Requeue => &DASHBOARD_TASK_REQUEUE,
        DashboardOperation::SettleMerged => &DASHBOARD_TASK_SETTLE_MERGED,
        DashboardOperation::PilotAdmission => &DASHBOARD_TASK_PILOT_ADMISSION,
        DashboardOperation::PostDeploy => &DASHBOARD_TASK_POST_DEPLOY,
        DashboardOperation::NextStepRun => &DASHBOARD_TASK_NEXT_STEP_RUN,
        DashboardOperation::Propose => &DESKTOP_TASK_EDIT,
    }
}

fn apply_dashboard_governance(operation: Operation, write: &DashboardWrite) -> Operation {
    let Some((kind, target, arguments)) = dashboard_governance(write) else {
        return operation;
    };
    let governed = governed_dashboard_operation(kind);
    operation
        .requires(governed)
        .dashboard_row(governed, target, arguments, write.origin.clone())
}

fn dashboard_governance(write: &DashboardWrite) -> Option<(DashboardOperation, String, Value)> {
    match &write.action {
        DashboardAction::Close { id, request } => Some((
            DashboardOperation::Close,
            id.clone(),
            json!({
                "status": request.status,
                "force": request.force,
                "confirmed_runs": request.confirmed_runs,
            }),
        )),
        DashboardAction::Reopen { id } => Some((DashboardOperation::Reopen, id.clone(), json!({}))),
        DashboardAction::AnswerListed { entry, answer, .. } => Some((
            DashboardOperation::AnswerList,
            entry.id.clone(),
            json!({ "answer": answer }),
        )),
        DashboardAction::Requeue {
            id,
            discard_candidate,
            ..
        } => Some((
            DashboardOperation::Requeue,
            id.clone(),
            json!({ "discard_candidate": discard_candidate }),
        )),
        DashboardAction::SettleMerged { id, .. } => {
            Some((DashboardOperation::SettleMerged, id.clone(), json!({})))
        }
        DashboardAction::PilotAdmission { id, record, .. } => Some((
            DashboardOperation::PilotAdmission,
            id.clone(),
            json!({ "verdict": record.verdict_label() }),
        )),
        DashboardAction::PostDeploy { id, record, .. } => Some((
            DashboardOperation::PostDeploy,
            id.clone(),
            json!({ "criterion": record.criterion() }),
        )),
        DashboardAction::RunNextStep { id, step, tool, .. } => Some((
            DashboardOperation::NextStepRun,
            id.clone(),
            json!({ "step": step, "tool": tool }),
        )),
        DashboardAction::Propose(input) => Some((
            DashboardOperation::Propose,
            input.request_id.clone(),
            json!({ "request_id": input.request_id }),
        )),
        DashboardAction::Add { .. }
        | DashboardAction::Update { .. }
        | DashboardAction::Comment { .. }
        | DashboardAction::Approve { .. }
        | DashboardAction::Reject { .. }
        | DashboardAction::AnswerDecision { .. }
        | DashboardAction::Archive { .. } => None,
    }
}

/// Run `mutate` as the command line's own write.
fn as_command_line_write<T>(
    mutate: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    with_task_write_provenance(
        TaskWriteProvenance::new(Some(TaskWriteSurface::Cli), None),
        mutate,
    )
}

/// One task verb sent as fields: run it through the generic tool entry, as
/// the command line did, then gather what that surface renders beside the
/// tool's answer.
pub(super) fn operation_fields(
    core: &Core,
    verb: TaskVerb,
    mut fields: Value,
) -> Result<Outcome, OrbitError> {
    let runtime = core.run()?;
    let command_line = core.caller() == Caller::CommandLine;
    if command_line && acts_on_this_checkout(verb) {
        // The command line names no workspace: these act on its checkout.
        if let Some(object) = fields.as_object_mut() {
            object.insert(
                "workspace".to_string(),
                json!(runtime.base().paths().repo_root),
            );
        }
    }
    let full_record = fields.get("fields").is_none();
    let call = |fields| {
        ToolInvocationPort::run_tool_with_context(
            runtime,
            verb.spec().tool_name,
            fields,
            ToolContext {
                from_task_command: command_line,
                ..ToolContext::default()
            },
        )
    };
    // `task show` prints the whole record, which the tool's default bounds.
    let whole_show =
        (command_line && full_record && verb == TaskVerb::Show).then(|| fields.clone());
    let mut answer = call(fields)?;
    if let Some(input) = whole_show {
        answer = task::complete_task_show(answer, &input, call)?;
    }
    match verb {
        TaskVerb::Add | TaskVerb::Update | TaskVerb::ArtifactPut if command_line => {
            let (document, task, metadata) =
                task_write_response_from_tool_answer(runtime, &answer)?;
            Ok(Outcome::Written(Box::new(Written {
                document,
                task,
                metadata,
            })))
        }
        TaskVerb::Show if command_line && full_record => shown(runtime, answer),
        TaskVerb::LocksReserve => Ok(Outcome::Reservation(answer)),
        TaskVerb::Add
        | TaskVerb::Update
        | TaskVerb::ArtifactPut
        | TaskVerb::ArtifactGet
        | TaskVerb::LocksList
        | TaskVerb::LocksRelease
        | TaskVerb::List
        | TaskVerb::Eligible
        | TaskVerb::Show
        | TaskVerb::Lint
        | TaskVerb::ReviewReset
        | TaskVerb::Repilot
        | TaskVerb::Requeue
        | TaskVerb::ResumeDelivery
        | TaskVerb::BlockTriage
        | TaskVerb::ReconcileReview
        | TaskVerb::RetryHandoff
        | TaskVerb::RecoverClaim
        | TaskVerb::RevokeHandoff
        | TaskVerb::Reject
        | TaskVerb::Delete => Ok(Outcome::Answer(answer)),
    }
}

/// The verbs whose command line acts on the checkout it runs in.
fn acts_on_this_checkout(verb: TaskVerb) -> bool {
    match verb {
        TaskVerb::Add
        | TaskVerb::Repilot
        | TaskVerb::ReviewReset
        | TaskVerb::ReconcileReview
        | TaskVerb::Requeue
        | TaskVerb::RecoverClaim
        | TaskVerb::RevokeHandoff => true,
        TaskVerb::Update
        | TaskVerb::ArtifactPut
        | TaskVerb::ArtifactGet
        | TaskVerb::LocksList
        | TaskVerb::LocksReserve
        | TaskVerb::LocksRelease
        | TaskVerb::List
        | TaskVerb::Eligible
        | TaskVerb::Show
        | TaskVerb::Lint
        | TaskVerb::ResumeDelivery
        | TaskVerb::BlockTriage
        | TaskVerb::RetryHandoff
        | TaskVerb::Reject
        | TaskVerb::Delete => false,
    }
}

/// A task's full record with what the command line shows beside it: the
/// registered workspace it was read from, each relation target's status and
/// the run that owns the task.
fn shown(runtime: &Run, answer: Value) -> Result<Outcome, OrbitError> {
    let workspace = match runtime.base().opened_registered_workspace() {
        Some(opened) => opened.map(|(id, name)| (id.to_owned(), name.to_owned())),
        None => workspace_registry::load_registry_from(&workspace_registry::registry_path_for(
            &runtime.base().global_root(),
        ))
        .ok()
        .and_then(|registry| {
            workspace_registry::find_workspace_by_path(&registry, &runtime.base().paths().repo_root)
                .map(|workspace| (workspace.id.clone(), workspace.name.clone()))
        }),
    };
    let targets = answer
        .get("relations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|relation| relation.get("target").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect::<BTreeSet<_>>();
    let relation_statuses = if targets.is_empty() {
        BTreeMap::new()
    } else {
        task::task_status_index_for(runtime.stored(), &targets)?
    };
    // The observed read neither reconciles nor changes a stale run.
    let run = answer
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| matches!(*status, "in-progress" | "in_progress" | "review"))
        .and_then(|_| answer.get("job_run_id").and_then(Value::as_str))
        .filter(|run_id| !run_id.is_empty())
        .map(|run_id| match TaskJob(runtime).observed_job_run(run_id) {
            Ok(run) => Some(run),
            Err(error) => {
                tracing::warn!(
                    target: "orbit.cli.task",
                    %run_id,
                    %error,
                    "task run state could not be read"
                );
                None
            }
        });
    Ok(Outcome::Shown(Box::new(Shown {
        answer,
        workspace,
        relation_statuses,
        run,
    })))
}

pub(super) fn archive(runtime: &Run, archive: Archive) -> Result<Outcome, OrbitError> {
    let identity = task::TaskUpdateIdentity::of_process(runtime, None, None);
    as_command_line_write(|| {
        task::transition::archive_task_with_identity(runtime, &archive.id, archive.force, identity)
    })?;
    let task = task::get_task(runtime.stored(), &archive.id)?;
    task_write_response_json(
        runtime,
        &task,
        &TaskWriteResponsePolicy::FullRecord,
        &TaskWriteMetadata::default(),
    )
    .map(Outcome::Answer)
}

pub(super) fn recheck_blocked(runtime: &Run, confirm: bool) -> Result<Outcome, OrbitError> {
    let found = task::infra_blocked_tasks(runtime.stored())?;
    let transient = task::transient_infra_blocked_tasks(runtime)?;
    let (requeued, transient_requeued) = if confirm {
        as_command_line_write(|| {
            Ok((
                task::requeue_cleared_infra_blocked_tasks(runtime.stored())?,
                task::requeue_cleared_transient_infra_blocks(runtime)?,
            ))
        })?
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(Outcome::Rechecked(Rechecked {
        found,
        transient,
        requeued,
        transient_requeued,
    }))
}

pub(super) fn settle_merged(runtime: &Run, settle: SettleMerged) -> Result<Outcome, OrbitError> {
    as_command_line_write(|| match &settle {
        SettleMerged::RecoveredClaim {
            id,
            claim,
            pull_request,
            published_head,
        } => Ok(vec![super::settle_recovered_claim_merge(
            runtime,
            id,
            claim,
            *pull_request,
            published_head,
        )?]),
        SettleMerged::Task { id } => Ok(vec![super::settle_externally_merged_task(runtime, id)?]),
        SettleMerged::All => super::settle_externally_merged_tasks(runtime),
    })
    .map(Outcome::Settled)
}

/// The name this surface's operator writes are recorded under.
fn operator_label(base: &Base) -> String {
    match base.actor_label().trim() {
        "" => "human".to_string(),
        label => label.to_string(),
    }
}

/// One decision verb sent as fields. The reads and the channel's own two
/// verbs run through the generic tool entry; the operator's verbs are applied
/// here as this surface's human writer, which no tool call can reach.
pub(super) fn decision_fields(
    core: &Core,
    verb: DecisionVerb,
    fields: Value,
) -> Result<Outcome, OrbitError> {
    let runtime = core.run()?;
    let required = |name: &str| {
        fields
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| OrbitError::InvalidInput(format!("`{name}` is required")))
    };
    let operator = || operator_label(runtime.base());
    match verb {
        DecisionVerb::List
        | DecisionVerb::Show
        | DecisionVerb::Raise
        | DecisionVerb::Submit
        | DecisionVerb::Digest => ToolInvocationPort::run_tool_with_context(
            runtime,
            verb.spec().tool_name,
            fields,
            ToolContext::default(),
        )
        .map(Outcome::Answer),
        DecisionVerb::Answer => {
            let id = required("id")?;
            let answer = required("answer")?;
            let note = fields
                .get("note")
                .and_then(Value::as_str)
                .map(str::to_string);
            let actor = operator();
            as_command_line_write(|| {
                super::answer_decision_request_as_human(
                    runtime,
                    &id,
                    &answer,
                    note,
                    actor,
                    Some("cli".to_string()),
                )
            })
            .map(|request| Outcome::DecisionRequest(Box::new(request)))
        }
        DecisionVerb::Reverse => {
            let id = required("id")?;
            let actor = operator();
            as_command_line_write(|| super::reverse_decision_answer(runtime, &id, &actor))
                .map(|request| Outcome::DecisionRequest(Box::new(request)))
        }
        DecisionVerb::RuleAuto => {
            let rule = required("rule")?;
            let auto = match required("auto")?.as_str() {
                "on" => true,
                "off" => false,
                other => {
                    return Err(OrbitError::InvalidInput(format!(
                        "`auto` must be on or off, not `{other}`"
                    )));
                }
            };
            super::set_decision_rule_auto(runtime.base(), &rule, auto, &operator())?;
            Ok(Outcome::Answer(json!({ "rule": rule, "auto": auto })))
        }
        DecisionVerb::ChannelList => {
            super::list_decision_channels(runtime.base()).map(Outcome::Channels)
        }
        DecisionVerb::ChannelRegister
        | DecisionVerb::ChannelRevoke
        | DecisionVerb::ChannelRotateKey => {
            if agent_context_declared(runtime.base().env()) {
                return Err(OrbitError::PolicyDenied(
                    "registering, revoking or rotating a decision channel is the operator's: it is refused from an agent envelope, so no running code can mint itself a human".into(),
                ));
            }
            let channel = required("channel")?;
            match verb {
                DecisionVerb::ChannelRevoke => {
                    super::revoke_decision_channel(runtime.base(), &channel)
                }
                DecisionVerb::ChannelRotateKey => {
                    super::rotate_decision_channel_key(runtime.base(), &channel)
                }
                _ => {
                    let human = required("human")?;
                    let plugin = required("plugin")?;
                    let allowed_senders = fields
                        .get("allowed_senders")
                        .and_then(Value::as_array)
                        .map(|senders| {
                            senders
                                .iter()
                                .filter_map(|sender| sender.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let require_dkim_verification = fields
                        .get("require_dkim_verification")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    super::register_decision_channel_with_dkim_requirement(
                        runtime.base(),
                        &channel,
                        &human,
                        &plugin,
                        allowed_senders,
                        require_dkim_verification,
                    )
                }
            }
            .map(Outcome::Channel)
        }
        DecisionVerb::ApplyToolAllow
        | DecisionVerb::ApplyToolRevoke
        | DecisionVerb::ApplyToolList => {
            // Consent to run a plugin's effect at operator ceiling is the
            // operator's alone (§12.5). A plugin callback never reaches a
            // plain command: the CLI's pre-dispatch gate refuses it.
            if agent_context_declared(runtime.base().env()) {
                return Err(OrbitError::PolicyDenied(
                    concat!(
                        "allowing, revoking or listing decision apply tools is the operator's: ",
                        "it is refused from an agent envelope"
                    )
                    .into(),
                ));
            }
            let allowlist = ApplyToolAllowlist::new(
                &runtime.base().global_root(),
                runtime.stored().stores().host_store(),
            );
            match verb {
                DecisionVerb::ApplyToolList => allowlist.list().map(Outcome::ApplyTools),
                DecisionVerb::ApplyToolRevoke => allowlist
                    .revoke(&required("tool")?)
                    .map(|tool| Outcome::ApplyTool(Box::new(tool))),
                _ => allowlist
                    .allow(&required("tool")?, &operator())
                    .map(|tool| Outcome::ApplyTool(Box::new(tool))),
            }
        }
    }
}

/// `orbit decision act`'s reads and changes of the host's standing acts.
pub(super) fn standing_act(
    core: &Core,
    command: StandingActCommand,
) -> Result<Outcome, crate::Error> {
    let acts = StandingActs(core.base());
    let operator = operator_label(core.base());
    let written = match command {
        StandingActCommand::List => {
            return acts
                .list()
                .map(|list| Outcome::StandingActs(Box::new(list)));
        }
        StandingActCommand::Add(fields) => acts.add(fields, &operator),
        StandingActCommand::Update { id, change } => acts.update(id, change, &operator),
        StandingActCommand::SetEnabled { id, enabled } => acts.set_enabled(id, enabled, &operator),
        StandingActCommand::Remove { id } => acts.remove(id),
    }?;
    Ok(Outcome::StandingAct(Box::new(written)))
}

/// `orbit decision council report`. Its ballots stay sealed from council
/// members, so an agent envelope is refused.
pub(super) fn council_report(runtime: &Run) -> Result<Outcome, crate::Error> {
    if agent_context_declared(runtime.base().env()) {
        return Err(OrbitError::PolicyDenied(
            "the act council report is the operator's: it shows ballots a council member must \
             not read while a request is open"
                .into(),
        ));
    }
    super::ActCouncils(runtime).report().map(Outcome::Answer)
}
