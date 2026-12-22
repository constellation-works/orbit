//! Claim-gated remote command execution [ADR-0351, ORB-10711].
//!
//! The shared entry point every submission surface (MCP `orbit.command.exec`,
//! and any future in-process caller) funnels through, mirroring
//! orbit-core's `app::run::submit_ship_run` and its split between a thin tool-dispatch
//! wrapper and the runtime function that owns the actual gate. `argv` is spawned
//! directly via [`std::process::Command`] — no shell — so quoting and
//! operator-precedence bugs cannot occur by construction, not by review.
//! The child runs through [`orbit_common::process::run_bounded_capped_typed`]:
//! it leads its own process group, each output stream is capped at
//! `OUTPUT_LIMIT_BYTES`, and it is killed with its whole group when the
//! deadline passes. The deadline is `DEFAULT_TIMEOUT_MS` unless the caller
//! passes `timeout_ms`, which is clamped to `MAX_TIMEOUT_MS`. A killed
//! command is reported as `timed_out: true` with no exit code; the output it
//! had produced is discarded.
//!
//! The child environment is the shared agent-subprocess allowlist
//! (`orbit_common::security::child_env::allowlisted_child_env`): baseline
//! process context, the git-identity pass list `COMMAND_EXEC_PASS`, and the
//! named Orbit execution envelope. A name outside that set, including
//! `DATABASE_URL`, `SSH_AUTH_SOCK`, `MCP_MANAGED_*` and `ORBIT_OPERATOR`, does
//! not reach the command.
//!
//! Operator capability is enforced uniformly across every entry point by the
//! ORB-10453 governed-operation chokepoint before this method is ever reached;
//! this method owns the rest of the gate the capability check cannot see —
//! the workspace claim ([`Stored::require_workspace_claim`]), the
//! working-directory confinement, and the
//! audit record naming what actually ran. Inside a reserved call the child is
//! also recorded as an effect of that call before it starts, settled by its
//! exit: what it changed is not known, only that it ran to that exit.

use orbit_common::OrbitError;
use orbit_common::process::{BoundedRunError, run_bounded_capped_typed};
use orbit_common::security::child_env::allowlisted_child_env;
use orbit_common::security::redaction::argv_redactor;
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ExecutionResult;
use serde_json::json;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::stored::Stored;
use crate::stored::audit::coordination::{
    CoordinationAuditEvent, CoordinationAuditOutcome, record_coordination_audit_event_with_outcome,
};
use crate::stored::audit::system::AuditExecution;

const COMMAND_TOOL_NAME: &str = "orbit.command.exec";

const COMMAND_TARGET_TYPE: &str = "command_exec";

