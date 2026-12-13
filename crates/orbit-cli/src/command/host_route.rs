//! Host routing before any runtime opens [ORB-14449].
//!
//! A call that addresses one task by id, made without a selector, goes to the
//! host the id's prefix names. `--host` names the host for `--workspace` and
//! `--pull` and becomes the selector that host lists. A call that lands on
//! another host is delivered over the federated client route and rendered
//! here; nothing local opens for it. Routing and resolution live in
//! `orbit_cmd::hosts`; this module only maps commands to tool calls and
//! renders the answer.

use orbit_cmd::hosts::{self, HostWorkspaceRoute, TaskIdRoute};
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::notice::NoticeVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_core::app::task::TaskArtifactRead;
use orbit_mcp::McpSessionAuthority;
use orbit_mcp::federated::{MachineQualifiedSelector, is_id_routed_tool};
use orbit_registry::hosts::HostEntry;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::tool::{McpCapability, ToolSessionContext, tool_family, tool_operation_name};
use serde_json::{Map, Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::run::RunSubcommand;
use super::task::TaskInvocation;
use super::task::TaskSubcommand;
use super::tool::{self, ToolSubcommand};
use super::{Block, Cli, CommandOut, Commands, Payload};
use crate::entry::resolved::Resolved;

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

/// One tool call a command reduces to, and how its answer renders.
struct RoutedCall {
    name: String,
    input: Value,
    render: Render,
}

enum Render {
    TaskShow { fields: Vec<String> },
    TaskWrite { verb: &'static str },
    ArtifactGet { out: Option<PathBuf> },
    Notice { verb: NoticeVerb },
    DecisionRaise,
    ReviewReset,
    Requeue,
    Reconcile,
    Pilot,
    ToolRun(tool::ToolRunShape),
}

/// Route `cli` before bootstrap: resolve `--host`, then deliver a call that
/// belongs to another host there.
pub(crate) fn preflight(
    cli: &mut Cli,
    env: &Env,
    resolved: &Resolved,
    command_changed: &mut bool,
) -> Result<Preflight, OrbitError> {
    let host = requested_host(&cli.command);
    if host.is_none() && !may_route(cli) {
        return Ok(Preflight::Local);
    }
    let global_root = resolved.global_root()?;
    // Plugin callbacks cannot use the host's SSH credentials. Refuse before
    // discovery as well as delivery, using the same root that authenticates
    // local callback sessions. Resolving --host can itself attempt SSH.
    if let Commands::Tool(tool) = &cli.command
        && let ToolSubcommand::Run(args) = &tool.command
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
    if let Commands::Tool(tool) = &cli.command
        && let ToolSubcommand::Run(args) = &tool.command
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
        && let Some(selector) = workspace_value(cli)?
        && let Ok(qualified) = selector.parse::<MachineQualifiedSelector>()
        && !matches!(
            inspect_machine_identity(global_root)?,
            MachineIdentityState::Present(identity) if identity.id == qualified.machine_id()
        )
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
        return decision_raise_preflight(cli, global_root, resolved, env, command_changed);
    }
    if let Some(host) = host {
        let value = workspace_value(cli)?.ok_or_else(|| {
            OrbitError::InvalidInput(
                "--host names the host for --workspace; pass --workspace <name or ws_*> as that \
                 host lists it"
                    .into(),
            )
        })?;
        let resolved = match hosts::resolve_host_workspace(env, global_root, &host, &value)? {
            HostWorkspaceRoute::Local { workspace_id } => workspace_id,
            HostWorkspaceRoute::Remote { selector, .. } => selector,
        };
        set_workspace_value(cli, resolved)?;
        *command_changed = true;
    }
    let Some(task_id) = routed_task_id(&cli.command)? else {
        return deliver_by_selector(cli, global_root, env);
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
            let local = matches!(
                inspect_machine_identity(global_root)?,
                MachineIdentityState::Present(identity) if identity.id == qualified.machine_id()
            );
            if !local {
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
    attention: &super::attention::AttentionCommand,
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
    let client = super::mcp::federated_aggregate_client(
        global_root.to_path_buf(),
        caller_authority(env),
        env,
    )?;
    let answer = orbit_mcp::McpHost::call_tool(
        &client,
        attention.query.spec.tool_name,
        Value::Object(input.clone()),
        ToolSessionContext::default(),
    );
    Ok(Preflight::Remote(
        answer.and_then(crate::output::attention::envelope_output),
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

fn is_cli_decision_raise(command: &Commands) -> bool {
    match command {
        Commands::Decision(decision) => decision.command.spec.verb == DecisionVerb::Raise,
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
) -> Result<Preflight, OrbitError> {
    if explicit_root(cli, env) {
        return Ok(Preflight::Local);
    }
    let (input_val, cli_host_flag, tool_name) = match &cli.command {
        Commands::Decision(decision) => (Value::Object(decision.command.input.clone()), None, None),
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
            match hosts::resolve_host_workspace(env, global_root, host, &selector)? {
                HostWorkspaceRoute::Local { workspace_id } => {
                    set_workspace_value(cli, workspace_id)?;
                    *command_changed = true;
                    return Ok(Preflight::Local);
                }
                HostWorkspaceRoute::Remote { selector, holder } => {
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
            let local = matches!(
                inspect_machine_identity(global_root)?,
                MachineIdentityState::Present(identity) if identity.id == qualified.machine_id()
            );
            if !local {
                return Err(OrbitError::UnknownSelector(selector));
            }
            set_workspace_value(cli, qualified.workspace_id().to_string())?;
            *command_changed = true;
        }
        return Ok(Preflight::Local);
    }

    let targets = orbit_mcp::federated::decision_raise_task_targets(&input_val);
    if !targets.is_empty() {
        let primary_route = match hosts::route_task_id(global_root, &targets[0]) {
            Ok(route) => route,
            Err(error)
                if error.host_registry_code()
                    == Some(orbit_common::HostRegistryCode::UnknownTaskPrefix) =>
            {
                TaskIdRoute::Local
            }
            Err(error) => return Err(error),
        };
        match primary_route {
            TaskIdRoute::Remote(holder) => {
                for other in &targets[1..] {
                    match hosts::route_task_id(global_root, other)? {
                        TaskIdRoute::Remote(other_holder)
                            if other_holder.machine_id == holder.machine_id => {}
                        _ => {
                            return Err(OrbitError::InvalidInput(format!(
                                "an act request runs on one host, and its tasks do not all live \
                                 on '{}'",
                                holder.name
                            )));
                        }
                    }
                }
                if let Some(ref host) = requested_host {
                    let registry = orbit_registry::hosts::load_host_registry(global_root)?;
                    match registry.resolve(host)? {
                        orbit_registry::hosts::ResolvedHost::Entry(entry)
                            if entry.machine_id == holder.machine_id => {}
                        _ => {
                            return Err(OrbitError::InvalidInput(format!(
                                "task {} is held by host '{}', not '{host}'",
                                targets[0], holder.name
                            )));
                        }
                    }
                }
                check_plugin_remote(&targets[0])?;
                return deliver(cli, global_root, &holder, None, env);
            }
            TaskIdRoute::Local => {
                if let Some(ref host) = requested_host {
                    let registry = orbit_registry::hosts::load_host_registry(global_root)?;
                    if let orbit_registry::hosts::ResolvedHost::Entry(other) =
                        registry.resolve(host)?
                    {
                        return Err(OrbitError::InvalidInput(format!(
                            "task {} is held by this machine, not host '{}'",
                            targets[0], other.name
                        )));
                    }
                }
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
                let selected = hosts::resolve_acts_host_workspace(env, global_root)?;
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

    let selected = hosts::resolve_acts_host_workspace(env, global_root)?;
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
    let client = super::mcp::federated_aggregate_client(global_root.to_path_buf(), authority, env)?;
    let answer = orbit_mcp::McpHost::call_tool(&client, name, input, ToolSessionContext::default());
    Ok(Preflight::Remote(answer.and_then(|value| match render {
        AggregateRender::Notice(verb) => {
            Ok(crate::output::notice::render_notice(verb, value).into())
        }
        AggregateRender::ToolRun(shape) => shape.render_tool_run_output(value),
    })))
}

/// A non-id call (`orbit tool run` of any tool) whose selector names a
/// registered remote host goes there too, as the raw token does.
fn deliver_by_selector(cli: &Cli, global_root: &Path, env: &Env) -> Result<Preflight, OrbitError> {
    let Commands::Tool(tool) = &cli.command else {
        return Ok(Preflight::Local);
    };
    let ToolSubcommand::Run(args) = &tool.command else {
        return Ok(Preflight::Local);
    };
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
    let Some(selector) = workspace_value(cli)? else {
        return Ok(Preflight::Local);
    };
    let Some(holder) = hosts::selector_remote_host(global_root, &selector)? else {
        return Ok(Preflight::Local);
    };
    deliver(cli, global_root, &holder, Some(selector), env)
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
        }
        Commands::Tool(tool) => matches!(tool.command, ToolSubcommand::Run(_)),
        Commands::Decision(decision) => decision.command.spec.verb == DecisionVerb::Raise,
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
        Commands::Decision(decision) if decision.command.spec.verb == DecisionVerb::Raise => {
            decision.command.input.get("host").and_then(Value::as_str)
        }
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

/// The workspace value the call names: a `tool run` input's own `workspace`
/// first, else the global `--workspace`.
fn workspace_value(cli: &Cli) -> Result<Option<String>, OrbitError> {
    if let Commands::Tool(tool) = &cli.command
        && let ToolSubcommand::Run(args) = &tool.command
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

/// The authority a routed call asks for: an operator only when this process
/// resolves as one and declares no agent. An agent never propagates
/// `--operator`; the destination's own rules decide the rest.
pub(crate) fn caller_authority(env: &Env) -> McpSessionAuthority {
    let envelope = CallerEnvelope::from_process_env(env, &ToolSessionContext::default());
    let caller = CallerCapabilities::resolve(&envelope);
    if caller.grants().contains(&McpCapability::Operator) && !envelope.agent_declared {
        McpSessionAuthority::Operator
    } else {
        McpSessionAuthority::Agent
    }
}

/// A non-empty identity value, trimmed.
fn trimmed_identity(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// The `model` a tool input already declares, if any.
fn input_declared_model(input: &Value) -> Option<String> {
    trimmed_identity(input.get("model").and_then(Value::as_str))
}

/// The model a routed `orbit tool run` declares, in the local path's order:
/// the tool input's own `model` first, then `--model`, then the deprecated
/// `--agent`, then `ORBIT_AGENT_MODEL`, then `ORBIT_AGENT_NAME`. Only one
/// value is ever forwarded, so an input `model` is never duplicated by a
/// conflicting flag value.
fn declared_tool_run_model(
    agent: Option<&str>,
    model: Option<&str>,
    input: &Value,
    env: &Env,
) -> Option<String> {
    input_declared_model(input)
        .or_else(|| trimmed_identity(model))
        .or_else(|| trimmed_identity(agent))
        .or_else(|| trimmed_identity(env.orbit_agent_model().and_then(OsStr::to_str)))
        .or_else(|| trimmed_identity(env.orbit_agent_name().and_then(OsStr::to_str)))
}

/// Carry a routed `orbit tool run`'s declared model in its forwarded input,
/// as the tool boundary's one identity key. An input that already declares
/// a model is forwarded unchanged.
fn carry_declared_model(agent: Option<&str>, model: Option<&str>, input: &mut Value, env: &Env) {
    if input_declared_model(input).is_some() {
        return;
    }
    let Some(declared) = declared_tool_run_model(agent, model, input, env) else {
        return;
    };
    if let Some(object) = input.as_object_mut() {
        object.insert("model".into(), Value::String(declared));
    }
}

/// The authority for a routed call whose forwarded input declares a model:
/// never Operator, exactly as a local agent call is attributed. A call
/// that declares none keeps the caller's own authority.
fn caller_authority_for_declared_model(declared: Option<&str>, env: &Env) -> McpSessionAuthority {
    if trimmed_identity(declared).is_some() {
        McpSessionAuthority::Agent
    } else {
        caller_authority(env)
    }
}

fn routed_call(cli: &Cli, holder: &HostEntry, env: &Env) -> Result<RoutedCall, OrbitError> {
    match &cli.command {
        Commands::Notice(notice) => {
            let invocation = &notice.command;
            let mut input = invocation.input.clone();
            if invocation.spec.verb == NoticeVerb::Post {
                super::notice::post_cli_input(&mut input)?;
            }
            Ok(RoutedCall {
                name: invocation.spec.tool_name.into(),
                input: Value::Object(input),
                render: Render::Notice {
                    verb: invocation.spec.verb,
                },
            })
        }
        Commands::Decision(decision) if decision.command.spec.verb == DecisionVerb::Raise => {
            let mut input = Value::Object(decision.command.input.clone());
            let model = input
                .get("model")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            carry_declared_model(None, model.as_deref(), &mut input, env);
            Ok(RoutedCall {
                name: decision.command.spec.tool_name.into(),
                input,
                render: Render::DecisionRaise,
            })
        }
        Commands::Task(task) => task_call(&task.command, holder, env),
        Commands::Tool(tool) => match &tool.command {
            ToolSubcommand::Run(args) => {
                if args.dry_run {
                    return Err(OrbitError::InvalidInput(format!(
                        "--dry-run checks this host's tool admission; run it on '{}': `ssh {} \
                         orbit tool run {} --dry-run …`",
                        holder.name, holder.ssh, args.name
                    )));
                }
                let mut input = args.prepare_tool_run_input()?;
                carry_declared_model(
                    args.agent.as_deref(),
                    args.model.as_deref(),
                    &mut input,
                    env,
                );
                let shape = args.prepare_tool_run_shape(&mut input)?;
                Ok(RoutedCall {
                    name: args.name.clone(),
                    input,
                    render: Render::ToolRun(shape),
                })
            }
            _ => Err(not_routable()),
        },
        _ => Err(not_routable()),
    }
}

fn task_call(
    command: &TaskSubcommand,
    holder: &HostEntry,
    env: &Env,
) -> Result<RoutedCall, OrbitError> {
    Ok(match command {
        TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) => {
            match invocation.spec.verb {
                TaskVerb::Show => {
                    let id = invocation.target_id().unwrap_or_default();
                    let fields = invocation
                        .input
                        .get("fields")
                        .and_then(Value::as_array)
                        .map(|fields| {
                            fields
                                .iter()
                                .filter_map(Value::as_str)
                                .map(ToOwned::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let mut input = json!({ "id": id });
                    if !fields.is_empty() {
                        input["fields"] = json!(fields);
                    }
                    RoutedCall {
                        name: invocation.spec.tool_name.into(),
                        input,
                        render: Render::TaskShow { fields },
                    }
                }
                TaskVerb::Update => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: super::task::operation::remote_update_input(
                        &invocation.input,
                        &holder.ssh,
                        env,
                    )?,
                    render: Render::TaskWrite { verb: "Updated" },
                },
                TaskVerb::ArtifactPut => {
                    let mut input = invocation.input.clone();
                    input.shift_remove("host");
                    let model = input
                        .get("model")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    if let (_, Some(model)) = super::task::mutation_identity(model, env) {
                        input.insert("model".into(), json!(model));
                    }
                    let cwd = std::env::current_dir()?;
                    RoutedCall {
                        name: invocation.spec.tool_name.into(),
                        input: orbit_cmd::prepare_remote_task_artifact_put(
                            Value::Object(input),
                            Some(&cwd),
                            Some(&cwd),
                            None,
                        )?,
                        render: Render::TaskWrite {
                            verb: "Stored an artifact on",
                        },
                    }
                }
                TaskVerb::ArtifactGet => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: json!({ "id": invocation.input.get("id"), "path": invocation.input.get("path") }),
                    render: Render::ArtifactGet {
                        out: invocation
                            .input
                            .get("out")
                            .and_then(Value::as_str)
                            .map(PathBuf::from),
                    },
                },
                TaskVerb::ReviewReset => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: without_host(&invocation.input),
                    render: Render::ReviewReset,
                },
                TaskVerb::ReconcileReview => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: without_host(&invocation.input),
                    render: Render::Reconcile,
                },
                TaskVerb::Repilot => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: without_host(&invocation.input),
                    render: Render::Pilot,
                },
                TaskVerb::Requeue => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: without_host(&invocation.input),
                    render: Render::Requeue,
                },
                TaskVerb::RetryHandoff
                | TaskVerb::ResumeDelivery
                | TaskVerb::RecoverClaim
                | TaskVerb::RevokeHandoff
                | TaskVerb::LocksList
                | TaskVerb::LocksReserve
                | TaskVerb::LocksRelease
                | TaskVerb::Add
                | TaskVerb::List
                | TaskVerb::Eligible
                | TaskVerb::Lint
                | TaskVerb::BlockTriage
                | TaskVerb::Reject
                | TaskVerb::Delete => {
                    return Err(not_routable());
                }
            }
        }
        _ => return Err(not_routable()),
    })
}

/// A verb's tool input without the CLI-only `--host` it was routed by.
fn without_host(input: &Map<String, Value>) -> Value {
    let mut input = input.clone();
    input.shift_remove("host");
    Value::Object(input)
}

fn not_routable() -> OrbitError {
    OrbitError::InvalidInput("this command has no tool call to deliver to another host".into())
}

fn deliver(
    cli: &Cli,
    global_root: &Path,
    holder: &HostEntry,
    selector: Option<String>,
    env: &Env,
) -> Result<Preflight, OrbitError> {
    let call = routed_call(cli, holder, env)?;
    let caller = match inspect_machine_identity(global_root)? {
        MachineIdentityState::Present(identity) => identity.id,
        MachineIdentityState::Absent => {
            return Err(OrbitError::InvalidInput(
                "this machine has no [machine] identity yet; run `orbit init` first".into(),
            ));
        }
    };
    let authority =
        caller_authority_for_declared_model(input_declared_model(&call.input).as_deref(), env);
    let client = hosts::routed_client(env, global_root, &caller, authority)?;
    let mut input = call.input;
    if let Some(selector) = selector
        && let Some(object) = input.as_object_mut()
    {
        object.insert("workspace".into(), Value::String(selector));
    }
    let mut session = ToolSessionContext {
        write_surface: Some(orbit_types::task::TaskWriteSurface::Cli),
        write_caller: Some(caller),
        ..ToolSessionContext::default()
    };
    orbit_core::app::tool::stamp_native_record_session(env, &mut session);
    let answer = orbit_mcp::McpHost::call_tool(&client, &call.name, input, session);
    Ok(Preflight::Remote(
        answer.and_then(|value| render(call.render, value, holder)),
    ))
}

fn host_json(holder: &HostEntry) -> Value {
    json!({ "name": holder.name, "machine_id": holder.machine_id })
}

/// Name the answering host on an object answer.
fn with_host(mut value: Value, holder: &HostEntry) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("host".into(), host_json(holder));
    }
    value
}

fn render(render: Render, value: Value, holder: &HostEntry) -> CommandOut {
    match render {
        Render::Notice { verb } => Ok(crate::output::notice::render_notice(verb, value).into()),
        Render::DecisionRaise => super::decision::render_routed_raise(with_host(value, holder)),
        Render::TaskShow { fields } => {
            // The CLI's single-field JSON is the bare value. A current host
            // keys a `fields` projection by field name, so unwrap that key;
            // an older host's bare answer reaches here as MCP
            // structuredContent's `items`/`value` envelope, so undo that too.
            let value = if matches!(fields.as_slice(), [field] if field != "terminal")
                && value.as_object().is_some_and(|object| object.len() == 1)
            {
                value
                    .get("items")
                    .filter(|value| value.is_array())
                    .or_else(|| {
                        value
                            .get("value")
                            .filter(|value| !value.is_object() && !value.is_array())
                    })
                    .or_else(|| fields.first().and_then(|field| value.get(field)))
                    .cloned()
                    .unwrap_or(value)
            } else {
                value
            };
            let text = match fields.as_slice() {
                [] => task_summary(&value, holder),
                // Human field lines need keys even when the JSON value is an
                // object itself; terminal already has its documented key.
                [field] if field != "terminal" => {
                    field_lines(&json!({ field.as_str(): &value }), &fields)
                }
                _ => field_lines(&value, &fields),
            };
            let doc = if fields.is_empty() {
                with_host(value, holder)
            } else {
                value
            };
            // Prose, like the local `task show`: a terminal word-wraps it.
            Ok(Payload::blocks(doc, vec![Block::prose(text)]).into())
        }
        Render::TaskWrite { verb } => {
            let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
            let text = format!("{verb} task '{id}' on host '{}'", holder.name);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::ArtifactGet { out } => artifact_output(value, out, holder),
        Render::ReviewReset => Ok(Payload::detail(
            with_host(value, holder),
            super::task::review_reset::REVIEW_RESET_TEXT,
        )
        .into()),
        Render::Requeue => {
            let text = super::task::operation::requeue_text(&value);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::Pilot => Ok(Payload::document(with_host(value, holder)).into()),
        Render::Reconcile => {
            let text = super::task::reconcile_review::reconciliation_text(&value);
            Ok(Payload::detail(with_host(value, holder), text).into())
        }
        Render::ToolRun(shape) => shape.render_tool_run_output(value),
    }
}

/// The human view of a routed `task show`: the task's own fields and where
/// they were read, without the local-only sidecars a remote answer lacks.
/// `Next:` and `Final Recovery:` use the same words as the local show.
fn task_summary(task: &Value, holder: &HostEntry) -> String {
    let text = |key: &str| task.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut lines = vec![format!("ID: {}", text("id"))];
    if !text("url").is_empty() {
        lines.push(format!("URL: {}", text("url")));
    }
    lines.push(format!("Host: {} ({})", holder.name, holder.machine_id));
    if let Some(workspace) = task.get("workspace").and_then(Value::as_object) {
        let field = |key: &str| {
            workspace
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        lines.push(format!("Workspace: {} ({})", field("name"), field("id")));
    }
    for (label, key) in [
        ("Title", "title"),
        ("Status", "status"),
        ("Priority", "priority"),
        ("Complexity", "complexity"),
        ("Type", "type"),
        ("Description", "description"),
    ] {
        if !text(key).is_empty() {
            lines.push(format!("{label}: {}", text(key)));
        }
    }
    let list = |key: &str| {
        task.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let criteria = list("acceptance_criteria");
    if !criteria.is_empty() {
        lines.push("Acceptance Criteria:".into());
        lines.extend(criteria.iter().map(|criterion| format!("  - {criterion}")));
    }
    let tags = list("tags");
    if !tags.is_empty() {
        lines.push(format!("Tags: {}", tags.join(", ")));
    }
    if let Some(next) = task.get("next_step") {
        lines.push(format!("Next: {}", super::task::next_step_text(next)));
    }
    if let Some(record) = task.get("final_recovery") {
        lines.push(format!(
            "Final Recovery: {}",
            super::task::final_recovery_text(record)
        ));
    }
    if let Some(hold) = task.get("completion_hold") {
        lines.push(format!(
            "Completion Hold: {}",
            super::task::completion_hold_text(hold)
        ));
    }
    if let Some(owed) = task.get("owed_criteria") {
        lines.push("Owed After Deploy:".into());
        lines.extend(
            super::task::owed_criteria_lines(owed)
                .into_iter()
                .map(|line| format!("  {line}")),
        );
    }
    lines.join("\n")
}

fn field_lines(value: &Value, fields: &[String]) -> String {
    let object = value.as_object().cloned().unwrap_or_else(Map::new);
    fields
        .iter()
        .map(|field| match object.get(field) {
            Some(Value::String(text)) => format!("{field}: {text}"),
            Some(other) => format!("{field}: {other}"),
            None => format!("{field}:"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A routed `task artifact get`. `--out` writes the answer's bytes exactly as
/// a local export does; without it only text prints, and any other payload is
/// read on the host that holds it.
fn artifact_output(value: Value, out: Option<PathBuf>, holder: &HostEntry) -> CommandOut {
    let read = TaskArtifactRead::from_answer(&value);
    let written_to = out.as_ref().map(|out| out.display().to_string());
    let mut doc = read.json(written_to.as_deref());
    doc["host"] = host_json(holder);
    let TaskArtifactRead { id, path, size, .. } = &read;
    if let Some(out) = out {
        read.export_to(&out)?;
        let text = format!(
            "Wrote {size} bytes of '{path}' from host '{}' to {}",
            holder.name,
            out.display()
        );
        return Ok(Payload::detail(doc, text).into());
    }
    let Some(content) = read.printable_text() else {
        return Err(OrbitError::InvalidInput(format!(
            "artifact '{path}' on task '{id}' is not text; read it on host '{}': `ssh {} orbit \
             task artifact get {id} {path} --out <FILE>`",
            holder.name, holder.ssh
        )));
    };
    Ok(Payload::detail(doc, content.to_string()).into())
}
