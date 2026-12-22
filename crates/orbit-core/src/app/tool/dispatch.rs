use super::{
    App, CliWorkspaceBinding, Command, Core, DoctorResult, DryRunResult, LOCAL_MACHINE_ID_FALLBACK,
    Operation, OrbitError, Outcome, ToolInfo, Value,
};
use crate::adapter::command::add_tool;
use crate::adapter::command::disable_tool;
use crate::adapter::command::doctor;
use crate::adapter::command::enable_tool;
use crate::adapter::command::execute_in_process_tool_dispatch;
use crate::adapter::command::execute_tool_command_dispatch_with_session_context;
use crate::adapter::command::list_all_tools;
use crate::adapter::command::list_tools;
use crate::adapter::command::remove_tool;
use crate::adapter::command::run_tool_dry_run_with_session_context;
use crate::adapter::command::show_tool;
#[cfg(unix)]
use crate::runtime::plugin::broker::call_state;

impl Outcome {
    /// Extract the listed tools.
    pub fn into_listed(self) -> Result<Vec<ToolInfo>, crate::Error> {
        match self {
            Self::Listed(tools) => Ok(tools),
            _ => Err(unexpected_outcome("Listed")),
        }
    }

    /// Extract one tool's metadata.
    pub fn into_shown(self) -> Result<ToolInfo, crate::Error> {
        match self {
            Self::Shown(tool) => Ok(*tool),
            _ => Err(unexpected_outcome("Shown")),
        }
    }

    /// Extract the doctor diagnostics.
    pub fn into_diagnosed(self) -> Result<Vec<DoctorResult>, crate::Error> {
        match self {
            Self::Diagnosed(results) => Ok(results),
            _ => Err(unexpected_outcome("Diagnosed")),
        }
    }

    /// Extract the dry-run preview.
    pub fn into_dry_run(self) -> Result<DryRunResult, crate::Error> {
        match self {
            Self::DryRun(result) => Ok(result),
            _ => Err(unexpected_outcome("DryRun")),
        }
    }

    /// Extract the executed tool's JSON value.
    pub fn into_value(self) -> Result<Value, crate::Error> {
        match self {
            Self::Executed(value) => Ok(value),
            _ => Err(unexpected_outcome("Executed")),
        }
    }

    /// Extract the CLI workspace binding facts.
    pub fn into_cli_workspace_binding(self) -> Result<CliWorkspaceBinding, crate::Error> {
        match self {
            Self::CliWorkspaceBinding(binding) => Ok(*binding),
            _ => Err(unexpected_outcome("CliWorkspaceBinding")),
        }
    }
}

pub(super) struct ToolApp;

impl App for ToolApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Command) -> Operation {
        match command {
            Command::List { .. } => Operation::command("tool", "list")
                .audit_role("admin")
                .without_command_row(),
            Command::Show(name) => Operation::command("tool", "show")
                .target(Some("tool"), Some(name.clone()))
                .recorded_tool_name(Some(name.clone()))
                .audit_role("admin")
                .without_command_row(),
            Command::Add { audit_name, .. } => Operation::command("tool", "add")
                .target(Some("tool"), audit_name.clone())
                .recorded_tool_name(audit_name.clone())
                .audit_role("admin")
                .without_command_row(),
            Command::Remove(name) => Operation::command("tool", "remove")
                .target(Some("tool"), Some(name.clone()))
                .recorded_tool_name(Some(name.clone()))
                .audit_role("admin")
                .without_command_row(),
            Command::Enable(name) => Operation::command("tool", "enable")
                .target(Some("tool"), Some(name.clone()))
                .recorded_tool_name(Some(name.clone()))
                .audit_role("admin")
                .without_command_row(),
            Command::Disable(name) => Operation::command("tool", "disable")
                .target(Some("tool"), Some(name.clone()))
                .recorded_tool_name(Some(name.clone()))
                .audit_role("admin")
                .without_command_row(),
            Command::Doctor { name } => Operation::command("tool", "doctor")
                .target(Some("tool"), name.clone())
                .recorded_tool_name(name.clone())
                .audit_role("admin")
                .without_command_row(),
            Command::DryRun {
                name,
                input,
                agent,
                model,
                ..
            } => Operation::command("tool", "run")
                .target(Some("tool"), Some(name.clone()))
                .recorded_tool_name(Some(name.clone()))
                .tool_run_audit_role(input.clone(), agent.clone(), model.clone())
                .without_command_row(),
            // The generic tool dispatch owns its own authorization and audit row.
            Command::Run { .. } | Command::AuditRefusal { .. } => Operation::command("tool", "run")
                .without_command_row()
                .without_invocation_audit(),
            Command::CliWorkspaceBinding => {
                Operation::dashboard_read("tool", "cli-workspace-binding")
            }
            Command::CallState { key } => Operation::command("tool", "call-state")
                .target(Some("call_key"), key.clone())
                .audit_role("admin")
                .without_command_row(),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
        let outcome = match command {
            Command::List { all } => Outcome::Listed(if all {
                list_all_tools(core.host()?)?
            } else {
                list_tools(core.host()?)?
            }),
            Command::Show(name) => Outcome::Shown(Box::new(show_tool(core.host()?, &name)?)),
            Command::Add {
                name,
                audit_name: _,
                path,
                description,
                parameters,
            } => {
                add_tool(core.host()?, &name, &path, &description, parameters)?;
                Outcome::Done
            }
            Command::Remove(name) => {
                remove_tool(core.host()?, &name)?;
                Outcome::Done
            }
            Command::Enable(name) => {
                enable_tool(core.host()?, &name)?;
                Outcome::Done
            }
            Command::Disable(name) => {
                disable_tool(core.host()?, &name)?;
                Outcome::Done
            }
            Command::Doctor { .. } => Outcome::Diagnosed(doctor(core.host()?)?),
            Command::CallState { key } => Outcome::Executed(run_call_state(core, key.as_deref())?),
            Command::DryRun {
                name,
                input,
                agent: _,
                model: _,
                session,
            } => Outcome::DryRun(run_tool_dry_run_with_session_context(
                core.host()?,
                &name,
                &input,
                session,
            )?),
            Command::Run {
                name,
                input,
                agent,
                model,
                entry_point,
                session,
            } => {
                let output = execute_tool_command_dispatch_with_session_context(
                    core.run()?,
                    &name,
                    input,
                    agent,
                    model,
                    entry_point,
                    session,
                )?
                .value;
                Outcome::Executed(output)
            }
            Command::AuditRefusal {
                name,
                input,
                entry_point,
                session,
                error,
            } => {
                let output = execute_in_process_tool_dispatch(
                    core.host()?,
                    &name,
                    input,
                    entry_point,
                    session,
                    move |_| Err(error),
                )?
                .value;
                Outcome::Executed(output)
            }
            Command::CliWorkspaceBinding => {
                Outcome::CliWorkspaceBinding(Box::new(cli_workspace_binding(core.run()?)))
            }
        };
        Ok(outcome)
    }
}

