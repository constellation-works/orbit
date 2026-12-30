use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::operation::{Effect, OperationVerb};
use orbit_common::governance::task::TaskVerb;
use orbit_core::app::CommandMeta;
use serde_json::Value;

use super::dispatch::core_env_dispatch;
use super::handler::dispatch_browser_kit;
use super::model::{
    BesideRunBroker, CommandDispatch, CommandOperation, RuntimeNeed, dispatch_mismatch,
};
use crate::command::Commands;
use crate::command::browser_kit::BrowserKitCommand;
use crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS;
use crate::command::operation::args::Invocation;
use crate::command::tool::{ToolCommand, ToolRunArgs, ToolRunBootstrap};
use crate::plugin_cli::PluginGroupInvocation;

/// A stored-run read opens as `reconciling` by default, so it may settle an
/// orphaned run. `--no-reconcile` promises a pure report, so it opens as
/// [`RuntimeNeed::Report`] and leaves pending migrations in place too.
pub(in crate::command::operation) fn observation_runtime_need(
    no_reconcile: bool,
    reconciling: RuntimeNeed,
) -> RuntimeNeed {
    if no_reconcile {
        RuntimeNeed::Report
    } else {
        reconciling
    }
}

pub(in crate::command::operation) fn admin_meta(
    command: &str,
    subcommand: Option<&str>,
    target_type: Option<&str>,
    target_id: Option<&str>,
) -> CommandMeta {
    CommandMeta {
        command: command.to_string(),
        subcommand: subcommand.map(String::from),
        tool_name: None,
        target_type: target_type.map(String::from),
        target_id: target_id.map(String::from),
        role: "admin".to_string(),
        arguments_json: None,
        job_run_id: None,
    }
}

/// The operation for a registry-derived command, from its spec.
///
/// A read opens the runtime without stale-run reconciliation; a write opens
/// the full runtime. Audit metadata comes from the noun and the CLI path, with
/// the positional record id as the target.
pub(in crate::command::operation) fn registry_operation<V: OperationVerb>(
    invocation: &Invocation<V>,
    dispatch: CommandDispatch,
) -> CommandOperation {
    let noun = V::noun();
    let (runtime_need, beside_run_broker) = match invocation.spec.effect {
        Effect::Read => (RuntimeNeed::ReadOnly, BesideRunBroker::Reads),
        Effect::Write => (
            RuntimeNeed::Required,
            BesideRunBroker::refused_for_tool(invocation.spec.tool_name),
        ),
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(admin_meta(
            noun.cli_name,
            Some(&invocation.audit_subcommand()),
            Some(noun.audit_target_type),
            invocation.target_id(),
        )),
        None,
        dispatch,
    )
    .beside_run_broker(beside_run_broker);
    operation.warn_unidentified_write = matches!(invocation.spec.effect, Effect::Write)
        && !invocation_names_caller(&invocation.input);
    operation
}

