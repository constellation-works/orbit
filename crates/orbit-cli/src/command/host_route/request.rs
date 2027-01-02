use orbit_cmd::hosts::{self};
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::notice::NoticeVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_core::app::task::complete_task_show;
use orbit_mcp::McpSessionAuthority;
use orbit_registry::hosts::HostEntry;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::tool::{McpCapability, McpIdRouteDeclaration, McpToolScope, ToolSessionContext};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

use super::preflight::{Preflight, tool_call};
use super::render::{Render, render};
use crate::command::task::operation::{
    declared_write_model, prepare_artifact_put_input, remote_update_input, trimmed_identity,
};
use crate::command::task::{TaskInvocation, TaskSubcommand};
use crate::command::{Cli, Commands, notice};

/// One tool call a command reduces to, and how its answer renders.
struct RoutedCall {
    name: String,
    input: Value,
    render: Render,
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

/// The `model` a tool input already declares, if any.
pub(super) fn input_declared_model(input: &Value) -> Option<String> {
    trimmed_identity(input.get("model").and_then(Value::as_str))
}

/// Carry a routed call's declared model in its forwarded input, as the tool
/// boundary's one identity key. An input that already declares a model is
/// forwarded unchanged.
pub(super) fn carry_declared_model(
    agent: Option<&str>,
    model: Option<&str>,
    input: &mut Value,
    env: &Env,
) {
    if input_declared_model(input).is_some() {
        return;
    }
    let Some(declared) = declared_write_model(agent, model, env) else {
        return;
    };
    if let Some(object) = input.as_object_mut() {
        object.insert("model".into(), Value::String(declared));
    }
}

/// The authority for a routed call whose forwarded input declares a model:
/// never Operator, exactly as a local agent call is attributed. A call
/// that declares none keeps the caller's own authority.
pub(super) fn caller_authority_for_declared_model(
    declared: Option<&str>,
    env: &Env,
) -> McpSessionAuthority {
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
                notice::post_cli_input(&mut input)?;
            }
            Ok(RoutedCall {
                name: invocation.spec.tool_name.into(),
                input: Value::Object(input),
                render: Render::Notice {
                    verb: invocation.spec.verb,
                },
            })
        }
        Commands::Decision(decision) => {
            let raise = decision
                .operation()
                .filter(|invocation| invocation.spec.verb == DecisionVerb::Raise)
                .ok_or_else(not_routable)?;
            let mut input = Value::Object(raise.input.clone());
            carry_declared_model(None, None, &mut input, env);
            Ok(RoutedCall {
                name: raise.spec.tool_name.into(),
                input,
                render: Render::DecisionRaise,
            })
        }
        Commands::Task(task) => task_call(&task.command, holder, env),
        Commands::Tool(_) | Commands::PluginGroup(_) => {
            let args = tool_call(&cli.command).ok_or_else(not_routable)?;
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
    }
}

fn task_call(
    command: &TaskSubcommand,
    holder: &HostEntry,
    env: &Env,
) -> Result<RoutedCall, OrbitError> {
    Ok(match command {
        TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) => {
            if is_workspace_routed_task(command) {
                let input = invocation
                    .spec
                    .wire_params()
                    .filter_map(|param| {
                        invocation
                            .input
                            .get(param.name)
                            .map(|value| (param.name.to_owned(), value.clone()))
                    })
                    .collect();
                return Ok(RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: Value::Object(input),
                    render: if matches!(
                        invocation.spec.verb,
                        TaskVerb::RecoverClaim | TaskVerb::RetryHandoff
                    ) {
                        Render::DocumentWithHost
                    } else {
                        Render::Document
                    },
                });
            }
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
                    input: remote_update_input(&invocation.input, &holder.ssh, env)?,
                    render: Render::TaskUpdate,
                },
                TaskVerb::ArtifactPut => {
                    let mut input = invocation.input.clone();
                    prepare_artifact_put_input(&mut input, env);
                    let cwd = std::env::current_dir()?;
                    RoutedCall {
                        name: invocation.spec.tool_name.into(),
                        input: orbit_cmd::prepare_remote_task_artifact_put(
                            Value::Object(input),
                            Some(&cwd),
                            Some(&cwd),
                            None,
                        )?,
                        render: Render::ArtifactPut,
                    }
                }
                TaskVerb::ArtifactGet => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: json!({
                        "id": invocation.input.get("id"),
                        "path": invocation.input.get("path"),
                    }),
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
                    render: Render::DocumentWithHost,
                },
                TaskVerb::Requeue => RoutedCall {
                    name: invocation.spec.tool_name.into(),
                    input: without_host(&invocation.input),
                    render: Render::Requeue,
                },
                TaskVerb::RetryHandoff
                | TaskVerb::RecoverClaim
                | TaskVerb::ResumeDelivery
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

/// A registry operation with `--host` and a required workspace can be
/// delivered by selector when it has no task-id route.
pub(super) fn is_workspace_routed_task(command: &TaskSubcommand) -> bool {
    let TaskSubcommand::Operation(TaskInvocation::Registry(invocation)) = command else {
        return false;
    };
    let spec = invocation.spec;
    spec.mcp_scope == Some(McpToolScope::WorkspaceRequired)
        && spec.id_route == McpIdRouteDeclaration::Unspecified
        && spec.cli_params().any(|(param, _)| param.name == "host")
        && spec.wire_params().any(|param| param.name == "workspace")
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

pub(super) fn deliver(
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
    let send = |input| orbit_mcp::McpHost::call_tool(&client, &call.name, input, session.clone());
    let mut answer = send(input.clone());
    // `task show` prints the whole record, which the tool's default bounds.
    if let Render::TaskShow { fields } = &call.render
        && fields.is_empty()
    {
        answer = answer.and_then(|value| complete_task_show(value, &input, send));
    }
    Ok(Preflight::Remote(
        answer.and_then(|value| render(call.render, value, holder)),
    ))
}
