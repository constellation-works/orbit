//! `orbit decision act --host`: the same command, run on the named host.
//!
//! These verbs have no tool, so the federated route cannot carry them: the
//! command line itself runs over SSH, and its JSON answer is rendered here.
//! An SSH login to a host is ownership of it, so a change states operator
//! authority there, and only after this process proved it is the operator's.
//! An agent is refused whatever the verb.

use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, OPERATOR_OVERRIDE_ENV, authorize, governed_command,
};
use orbit_common::process::shell::quote_posix_arg;
use orbit_common::{Env, OrbitError};
use orbit_types::tool::ToolSessionContext;

use crate::command::Payload;
use crate::command::decision::ActSubcommand;
use crate::entry::resolved::Resolved;

/// The answer of the other host `act` names, or `None` when it runs here.
pub(super) fn on_other_host(
    act: &ActSubcommand,
    env: &Env,
    resolved: &Resolved,
) -> Result<Option<Payload>, OrbitError> {
    let Some(host) = act.host().map(str::trim) else {
        return Ok(None);
    };
    let Some(target) = orbit_cmd::hosts::host_ssh_target(resolved.global_root()?, host)? else {
        return Ok(None);
    };
    let remote = remote_command(act, env)?;
    let output = orbit_mcp::run_host_command(env, &target, &remote)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(OrbitError::Execution(format!(
            "host '{host}' refused the command: {}",
            stderr.trim()
        )));
    }
    let doc = serde_json::from_slice(&output.stdout).map_err(|error| {
        OrbitError::Execution(format!(
            "host '{host}' answered something other than JSON ({error}); its Orbit may not have \
             `orbit decision act` yet"
        ))
    })?;
    Ok(Some(act.render(doc)))
}

/// The remote shell command for `act`, or why this caller may not send it.
fn remote_command(act: &ActSubcommand, env: &Env) -> Result<String, OrbitError> {
    let envelope = CallerEnvelope::from_process_env(env, &ToolSessionContext::default());
    if envelope.agent_declared {
        return Err(OrbitError::PolicyDenied(
            "standing acts on another host are the operator's: `--host` is refused from an agent \
             envelope"
                .into(),
        ));
    }
    let mut command = String::new();
    if let Some(operation) = governed_command("decision", &format!("act-{}", act.name())) {
        authorize(
            operation,
            &CallerCapabilities::resolve_for_operation(&envelope, operation),
        )
        .map_err(|denial| OrbitError::CapabilityDenied(denial.to_string()))?;
        command.push_str(OPERATOR_OVERRIDE_ENV);
        command.push_str("=1 ");
    }
    command.push_str("orbit decision act");
    for arg in act.remote_args()? {
        command.push(' ');
        command.push_str(&quote_posix_arg(&arg));
    }
    Ok(command)
}