fn invocation_names_caller(input: &serde_json::Map<String, Value>) -> bool {
    ["model", "agent"].into_iter().any(|key| {
        input
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// The operation for a registry-derived task verb: [`registry_operation`],
/// plus the two facts the task spec does not hold.
///
/// A tool in `ID_RESOLVED_WORKSPACE_TOOLS` binds the workspace that owns the
/// task id, as `orbit tool run` and MCP do for the same tool; `lint` writes
/// only with `--restore-pruned`, so without it it opens the read-only runtime.
pub(in crate::command::operation) fn task_operation(
    invocation: &Invocation<TaskVerb>,
    dispatch: CommandDispatch,
) -> CommandOperation {
    let mut operation = registry_operation(invocation, dispatch);
    if ID_RESOLVED_WORKSPACE_TOOLS.contains(&invocation.spec.tool_name) {
        operation = operation.with_task_owner_id(invocation.target_id().map(ToOwned::to_owned));
    }
    match invocation.spec.verb {
        TaskVerb::Lint if invocation.input.get("restore_pruned") != Some(&Value::Bool(true)) => {
            operation.runtime_need = RuntimeNeed::ReadOnly;
            operation.beside_run_broker = BesideRunBroker::Reads;
            operation.warn_unidentified_write = false;
        }
        TaskVerb::LocksList | TaskVerb::LocksReserve => {
            if invocation.spec.verb == TaskVerb::LocksList {
                operation.warn_unidentified_write = false;
                // Listing releases expired reservations, so it writes.
                operation.beside_run_broker = BesideRunBroker::Refused {
                    tool: orbit_core::app::tool::is_active_builtin_tool(invocation.spec.tool_name)
                        .then(|| invocation.spec.tool_name.to_string()),
                    reason: Some("listing releases expired reservations"),
                };
            }
            if let Some(meta) = &mut operation.audit_meta {
                meta.target_type = None;
                meta.target_id = None;
            }
        }
        TaskVerb::LocksRelease => {
            if let Some(meta) = &mut operation.audit_meta {
                meta.target_type = Some("reservation".into());
                meta.target_id = invocation
                    .input
                    .get("reservation_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
            }
        }
        TaskVerb::ArtifactGet
        | TaskVerb::ArtifactPut
        | TaskVerb::Add
        | TaskVerb::Update
        | TaskVerb::Lint
        | TaskVerb::List
        | TaskVerb::Eligible
        | TaskVerb::Show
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
        | TaskVerb::Delete => {}
    }
    operation
}

/// The one operation behind `orbit config browser-kit`. Audit rows keep the
/// `browser-kit` command name, so history reads the same across the move.
pub(in crate::command::operation) fn browser_kit_operation(
    command: &BrowserKitCommand,
) -> CommandOperation {
    use crate::command::browser_kit::BrowserKitSubcommand;
    let subcommand = match &command.command {
        BrowserKitSubcommand::Status(_) => "status",
        BrowserKitSubcommand::Install(_) => "install",
        BrowserKitSubcommand::Verify(_) => "verify",
        BrowserKitSubcommand::Remove(_) => "remove",
    };
    let mut operation = CommandOperation::new(
        // The kit belongs to the host user; no workspace is opened.
        RuntimeNeed::Forbidden,
        Some(admin_meta(
            "browser-kit",
            Some(subcommand),
            Some("installation"),
            None,
        )),
        None,
        dispatch_browser_kit,
    )
    .beside_run_broker(match &command.command {
        BrowserKitSubcommand::Status(_) => BesideRunBroker::Reads,
        // The kit is installed for the host user, outside any Orbit root.
        BrowserKitSubcommand::Install(_)
        | BrowserKitSubcommand::Verify(_)
        | BrowserKitSubcommand::Remove(_) => BesideRunBroker::RefusedOnHost,
    });
    // `status` only reports the kit; every other verb writes kit state.
    if matches!(command.command, BrowserKitSubcommand::Status(_)) {
        operation.generation_pin_read_only = true;
    }
    operation
}

pub(in crate::command::operation) fn tool_operation(
    command: &ToolCommand,
    env: &Env,
) -> CommandOperation {
    use crate::command::tool::ToolSubcommand;
    let (subcommand, tool_name, target_type, target_id, role, json_output) = match &command.command
    {
        ToolSubcommand::Run(args) => (
            "run",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            Some(false),
        ),
        ToolSubcommand::List(_) => ("list", None, None, None, "admin".to_string(), None),
        // `show` and `doctor` invoke no tool, so the tool they inspect is
        // only their target. A `tool_name` would claim it ran.
        ToolSubcommand::Show(args) => (
            "show",
            None,
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Add(args) => (
            "add",
            args.name.clone(),
            Some("tool".to_string()),
            args.name.clone(),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Remove(args) => (
            "remove",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Enable(args) => (
            "enable",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Disable(args) => (
            "disable",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Doctor(args) => (
            "doctor",
            None,
            Some("tool".to_string()),
            args.name.clone(),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::CallState(args) => (
            "call-state",
            None,
            Some("call_key".to_string()),
            args.key.clone(),
            "admin".to_string(),
            None,
        ),
    };
    let runtime_need = match &command.command {
        ToolSubcommand::Run(args) => tool_call_runtime_need(args, env),
        ToolSubcommand::List(_)
        | ToolSubcommand::Show(_)
        | ToolSubcommand::Doctor(_)
        | ToolSubcommand::CallState(_) => RuntimeNeed::Report,
        ToolSubcommand::Add(_)
        | ToolSubcommand::Remove(_)
        | ToolSubcommand::Enable(_)
        | ToolSubcommand::Disable(_) => RuntimeNeed::Required,
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(CommandMeta {
            command: "tool".to_string(),
            subcommand: Some(subcommand.to_string()),
            tool_name,
            target_type,
            target_id,
            role,
            arguments_json: None,
            job_run_id: None,
        }),
        json_output,
        core_env_dispatch!(Tool),
    )
    .plugin_callback_entry_point(matches!(&command.command, ToolSubcommand::Run(_)))
    .beside_run_broker(match &command.command {
        ToolSubcommand::Run(_) => BesideRunBroker::Forwards,
        ToolSubcommand::List(_)
        | ToolSubcommand::Show(_)
        | ToolSubcommand::Doctor(_)
        | ToolSubcommand::CallState(_) => BesideRunBroker::Reads,
        ToolSubcommand::Add(_)
        | ToolSubcommand::Remove(_)
        | ToolSubcommand::Enable(_)
        | ToolSubcommand::Disable(_) => BesideRunBroker::refused_without_tool(),
    });
    if let ToolSubcommand::Run(args) = &command.command {
        operation.claimed_owner_tool = is_claimed_owner_call(args);
    }
    operation
}

/// The operation for `orbit <ns> <verb>`, the plugin spelling of
/// `orbit tool run <ns>.<verb>`: the same runtime need, audit row and dispatch.
/// `--explain` only prints that equivalent command, so it opens no workspace
/// and pins the generation read-only.
pub(in crate::command::operation) fn plugin_group_operation(
    invocation: &PluginGroupInvocation,
    env: &Env,
) -> CommandOperation {
    let args = &invocation.tool_run;
    let runtime_need = if let Some(message) = &invocation.input_error {
        RuntimeNeed::UnusableToolInput {
            message: message.clone(),
        }
    } else if invocation.explain {
        match args.parsed_input() {
            Ok(_) => RuntimeNeed::Forbidden,
            Err(error) => RuntimeNeed::UnusableToolInput {
                message: unusable_tool_input_message(error),
            },
        }
    } else {
        tool_call_runtime_need(args, env)
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(CommandMeta {
            command: "tool".to_string(),
            subcommand: Some("run".to_string()),
            tool_name: Some(args.name.clone()),
            target_type: Some("tool".to_string()),
            target_id: Some(args.name.clone()),
            role: "admin".to_string(),
            arguments_json: None,
            job_run_id: None,
        }),
        Some(false),
        |command, context| match command {
            Commands::PluginGroup(invocation) => {
                invocation.execute(|args| args.execute_with_env(context.core()?, context.env))
            }
            _ => dispatch_mismatch("PluginGroup"),
        },
    )
    .plugin_callback_entry_point(true)
    // It runs `orbit tool run`'s dispatch, which forwards the call.
    .beside_run_broker(BesideRunBroker::Forwards);
    operation.generation_pin_read_only = invocation.explain;
    if !invocation.explain {
        operation.claimed_owner_tool = is_claimed_owner_call(args);
    }
    operation
}

/// The runtime one tool call needs, chosen from its input.
fn tool_call_runtime_need(args: &ToolRunArgs, env: &Env) -> RuntimeNeed {
    match args.bootstrap_route(env) {
        Ok(ToolRunBootstrap::SelectedWorkspace(selector)) => {
            RuntimeNeed::SelectedWorkspace { selector }
        }
        Ok(ToolRunBootstrap::TaskOwner(task_id)) => RuntimeNeed::TaskOwner { task_id },
        Ok(ToolRunBootstrap::CwdWorkspace) if args.name == "orbit.attention" => {
            RuntimeNeed::HostReadOnly
        }
        Ok(ToolRunBootstrap::CwdWorkspace) => RuntimeNeed::Required,
        Err(error) => RuntimeNeed::UnusableToolInput {
            message: unusable_tool_input_message(error),
        },
    }
}

fn is_claimed_owner_call(args: &ToolRunArgs) -> bool {
    match orbit_types::tool::tool_family(&args.name) {
        Some(_) => args.parsed_input().is_ok_and(|input| {
            orbit_types::tool::is_claimed_owner_tool(orbit_types::tool::tool_operation_name(
                &args.name, &input,
            ))
        }),
        None => orbit_types::tool::is_claimed_owner_tool(&args.name),
    }
}

fn unusable_tool_input_message(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(message) => message,
        other => other.to_string(),
    }
}
