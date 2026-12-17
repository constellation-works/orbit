use orbit_cmd::hosts::{self};
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::notice::NoticeVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_mcp::McpSessionAuthority;
use orbit_registry::hosts::HostEntry;
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Map, Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::preflight::Preflight;
use super::render::{Render, render};
use crate::command::task::TaskInvocation;
use crate::command::task::TaskSubcommand;
use crate::command::tool::ToolSubcommand;
use crate::command::{Cli, Commands};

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

/// A non-empty identity value, trimmed.
fn trimmed_identity(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// The `model` a tool input already declares, if any.
pub(super) fn input_declared_model(input: &Value) -> Option<String> {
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
pub(super) fn carry_declared_model(
    agent: Option<&str>,
    model: Option<&str>,
    input: &mut Value,
    env: &Env,
) {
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
                crate::command::notice::post_cli_input(&mut input)?;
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
                    input: crate::command::task::operation::remote_update_input(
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
                    if let (_, Some(model)) = crate::command::task::mutation_identity(model, env) {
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
    let answer = orbit_mcp::McpHost::call_tool(&client, &call.name, input, session);
    Ok(Preflight::Remote(
        answer.and_then(|value| render(call.render, value, holder)),
    ))
}
