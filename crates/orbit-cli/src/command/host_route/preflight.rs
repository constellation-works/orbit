use orbit_cmd::hosts::{self, HostWorkspaceRoute, TaskIdRoute};
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::notice::NoticeVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_mcp::federated::{MachineQualifiedSelector, is_id_routed_tool};
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::tool::{McpCapability, ToolSessionContext, tool_family, tool_operation_name};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::Path;

use super::request::{
    caller_authority, caller_authority_for_declared_model, carry_declared_model, deliver,
    input_declared_model, is_workspace_routed_task,
};
use super::standing_act;
use crate::command::attention::AttentionCommand;
use crate::command::decision::{DecisionCommand, DecisionSubcommand};
use crate::command::run::RunSubcommand;
use crate::command::task::operation::{require_update_fields, retry_owner_workspace};
use crate::command::task::{TaskInvocation, TaskSubcommand};
use crate::command::tool::{self, ToolSubcommand};
use crate::command::{Cli, CommandOut, Commands, mcp};
use crate::entry::forward_warning::ForwardWarning;
use crate::entry::resolved::Resolved;
use crate::output::{attention, notice};

/// What the preflight decided.
pub(crate) enum Preflight {
    /// Run here, as before. `--host` may have rewritten the selector.
    Local,
    /// The call went to another host; this is its outcome.
    Remote(CommandOut),
}

/// How a workspace-less notice list's merged answer renders.
enum AggregateRender {
    Notice(NoticeVerb),
    ToolRun(tool::ToolRunShape),
}