/// Run one tool command: authorize it, audit it and return its outcome.
fn cli_workspace_binding(runtime: &crate::runtime::Run) -> CliWorkspaceBinding {
    let (machine_id, machine_name) = match runtime.stored().automation_execution_location() {
        Some(location) => (location.machine_id.clone(), location.machine_name.clone()),
        None => (LOCAL_MACHINE_ID_FALLBACK.to_string(), None),
    };
    let registered_workspace = match runtime.base().opened_registered_workspace() {
        Some(opened) => opened.map(|(id, name)| (id.to_owned(), name.to_owned())),
        None => orbit_registry::workspace_registry::load_registry_from(
            &orbit_registry::workspace_registry::registry_path_for(&runtime.base().global_root()),
        )
        .ok()
        .and_then(|registry| {
            orbit_registry::workspace_registry::find_workspace_by_path(
                &registry,
                &runtime.base().paths().repo_root,
            )
            .map(|workspace| (workspace.id.clone(), workspace.name.clone()))
        }),
    };
    CliWorkspaceBinding {
        global_root: runtime.base().global_root(),
        repo_root: runtime.base().paths().repo_root.clone(),
        workspace_id: runtime.base().workspace_id(),
        machine_id,
        machine_name,
        is_remote_claimed_owner: runtime.claim_owner().is_some_and(|owner| owner.is_remote()),
        registered_workspace,
        composition_snapshot: runtime.base().composition_snapshot_arc(),
    }
}

fn unexpected_outcome(expected: &str) -> crate::Error {
    OrbitError::Execution(format!(
        "tool command answered an outcome other than {expected}"
    ))
}

/// What the run's host recorded for this run's keyed calls, asked of the
/// run's broker. Outside a run no call is keyed: its record is the audit log.
#[cfg(unix)]
fn run_call_state(core: &Core, key: Option<&str>) -> Result<Value, crate::Error> {
    let Some(socket) = core.base().env().orbit_plugin_broker() else {
        return Err(OrbitError::InvalidInput(
            "`orbit tool call-state` reads the keyed calls of the run this process belongs to, \
             through that run's broker, and ORBIT_PLUGIN_BROKER is not set here. A call made \
             outside a run is recorded in the audit log: see `orbit audit`"
                .to_string(),
        ));
    };
    let cwd = std::env::current_dir()?;
    call_state(std::path::Path::new(socket), key, &cwd)
}

/// No run broker exists off Unix, so no call is keyed.
#[cfg(not(unix))]
fn run_call_state(_core: &Core, _key: Option<&str>) -> Result<Value, crate::Error> {
    Err(OrbitError::InvalidInput(
        "`orbit tool call-state` reads a run's keyed calls, which exist only on Unix hosts"
            .to_string(),
    ))
}