/// Git identity forwarded to an `orbit.command.exec` child, beyond the
/// agent-subprocess baseline and the named Orbit execution envelope.
///
/// These four names are identity, not credentials: a commit the operator runs
/// through this tool keeps the author and committer the parent process already
/// set. Every other ambient name stays in the parent. Privilege-bearing
/// `ORBIT_*` names are refused by `allowlisted_child_env` even if one is added
/// here.
const COMMAND_EXEC_PASS: &[&str] = &[
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// Deadline when the caller passes no `timeout_ms`.
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// Largest deadline a caller may request; larger values are clamped to it.
pub(crate) const MAX_TIMEOUT_MS: u64 = 600_000;

/// Bytes kept from each of stdout and stderr; the rest is read and dropped.
const OUTPUT_LIMIT_BYTES: usize = 4 * 1024 * 1024;

/// Fixed E2BIG recovery hint [ORB-20181]. Value-free: it never echoes argv,
/// environment, program or paths, because the evidence does not say which input
/// exceeded the limit.
const ARG_LIST_TOO_LONG_MESSAGE: &str = "command could not start: its arguments or environment exceed the OS size limit; reduce argument size or count, or move the input to a file or stdin the program reads";

/// Parameters for [`Stored::execute_remote_command`], already parsed and
/// typed by the tool-dispatch layer.
pub struct RemoteCommandParams {
    pub argv: Vec<String>,
    pub working_directory: String,
    pub claim_token: Option<String>,
    pub actor: String,
    /// Caller-requested deadline; `None` means `DEFAULT_TIMEOUT_MS`.
    pub timeout_ms: Option<u64>,
}

impl Stored {
    /// Run `params.argv` in `params.working_directory` after the workspace
    /// claim admits the caller, and audit the attempt regardless of outcome.
    ///
    /// `working_directory` is confined by `resolve_workspace_cwd`, the same
    /// workspace confinement helper.
    pub fn execute_remote_command(
        &self,
        params: RemoteCommandParams,
    ) -> Result<ExecutionResult, OrbitError> {
        self.require_workspace_claim(COMMAND_TOOL_NAME, params.claim_token.as_deref())?;
        let working_directory = self
            .base()
            .resolve_workspace_cwd("working_directory", &params.working_directory)?;

        let mut argv = params.argv.into_iter();
        let program = argv
            .next()
            .ok_or_else(|| OrbitError::InvalidInput("`argv` must not be empty".to_string()))?;
        let args: Vec<String> = argv.collect();
        let full_argv: Vec<String> = std::iter::once(program.clone())
            .chain(args.clone())
            .collect();

        let env_pairs = command_exec_child_env(self.base().env());

        let timeout_ms = params
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1, MAX_TIMEOUT_MS);
        let mut command = Command::new(&program);
        command
            .args(&args)
            .current_dir(&working_directory)
            .env_clear()
            .envs(env_pairs);

        let redaction = argv_redactor();
        let started = Instant::now();
        let run = self.stores().host_store().run_audit_effect(
            AuditEffect::ChildProcess,
            &format!(
                "{} in {}",
                redaction.apply_str(&program),
                working_directory.display()
            ),
            || {
                run_bounded_capped_typed(
                    &mut command,
                    Duration::from_millis(timeout_ms),
                    OUTPUT_LIMIT_BYTES,
                )
            },
            |run| match run {
                Ok(output) => AuditEffectReceipt::child_exit(output.status.code(), false),
                Err(BoundedRunError::Run(OrbitError::ProcessTimeout { .. })) => {
                    AuditEffectReceipt::child_exit(None, true)
                }
                Err(BoundedRunError::Spawn(error)) => {
                    AuditEffectReceipt::NotMade(format!("not started: {error}"))
                }
                Err(BoundedRunError::Run(_)) => AuditEffectReceipt::Unknown,
            },
        )?;
        let result = match run {
            Ok(output) => Ok(ExecutionResult {
                success: output.status.success(),
                timed_out: false,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                exit_code: output.status.code(),
                duration_ms: started.elapsed().as_millis() as u64,
                output: None,
            }),
            Err(BoundedRunError::Run(OrbitError::ProcessTimeout { .. })) => Ok(ExecutionResult {
                success: false,
                timed_out: true,
                stdout: String::new(),
                stderr: format!(
                    "'{program}' did not finish within {timeout_ms}ms; it and its process \
                     group were killed"
                ),
                exit_code: None,
                duration_ms: started.elapsed().as_millis() as u64,
                output: None,
            }),
            Err(BoundedRunError::Spawn(error)) => {
                if is_arg_list_too_long(&error) {
                    Err(OrbitError::Execution(ARG_LIST_TOO_LONG_MESSAGE.to_string()))
                } else {
                    Err(OrbitError::Execution(format!(
                        "spawn '{program}' in '{}': {error}",
                        working_directory.display()
                    )))
                }
            }
            Err(BoundedRunError::Run(error)) => Err(OrbitError::Execution(format!(
                "run '{program}' in '{}': {error}",
                working_directory.display()
            ))),
        };

        let status = if result.as_ref().is_ok_and(|result| !result.timed_out) {
            AuditEventStatus::Success
        } else {
            AuditEventStatus::Failure
        };
        let outcome = CoordinationAuditOutcome {
            execution: AuditExecution {
                exit_code: result
                    .as_ref()
                    .ok()
                    .and_then(|result| result.exit_code)
                    .unwrap_or(-1),
                duration_ms: started.elapsed().as_millis() as u64,
            },
            error_message: match &result {
                Ok(result) if result.timed_out => {
                    Some(format!("command timed out after {timeout_ms}ms; killed"))
                }
                Ok(_) => None,
                Err(error) => Some(
                    error
                        .to_string()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
            },
        };
        let argv_redacted: Vec<String> = full_argv
            .iter()
            .map(|arg| redaction.apply_str(arg))
            .collect();
        if let Err(audit_error) = record_coordination_audit_event_with_outcome(
            self,
            CoordinationAuditEvent {
                command: "command.exec",
                tool_name: COMMAND_TOOL_NAME,
                target_type: COMMAND_TARGET_TYPE,
                target_id: None,
                task_id: None,
                workspace_id: None,
                status,
                payload: json!({
                    "argv": argv_redacted,
                    "working_directory": working_directory.display().to_string(),
                    "caller": params.actor,
                    "workspace": self.base().paths().repo_root.to_string_lossy(),
                }),
            },
            Some(outcome),
        ) {
            tracing::error!(
                target: "orbit.command.exec",
                error = %audit_error,
                "failed to persist command execution audit event"
            );
        }

        result
    }
}

/// The environment an `orbit.command.exec` child is launched with.
fn command_exec_child_env(env: &orbit_common::Env) -> Vec<(String, String)> {
    let pass = COMMAND_EXEC_PASS
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    allowlisted_child_env(env, &pass, &[])
}

/// True when `error` is the OS argument/environment size refusal (E2BIG).
fn is_arg_list_too_long(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::ArgumentListTooLong {
        return true;
    }
    error.raw_os_error().is_some_and(is_e2big_errno)
}

#[cfg(unix)]
fn is_e2big_errno(code: i32) -> bool {
    code == libc::E2BIG
}

#[cfg(not(unix))]
fn is_e2big_errno(_code: i32) -> bool {
    false
}