/// Route `cli` before bootstrap: resolve `--host`, then deliver a call that
/// belongs to another host there.
pub(crate) fn preflight(
    cli: &mut Cli,
    env: &Env,
    resolved: &Resolved,
    command_changed: &mut bool,
    forward_warning: &mut ForwardWarning,
) -> Result<Preflight, OrbitError> {
    if let Commands::Decision(decision) = &cli.command
        && let DecisionSubcommand::Act(act) = &decision.command
    {
        if let Some(answer) = standing_act::on_other_host(&act.command, env, resolved)? {
            return Ok(Preflight::Remote(Ok(answer.into())));
        }
        // A change is audited in a workspace; away from any, the host's own.
        if !act.command.reads()
            && workspace_less(cli, env)?
            && let Some(selected) =
                hosts::configured_decision_host_workspace(env, resolved.global_root()?)?
        {
            set_workspace_value(cli, selected.workspace.id)?;
            *command_changed = true;
        }
        return Ok(Preflight::Local);
    }
    let host = requested_host(&cli.command);
    if host.is_none() && !may_route(cli) {
        return Ok(Preflight::Local);
    }
    let global_root = resolved.global_root()?;
    // Plugin callbacks cannot use the host's SSH credentials. Refuse before
    // discovery as well as delivery, using the same root that authenticates
    // local callback sessions. Resolving --host can itself attempt SSH.
    if let Some(args) = tool_call(&cli.command)
        && let Some(selector) = workspace_value(cli)?
    {
        let destination = if let Some(host) = host.as_deref()
            && hosts::host_ssh_target(global_root, host)?.is_some()
        {
            Some(format!("--host {host} --workspace {selector}"))
        } else if hosts::selector_remote_host(global_root, &selector)?.is_some() {
            Some(selector)
        } else {
            None
        };
        if let Some(destination) = destination {
            orbit_core::app::plugin::refuse_plugin_child_remote_callback(
                env,
                resolved.generation_root()?,
                &args.name,
                &destination,
            )?;
        }
    }
    if let Some(args) = tool_call(&cli.command)
        && let Some(selector) = workspace_value(cli)?
    {
        orbit_cmd::registry_runtime::refuse_cli_callback_workspace(
            env,
            resolved.generation_root()?,
            &args.name,
            &selector,
        )?;
    }
    // A claimed worker's calls follow its owner binding, never a prefix.
    if resolved.worker_binding(env)?.is_some() {
        if host.is_some() {
            return Err(OrbitError::InvalidInput(
                "--host is not available to a claimed worker; its calls follow the owner \
                 binding"
                    .into(),
            ));
        }
        return Ok(Preflight::Local);
    }
    if let Commands::Task(task) = &cli.command
        && routed_command_id(&task.command).is_none()
        && !is_workspace_routed_task(&task.command)
        && let Some(selector) = workspace_value(cli)?
        && let Ok(qualified) = selector.parse::<MachineQualifiedSelector>()
        && !is_local_machine_id(global_root, qualified.machine_id())?
    {
        return Err(OrbitError::InvalidInput(format!(
            "--workspace '{selector}' names another host; this task command runs on this \
             machine and takes no --host. Run it on that host with `ssh <target> orbit task …`, \
             or use `orbit tool run <tool> --workspace {selector}` for a supported task tool \
             (see `orbit host list`)"
        )));
    }
    if let Commands::Run(run) = &mut cli.command
        && let RunSubcommand::Auto(auto) = &mut run.command
    {
        if let Some(pull) = auto.pull.as_mut() {
            *pull = hosts::pull_selector(env, global_root, auto.host.as_deref(), pull)?;
            *command_changed = true;
        }
        return Ok(Preflight::Local);
    }
    if matches!(&cli.command, Commands::Notice(_)) {
        return notice_preflight(cli, global_root, env);
    }
    if let Commands::Attention(attention) = &cli.command {
        return attention_preflight(cli, attention, global_root, env);
    }
    if is_cli_decision_raise(&cli.command) {
        return decision_raise_preflight(
            cli,
            global_root,
            resolved,
            env,
            command_changed,
            forward_warning,
        );
    }
    if is_retry_handoff(&cli.command) {
        return retry_handoff_preflight(
            cli,
            host,
            global_root,
            env,
            command_changed,
            forward_warning,
        );
    }
    if let Some(host) = host {
        let value = workspace_value(cli)?.ok_or_else(|| {
            OrbitError::InvalidInput(
                "--host names the host for --workspace; pass --workspace <name or ws_*> as that \
                 host lists it"
                    .into(),
            )
        })?;
        if let Commands::Task(task) = &cli.command
            && let TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) = &task.command
            && invocation.spec.verb == TaskVerb::Update
        {
            require_update_fields(&invocation.input)?;
        }
        let route = hosts::resolve_host_workspace(env, global_root, &host, &value)?;
        raise_forward_warning(&route, forward_warning);
        let resolved = match route {
            HostWorkspaceRoute::Local { workspace_id, .. } => workspace_id,
            HostWorkspaceRoute::Remote { selector, .. } => selector,
        };
        set_workspace_value(cli, resolved)?;
        *command_changed = true;
    }
    let Some(task_id) = routed_task_id(&cli.command)? else {
        return deliver_by_selector(cli, global_root, env, command_changed);
    };
    if let Some(selector) = workspace_value(cli)? {
        let Some(holder) = hosts::selector_remote_host(global_root, &selector)? else {
            return Ok(Preflight::Local);
        };
        return deliver(cli, global_root, &holder, Some(selector), env);
    }
    // `--root` / `ORBIT_ROOT` names the store explicitly, as a selector does.
    if explicit_root(cli, env) {
        return Ok(Preflight::Local);
    }
    match hosts::route_task_id(global_root, &task_id)? {
        TaskIdRoute::Local => Ok(Preflight::Local),
        TaskIdRoute::Remote(holder) => {
            if let Commands::Tool(tool) = &cli.command
                && let ToolSubcommand::Run(args) = &tool.command
            {
                orbit_core::app::plugin::refuse_plugin_child_remote_callback(
                    env,
                    resolved.generation_root()?,
                    &args.name,
                    &task_id,
                )?;
            }
            deliver(cli, global_root, &holder, None, env)
        }
    }
}

/// `orbit notice …` routing: a host-qualified `--workspace` selector names
/// the owner the call belongs to, exactly as for a task tool, and a
/// workspace-less `list` on a host with registered hosts aggregates every
/// owner through the federated client. Anything else runs locally, as
/// before. (`--host` is a notice flag of its own — the machines a
/// maintenance notice concerns — so the selector is the owner address.)
fn notice_preflight(cli: &mut Cli, global_root: &Path, env: &Env) -> Result<Preflight, OrbitError> {
    if let Some(selector) = workspace_value(cli)? {
        if let Some(holder) = hosts::selector_remote_host(global_root, &selector)? {
            return deliver(cli, global_root, &holder, Some(selector), env);
        }
        if let Ok(qualified) = selector.parse::<MachineQualifiedSelector>() {
            // The selector names a host, and no remote holder answered for
            // it: it is this machine (rewrite to the local `ws_*` the
            // bootstrap resolves) or a host this machine does not know.
            if !is_local_machine_id(global_root, qualified.machine_id())? {
                return Err(OrbitError::UnknownSelector(selector));
            }
            cli.workspace = Some(qualified.workspace_id().to_string());
        }
        return Ok(Preflight::Local);
    }
    let Commands::Notice(notice) = &cli.command else {
        return Ok(Preflight::Local);
    };
    if notice.command.spec.verb != NoticeVerb::List || !workspace_less(cli, env)? {
        return Ok(Preflight::Local);
    }
    if orbit_mcp::federated::load_destinations(global_root)?.is_empty() {
        return Ok(Preflight::Local);
    }
    let input = Value::Object(notice.command.input.clone());
    deliver_notice_aggregate(
        global_root,
        notice.command.spec.tool_name,
        input,
        AggregateRender::Notice(NoticeVerb::List),
        env,
    )
}

/// `orbit attention` on a host with registered hosts: an explicit scope
/// (`--all`, `--host`, `--workspace`) or a call from outside any workspace
/// fans out through the federated client, whose aggregator reads every
/// in-scope host and applies the cursor and limit once. A bare call inside a
/// workspace, `--root`, or a host with no registered hosts stays local.
fn attention_preflight(
    cli: &Cli,
    attention: &AttentionCommand,
    global_root: &Path,
    env: &Env,
) -> Result<Preflight, OrbitError> {
    // A wait is always a local read bounded by its session grant.
    if attention.wait.is_some()
        || explicit_root(cli, env)
        || orbit_mcp::federated::load_destinations(global_root)?.is_empty()
    {
        return Ok(Preflight::Local);
    }
    let input = &attention.query.input;
    let scoped = input.get("all") == Some(&Value::Bool(true))
        || input.contains_key("host")
        || input.contains_key("workspace");
    if !scoped && !workspace_less(cli, env)? {
        return Ok(Preflight::Local);
    }
    // A caller holding no capability gets no federated read, and no selector
    // is a way around that: it is refused here as the local read refuses a
    // bare call. A shell waits only through a grant its session minted.
    let caller = CallerCapabilities::resolve(&CallerEnvelope::from_process_env(
        env,
        &ToolSessionContext::default(),
    ));
    if !caller.grants().contains(&McpCapability::Agent)
        && !caller.grants().contains(&McpCapability::Operator)
    {
        return Err(OrbitError::CapabilityDenied(
            "operation 'orbit.attention' requires the `agent or operator` capability; this \
             caller holds none. A shell reads attention only with `orbit attention wait` \
             and a grant its session minted"
                .into(),
        ));
    }
    if matches!(
        inspect_machine_identity(global_root)?,
        MachineIdentityState::Absent
    ) {
        return Err(OrbitError::InvalidInput(
            "this machine has no [machine] identity yet; run `orbit init` first".into(),
        ));
    }
    let client =
        mcp::federated_aggregate_client(global_root.to_path_buf(), caller_authority(env), env)?;
    let answer = orbit_mcp::McpHost::call_tool(
        &client,
        attention.query.spec.tool_name,
        Value::Object(input.clone()),
        ToolSessionContext::default(),
    );
    Ok(Preflight::Remote(
        answer.and_then(attention::envelope_output),
    ))
}

/// Whether this invocation names no workspace at all: no selector, no
/// explicit root, and no initialized workspace discoverable from the cwd.
fn workspace_less(cli: &Cli, env: &Env) -> Result<bool, OrbitError> {
    if workspace_value(cli)?.is_some() || explicit_root(cli, env) {
        return Ok(false);
    }
    let cwd = std::env::current_dir()?;
    Ok(
        orbit_cmd::registry_runtime::RegisteredRuntimeFactory::try_resolve_initialized_cwd_roots(
            env, &cwd,
        )?
        .is_none(),
    )
}

fn is_raise(decision: &DecisionCommand) -> bool {
    decision
        .operation()
        .is_some_and(|invocation| invocation.spec.verb == DecisionVerb::Raise)
}

fn is_cli_decision_raise(command: &Commands) -> bool {
    match command {
        Commands::Decision(decision) => is_raise(decision),
        Commands::Tool(tool) => match &tool.command {
            ToolSubcommand::Run(args) => {
                !args.dry_run
                    && args.parsed_input().is_ok_and(|input| {
                        orbit_mcp::federated::is_decision_raise_call(&args.name, &input)
                    })
            }
            _ => false,
        },
        _ => false,
    }
}

fn decision_raise_preflight(
    cli: &mut Cli,
    global_root: &Path,
    resolved: &Resolved,
    env: &Env,
    command_changed: &mut bool,
    forward_warning: &mut ForwardWarning,
) -> Result<Preflight, OrbitError> {
    if explicit_root(cli, env) {
        return Ok(Preflight::Local);
    }
    let (input_val, cli_host_flag, tool_name) = match &cli.command {
        Commands::Decision(decision) => match decision.operation() {
            Some(raise) => (Value::Object(raise.input.clone()), None, None),
            None => return Ok(Preflight::Local),
        },
        Commands::Tool(tool) => match &tool.command {
            ToolSubcommand::Run(args) => (
                args.parsed_input()?,
                args.host.as_deref(),
                Some(args.name.clone()),
            ),
            _ => return Ok(Preflight::Local),
        },
        _ => return Ok(Preflight::Local),
    };
    let requested_host = cli_host_flag
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .or_else(|| orbit_mcp::federated::decision_raise_requested_host(&input_val))
        .map(ToOwned::to_owned);
    let check_plugin_remote = |destination: &str| -> Result<(), OrbitError> {
        if let Some(ref tool_name) = tool_name {
            orbit_core::app::plugin::refuse_plugin_child_remote_callback(
                env,
                resolved.generation_root()?,
                tool_name,
                destination,
            )?;
        }
        Ok(())
    };

    if let Some(selector) = workspace_value(cli)? {
        if let Some(ref host) = requested_host {
            let route = hosts::resolve_host_workspace(env, global_root, host, &selector)?;
            raise_forward_warning(&route, forward_warning);
            match route {
                HostWorkspaceRoute::Local { workspace_id, .. } => {
                    set_workspace_value(cli, workspace_id)?;
                    *command_changed = true;
                    return Ok(Preflight::Local);
                }
                HostWorkspaceRoute::Remote {
                    selector, holder, ..
                } => {
                    check_plugin_remote(&selector)?;
                    return deliver(cli, global_root, &holder, Some(selector), env);
                }
            }
        }
        if let Some(holder) = hosts::selector_remote_host(global_root, &selector)? {
            check_plugin_remote(&selector)?;
            return deliver(cli, global_root, &holder, Some(selector), env);
        }
        if let Ok(qualified) = selector.parse::<MachineQualifiedSelector>() {
            if !is_local_machine_id(global_root, qualified.machine_id())? {
                return Err(OrbitError::UnknownSelector(selector));
            }
            set_workspace_value(cli, qualified.workspace_id().to_string())?;
            *command_changed = true;
        }
        return Ok(Preflight::Local);
    }

    let targets = orbit_mcp::federated::decision_raise_task_targets(&input_val);
    if !targets.is_empty() {
        let primary_route =
            hosts::decision_raise_route(global_root, &targets, requested_host.as_deref())?
                .ok_or_else(|| OrbitError::InvalidInput("missing task target".into()))?;
        match primary_route {
            TaskIdRoute::Remote(holder) => {
                check_plugin_remote(&targets[0])?;
                return deliver(cli, global_root, &holder, None, env);
            }
            TaskIdRoute::Local => {
                match orbit_cmd::task_owner::resolve_task_owner(global_root, &targets[0]) {
                    Ok(selected) => {
                        set_workspace_value(cli, selected.workspace.id)?;
                        *command_changed = true;
                        return Ok(Preflight::Local);
                    }
                    Err(error)
                        if matches!(error, OrbitError::NotFound { .. })
                            && !workspace_less(cli, env)? =>
                    {
                        return Ok(Preflight::Local);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }

    if let Some(ref host) = requested_host {
        let registry = orbit_registry::hosts::load_host_registry(global_root)?;
        match registry.resolve(host)? {
            orbit_registry::hosts::ResolvedHost::Entry(holder) => {
                check_plugin_remote(host)?;
                set_decision_raise_input_host(cli, host)?;
                return deliver(cli, global_root, holder, None, env);
            }
            orbit_registry::hosts::ResolvedHost::Local(_) => {
                let selected = hosts::resolve_decision_host_workspace(env, global_root)?;
                set_workspace_value(cli, selected.workspace.id)?;
                *command_changed = true;
                return Ok(Preflight::Local);
            }
        }
    }

    if !orbit_mcp::federated::decision_raise_has_proposed_acts(&input_val) {
        if !workspace_less(cli, env)? {
            return Ok(Preflight::Local);
        }
        return Err(OrbitError::InvalidInput(
            "`task_id` is required when raising a decision without `acts`".into(),
        ));
    }

    use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;

    if let Ok(cwd) = std::env::current_dir()
        && let Some(roots) = RegisteredRuntimeFactory::try_resolve_initialized_cwd_roots(env, &cwd)?
    {
        let local_root = roots.shared_root;
        let repo_path = local_root.parent().unwrap_or(&local_root).to_string_lossy();
        if let Ok(selected) =
            RegisteredRuntimeFactory::resolve_workspace_selector(env, global_root, &repo_path)
        {
            if hosts::checkout_owned_by_local_host(global_root, &selected)? {
                return Ok(Preflight::Local);
            }
        } else {
            return Ok(Preflight::Local);
        }
    }

    let selected = hosts::resolve_decision_host_workspace(env, global_root)?;
    set_workspace_value(cli, selected.workspace.id)?;
    *command_changed = true;
    Ok(Preflight::Local)
}

fn set_decision_raise_input_host(cli: &mut Cli, host: &str) -> Result<(), OrbitError> {
    if let Commands::Tool(tool) = &mut cli.command
        && let ToolSubcommand::Run(args) = &mut tool.command
    {
        let mut input = args.parsed_input()?;
        if let Some(object) = input.as_object_mut()
            && !object.contains_key("host")
        {
            object.insert("host".into(), Value::String(host.to_string()));
            args.replace_input(input);
        }
    }
    Ok(())
}

/// Deliver a workspace-less `orbit.notice.list` to the federated client,
/// whose mux fans out one aggregate read per owner and merges them. The
/// client composes this machine in-process beside the SSH remotes, so
/// the local owner is read like any other instead of degraded.
fn deliver_notice_aggregate(
    global_root: &Path,
    name: &str,
    input: Value,
    render: AggregateRender,
    env: &Env,
) -> Result<Preflight, OrbitError> {
    if matches!(
        inspect_machine_identity(global_root)?,
        MachineIdentityState::Absent
    ) {
        return Err(OrbitError::InvalidInput(
            "this machine has no [machine] identity yet; run `orbit init` first".into(),
        ));
    }
    let authority =
        caller_authority_for_declared_model(input_declared_model(&input).as_deref(), env);
    let client = mcp::federated_aggregate_client(global_root.to_path_buf(), authority, env)?;
    let answer = orbit_mcp::McpHost::call_tool(&client, name, input, ToolSessionContext::default());
    Ok(Preflight::Remote(answer.and_then(|value| match render {
        AggregateRender::Notice(verb) => Ok(notice::render_notice(verb, value).into()),
        AggregateRender::ToolRun(shape) => shape.render_tool_run_output(value),
    })))
}

/// A non-id call (`orbit tool run`, a plugin verb, or a workspace-routed task
/// verb) whose selector names a registered remote host goes there too, as the
/// raw token does.
fn deliver_by_selector(
    cli: &mut Cli,
    global_root: &Path,
    env: &Env,
    command_changed: &mut bool,
) -> Result<Preflight, OrbitError> {
    let workspace_routed_task = matches!(
        &cli.command,
        Commands::Task(task) if is_workspace_routed_task(&task.command)
    );
    if let Some(args) = tool_call(&cli.command) {
        // A workspace-less notice list aggregates every owner, as the CLI verb
        // does; inside a workspace it stays the local workspace's list.
        if args.name == "orbit.notice.list"
            && !args.dry_run
            && workspace_less(cli, env)?
            && !orbit_mcp::federated::load_destinations(global_root)?.is_empty()
        {
            let mut input = args.prepare_tool_run_input()?;
            carry_declared_model(
                args.agent.as_deref(),
                args.model.as_deref(),
                &mut input,
                env,
            );
            let shape = args.prepare_tool_run_shape(&mut input)?;
            return deliver_notice_aggregate(
                global_root,
                &args.name,
                input,
                AggregateRender::ToolRun(shape),
                env,
            );
        }
    } else if !workspace_routed_task {
        return Ok(Preflight::Local);
    }
    let Some(selector) = workspace_value(cli)? else {
        return Ok(Preflight::Local);
    };
    if let Some(holder) = hosts::selector_remote_host(global_root, &selector)? {
        return deliver(cli, global_root, &holder, Some(selector), env);
    }
    if workspace_routed_task && let Ok(qualified) = selector.parse::<MachineQualifiedSelector>() {
        if !is_local_machine_id(global_root, qualified.machine_id())? {
            return Err(OrbitError::UnknownSelector(selector));
        }
        set_workspace_value(cli, qualified.workspace_id().to_string())?;
        *command_changed = true;
    }
    Ok(Preflight::Local)
}

fn is_retry_handoff(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Task(task)
            if matches!(
                &task.command,
                TaskSubcommand::Operation(TaskInvocation::Registry(invocation))
                    if invocation.spec.verb == TaskVerb::RetryHandoff
            )
    )
}

fn retry_owner_workspace_value(command: &Commands) -> Option<String> {
    let Commands::Task(task) = command else {
        return None;
    };
    retry_owner_workspace(&task.command)
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
        .map(ToOwned::to_owned)
}

fn set_retry_owner_workspace(cli: &mut Cli, selector: String) {
    if let Commands::Task(task) = &mut cli.command
        && let TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) = &mut task.command
        && invocation.spec.verb == TaskVerb::RetryHandoff
    {
        invocation
            .input
            .insert("owner_workspace".into(), Value::String(selector));
    }
}

fn retry_owner_mismatch() -> OrbitError {
    OrbitError::CapabilityDenied("retry owner workspace must match the selected workspace".into())
}

fn is_local_machine_id(global_root: &Path, machine_id: &str) -> Result<bool, OrbitError> {
    Ok(matches!(
        inspect_machine_identity(global_root)?,
        MachineIdentityState::Present(identity) if identity.id == machine_id
    ))
}

fn confirm_remote_owner_alias(
    env: &Env,
    global_root: &Path,
    machine_id: &str,
    candidate: &str,
    expected_selector: &str,
    forward_warning: &mut ForwardWarning,
) -> Result<(), OrbitError> {
    if Path::new(candidate).is_absolute() {
        return Err(retry_owner_mismatch());
    }
    match hosts::resolve_host_workspace(env, global_root, machine_id, candidate) {
        Ok(HostWorkspaceRoute::Remote {
            selector,
            forward_warning: warning,
            ..
        }) if selector == expected_selector => {
            if let Some(warning) = warning {
                forward_warning.raise(&warning);
            }
            Ok(())
        }
        Ok(_) | Err(OrbitError::StaleRoute(_) | OrbitError::UnknownSelector(_)) => {
            Err(retry_owner_mismatch())
        }
        Err(error) => Err(error),
    }
}

/// `orbit task retry-handoff` routing: `--owner-workspace` names the explicit
/// owner, optionally paired with `--host` or a matching global `--workspace`.
/// Remote owners route through the shared federated delivery path; local
/// selections rewrite host-qualified selectors to local `ws_*` IDs so local
/// bootstrap and explicit owner confirmation keep their existing checks.
fn retry_handoff_preflight(
    cli: &mut Cli,
    host: Option<String>,
    global_root: &Path,
    env: &Env,
    command_changed: &mut bool,
    forward_warning: &mut ForwardWarning,
) -> Result<Preflight, OrbitError> {
    let owner = retry_owner_workspace_value(&cli.command)
        .ok_or_else(|| OrbitError::InvalidInput("--owner-workspace must not be empty".into()))?;
    let selected = workspace_value(cli)?;

    if let Some(host) = host {
        let route = hosts::resolve_host_workspace(env, global_root, &host, &owner)?;
        raise_forward_warning(&route, forward_warning);
        return match route {
            HostWorkspaceRoute::Local { workspace_id, .. } => {
                if let Some(selected) = selected
                    && let Ok(qualified) = selected.parse::<MachineQualifiedSelector>()
                {
                    if !is_local_machine_id(global_root, qualified.machine_id())?
                        || qualified.workspace_id() != workspace_id
                    {
                        return Err(retry_owner_mismatch());
                    }
                    cli.workspace = Some(qualified.workspace_id().to_string());
                }
                set_retry_owner_workspace(cli, workspace_id);
                *command_changed = true;
                Ok(Preflight::Local)
            }
            HostWorkspaceRoute::Remote {
                selector, holder, ..
            } => {
                if let Some(selected) = selected
                    && selected != selector
                    && selected != owner
                {
                    if selected.parse::<MachineQualifiedSelector>().is_ok() {
                        return Err(retry_owner_mismatch());
                    }
                    confirm_remote_owner_alias(
                        env,
                        global_root,
                        &holder.machine_id,
                        &selected,
                        &selector,
                        forward_warning,
                    )?;
                }
                deliver(cli, global_root, &holder, Some(selector), env)
            }
        };
    }

    if let Ok(owner_qualified) = owner.parse::<MachineQualifiedSelector>() {
        if let Some(holder) = hosts::selector_remote_host(global_root, &owner)? {
            if let Some(selected) = selected
                && selected != owner
                && selected != owner_qualified.workspace_id()
            {
                if selected.parse::<MachineQualifiedSelector>().is_ok() {
                    return Err(retry_owner_mismatch());
                }
                confirm_remote_owner_alias(
                    env,
                    global_root,
                    &holder.machine_id,
                    &selected,
                    &owner,
                    forward_warning,
                )?;
            }
            return deliver(cli, global_root, &holder, Some(owner), env);
        }
        if !is_local_machine_id(global_root, owner_qualified.machine_id())? {
            return Err(OrbitError::UnknownSelector(owner));
        }
        if let Some(selected) = selected
            && let Ok(selected_qualified) = selected.parse::<MachineQualifiedSelector>()
        {
            if selected_qualified.machine_id() != owner_qualified.machine_id() {
                return Err(retry_owner_mismatch());
            }
            cli.workspace = Some(selected_qualified.workspace_id().to_string());
        }
        set_retry_owner_workspace(cli, owner_qualified.workspace_id().to_string());
        *command_changed = true;
        return Ok(Preflight::Local);
    }

    let Some(selected) = selected else {
        return Ok(Preflight::Local);
    };
    let Ok(selected_qualified) = selected.parse::<MachineQualifiedSelector>() else {
        return Ok(Preflight::Local);
    };
    if let Some(holder) = hosts::selector_remote_host(global_root, &selected)? {
        if owner != selected_qualified.workspace_id() {
            confirm_remote_owner_alias(
                env,
                global_root,
                &holder.machine_id,
                &owner,
                &selected,
                forward_warning,
            )?;
        }
        return deliver(cli, global_root, &holder, Some(selected), env);
    }
    if !is_local_machine_id(global_root, selected_qualified.machine_id())? {
        return Err(OrbitError::UnknownSelector(selected));
    }
    cli.workspace = Some(selected_qualified.workspace_id().to_string());
    *command_changed = true;
    Ok(Preflight::Local)
}

/// Whether this command needs host preflight, so commands without routing
/// or a qualified task selector pay no host-file read.
fn may_route(cli: &Cli) -> bool {
    match &cli.command {
        Commands::Task(task) => {
            routed_command_id(&task.command).is_some()
                || cli.workspace.as_deref().is_some_and(|selector| {
                    selector.trim().parse::<MachineQualifiedSelector>().is_ok()
                })
                || retry_owner_workspace_value(&cli.command)
                    .is_some_and(|selector| selector.parse::<MachineQualifiedSelector>().is_ok())
        }
        Commands::Tool(_) | Commands::PluginGroup(_) => tool_call(&cli.command).is_some(),
        Commands::Decision(decision) => is_raise(decision),
        Commands::Notice(_) | Commands::Attention(_) => true,
        Commands::Run(run) => {
            matches!(&run.command, RunSubcommand::Auto(auto) if auto.pull.is_some())
        }
        _ => false,
    }
}

fn requested_host(command: &Commands) -> Option<String> {
    let host = match command {
        Commands::Task(task) => match &task.command {
            // A registry-derived verb takes `--host` as a CLI-only parameter.
            TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) => {
                invocation.input.get("host").and_then(Value::as_str)
            }
            _ => None,
        },
        Commands::Tool(tool) => match &tool.command {
            ToolSubcommand::Run(args) => args.host.as_deref(),
            _ => None,
        },
        Commands::Decision(decision) => decision
            .operation()
            .filter(|invocation| invocation.spec.verb == DecisionVerb::Raise)
            .and_then(|raise| raise.input.get("host"))
            .and_then(Value::as_str),
        Commands::Run(run) => match &run.command {
            RunSubcommand::Auto(auto) => auto.host.as_deref(),
            _ => None,
        },
        _ => None,
    };
    host.map(str::trim)
        .filter(|host| !host.is_empty())
        .map(ToOwned::to_owned)
}

fn explicit_root(cli: &Cli, env: &Env) -> bool {
    cli.root.is_some()
        || env
            .orbit_root()
            .and_then(OsStr::to_str)
            .is_some_and(|value| !value.trim().is_empty())
}

/// The id an id-routed `orbit task` subcommand addresses.
fn routed_command_id(command: &TaskSubcommand) -> Option<&str> {
    match command {
        // A registry-derived verb routes by id when its tool does.
        TaskSubcommand::Operation(TaskInvocation::Registry(invocation))
            if matches!(
                invocation.spec.verb,
                TaskVerb::Update | TaskVerb::ArtifactPut
            ) || is_id_routed_tool(invocation.spec.tool_name) =>
        {
            invocation.target_id()
        }
        _ => None,
    }
}

/// The task id this command addresses, when it is an id-routed call.
fn routed_task_id(command: &Commands) -> Result<Option<String>, OrbitError> {
    Ok(match command {
        Commands::Task(task) => routed_command_id(&task.command).map(ToOwned::to_owned),
        Commands::Tool(tool) => match &tool.command {
            // A family names its operation in the input.
            ToolSubcommand::Run(args)
                if is_id_routed_tool(&args.name) || tool_family(&args.name).is_some() =>
            {
                let input = args.parsed_input()?;
                let operation = tool_operation_name(&args.name, &input);
                if (tool_family(&args.name).is_none() || operation != args.name)
                    && is_id_routed_tool(operation)
                {
                    if input.get("id").is_some()
                        && input
                            .get(orbit_common::governance::task::TASK_ID_WIRE_ALIAS)
                            .is_some()
                    {
                        return Err(orbit_common::governance::task::task_id_alias_conflict_error());
                    }
                    orbit_common::governance::task::task_id_alias_str(&input).map(ToOwned::to_owned)
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    })
}

/// The tool call this command dispatches: `orbit tool run`, or a plugin verb
/// with usable input. A plugin verb that only explains itself, or cannot use
/// its input, reports that locally.
pub(super) fn tool_call(command: &Commands) -> Option<&tool::ToolRunArgs> {
    match command {
        Commands::Tool(tool) => match &tool.command {
            ToolSubcommand::Run(args) => Some(args),
            _ => None,
        },
        Commands::PluginGroup(invocation) => (!invocation.explain
            && invocation.input_error.is_none()
            && invocation.tool_run.parsed_input().is_ok())
        .then_some(&invocation.tool_run),
        _ => None,
    }
}

/// The workspace value the call names: a tool call input's own `workspace`
/// first, else the global `--workspace`.
fn workspace_value(cli: &Cli) -> Result<Option<String>, OrbitError> {
    if let Some(args) = tool_call(&cli.command)
        && let Some(selector) = args
            .parsed_input()?
            .get("workspace")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|selector| !selector.is_empty())
    {
        return Ok(Some(selector.to_string()));
    }
    Ok(cli
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
        .map(ToOwned::to_owned))
}

/// Report a `--host` retired-name forward, as a local `--workspace` binding
/// does.
fn raise_forward_warning(route: &HostWorkspaceRoute, forward_warning: &mut ForwardWarning) {
    if let Some(warning) = route.forward_warning() {
        forward_warning.raise(warning);
    }
}

fn set_workspace_value(cli: &mut Cli, selector: String) -> Result<(), OrbitError> {
    if let Commands::Tool(tool) = &mut cli.command
        && let ToolSubcommand::Run(args) = &mut tool.command
    {
        let mut input = args.parsed_input()?;
        if input.get("workspace").is_some() || cli.workspace.is_none() {
            let object = input.as_object_mut().ok_or_else(|| {
                OrbitError::InvalidInput("tool input must be a JSON object".into())
            })?;
            object.insert("workspace".into(), Value::String(selector));
            args.replace_input(input);
            return Ok(());
        }
    }
    cli.workspace = Some(selector);
    Ok(())
}
