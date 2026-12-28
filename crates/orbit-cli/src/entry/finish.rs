use orbit_core::app::{AuditWriteFailure, InvocationAuditScope};
use serde_json::Value;

use super::resolved::Resolved;
use crate::command;
use crate::output;
use crate::output::common::json;
use crate::output::common::json::error_payload;
use crate::output::common::sink::{OutputMode, OutputSink};

/// Refuse this invocation if a plugin backend is the caller [ORB-12876].
///
/// The root is the one the command itself will use (`resolved`), so `--root` cannot pick a
/// different Orbit to be judged against than the one about to be read. A root
/// that does not resolve is not skipping the gate: the command has no Orbit
/// state to read either, and `main` fails it a few lines below.
///
/// The decision is `orbit_core`'s, taken from the host-issued callback session
/// rather than from anything the child controls.
pub(super) fn refuse_plugin_child_cli(
    audit_meta: &Option<command::operation::CommandMeta>,
    resolved: &Resolved,
    env: &orbit_common::Env,
) -> Result<(), orbit_common::OrbitError> {
    let Ok(root) = resolved.generation_root() else {
        return Ok(());
    };
    let invocation = audit_meta
        .as_ref()
        .map(|meta| match meta.subcommand.as_deref() {
            Some(subcommand) => format!("{} {subcommand}", meta.command),
            None => meta.command.clone(),
        });
    orbit_core::app::plugin::refuse_plugin_child_cli_command(env, root, invocation.as_deref())
}

/// Render what the command returned, or report why it failed.
///
/// This is the only place a command's records reach stdout: `dispatch` hands
/// back a payload and `output::common::render` projects it into the mode the sink
/// resolved (spec §3). A rendering failure is a command failure — a payload
/// that could not be serialized must not exit `0`.
///
/// `written_audit_failure` is the refusal of an invocation row the caller wrote
/// before rendering (a command with no runtime). It is reported like a scope's
/// own failure: a JSON error carries it as `audit_warning`.
///
/// `ready` is handed to the renderer, which calls it once the output can no
/// longer fail to start. It is never called for a failed command, including one
/// whose payload carries the failure that stopped it: that output is rendered,
/// then the error is reported.
pub(super) fn finish_command(
    mut result: command::CommandOut,
    sink: &OutputSink,
    json_error_preference: Option<bool>,
    audit: Option<InvocationAuditScope>,
    written_audit_failure: Option<AuditWriteFailure>,
    ready: &mut dyn FnMut(),
) {
    let exit_code = result
        .as_ref()
        .map(command::CommandOutput::exit_code)
        .unwrap_or(0);
    let audit_message = result
        .as_ref()
        .ok()
        .and_then(command::CommandOutput::audit_message)
        .map(str::to_owned);
    let failure = result
        .as_mut()
        .ok()
        .and_then(command::CommandOutput::take_failure);
    // A failed command's held diagnostics are left to `report_error`, which
    // drops them in a machine mode so stderr stays one object.
    let succeeded = failure.is_none();
    let mut ready_with_logs = || {
        if succeeded {
            orbit_common::observability::logging::release_stderr_logs();
            ready();
        }
    };
    let rendered = result.and_then(|output| {
        output::common::pipe::catch_closed_stdout(|| {
            output::common::render::emit(output, sink, &mut ready_with_logs)
        })
    });
    // logging::exit uses process::exit, which does not run destructors. Persist
    // the complete render/stream outcome and duration before any exit below.
    let audit_failure = audit
        .and_then(|audit| {
            audit
                .settle(
                    rendered.as_ref().copied(),
                    exit_code,
                    audit_message.as_deref(),
                )
                .err()
        })
        .or(written_audit_failure);
    if let Err(err) = rendered {
        report_error(&err, sink, json_error_preference, audit_failure.as_ref());
        orbit_common::observability::logging::exit(1);
    }
    if let Some(failure) = failure {
        report_error(
            &failure.error,
            sink,
            json_error_preference,
            audit_failure.as_ref(),
        );
        if json_error_format(sink, json_error_preference).is_none() {
            eprintln!("{}", failure.tip);
        }
    } else if let Some(failure) = audit_failure {
        eprintln!("{failure}");
    }
    if exit_code != 0 {
        orbit_common::observability::logging::exit(exit_code);
    }
}

/// Report a failed command on **stderr**, in every mode.
///
/// The JSON error payload used to go to stdout, which meant a `--json` caller
/// piping stdout into a parser received an error object where a result was
/// expected, and had to distinguish the two by shape. Spec §5 puts the payload
/// on stderr and leaves stdout carrying the payload and nothing else.
///
/// **Breaking change**: a script parsing `orbit ... --json` errors off stdout
/// reads them from stderr now (`2>&1`, or check the exit code, which was
/// already `1`).
///
/// Whether the report is JSON is the command's declared preference when it has
/// one, and otherwise the sink's mode — `--format json` on a command with no
/// `--json` flag of its own still gets a machine-readable failure.
pub(super) fn print_error(
    error: &orbit_common::OrbitError,
    sink: &OutputSink,
    tool_run_json_output: Option<bool>,
) {
    report_error(error, sink, tool_run_json_output, None);
}

/// [`print_error`] for a failure whose audit row also went unwritten. A JSON
/// report carries that warning as `audit_warning`, so stderr stays one object
/// (STD-01 R19). Callers pass a refused or unopened invocation's report failure
/// here rather than printing it, so every machine-mode failure stays one object.
pub(super) fn report_error(
    error: &orbit_common::OrbitError,
    sink: &OutputSink,
    tool_run_json_output: Option<bool>,
    audit_failure: Option<&AuditWriteFailure>,
) {
    if let Some(pretty) = json_error_format(sink, tool_run_json_output) {
        orbit_common::observability::logging::discard_stderr_logs();
        let mut payload = error_payload(error);
        if let (Some(failure), Some(fields)) = (audit_failure, payload.as_object_mut()) {
            let warning = Value::String(failure.to_string());
            fields.insert("audit_warning".to_string(), warning);
        }
        if let Ok(rendered) = json::render(&payload, pretty) {
            eprintln!("{rendered}");
            return;
        }
    }

    orbit_common::observability::logging::release_stderr_logs();
    if let Some(failure) = audit_failure {
        eprintln!("{failure}");
    }
    match error {
        orbit_common::OrbitError::InvalidInputDiagnostic {
            unknown_config_key: true,
            ..
        } => {
            eprintln!("error: {error}");
            if let Some(suggestion) = error.did_you_mean().and_then(|keys| keys.first()) {
                eprintln!("Did you mean '{suggestion}'?");
            }
            eprintln!("List valid keys with `orbit config keys`.");
        }
        orbit_common::OrbitError::InvalidInputDiagnostic {
            message,
            did_you_mean,
            ..
        } if message.starts_with("crew '")
            && message.ends_with("' is not defined in [crews.*]") =>
        {
            eprintln!("error: {error}");
            let name = &message[6..message.len() - "' is not defined in [crews.*]".len()];
            let closest = did_you_mean
                .iter()
                .map(|candidate| {
                    (
                        candidate,
                        orbit_common::text::unicode_edit_distance(name, candidate),
                    )
                })
                .min_by_key(|(_, distance)| *distance);
            if let Some((candidate, distance)) = closest
                && distance
                    <= name
                        .chars()
                        .count()
                        .max(candidate.chars().count())
                        .div_ceil(3)
                        .max(1)
            {
                eprintln!("Did you mean '{candidate}'?");
            }
            if did_you_mean.is_empty() {
                eprintln!("Inspect [crews.*] in your global and workspace config.toml files.");
            } else {
                // Quote each name: a crew name may itself contain a comma
                // (`[crews."alpha, beta"]`), which a bare comma join would
                // split into two apparent crews.
                let defined = did_you_mean
                    .iter()
                    .map(|candidate| format!("{candidate:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                eprintln!("Defined crews: {defined}");
            }
        }
        orbit_common::OrbitError::InvalidInput(message)
            if message.starts_with("crew '")
                && message.ends_with("' is not defined in [crews.*]") =>
        {
            eprintln!("error: {error}");
            eprintln!("Inspect [crews.*] in your global and workspace config.toml files.");
        }
        orbit_common::OrbitError::DecisionRefused { code, message }
            if code.as_str() == "request_not_found" =>
        {
            eprintln!("error: {message}");
        }
        _ => {
            let stored = error.to_string();
            let line = orbit_common::source_repair_reader_text(&stored)
                .map(|text| text.line)
                .unwrap_or(stored);
            eprintln!("error: {line}");
        }
    }
}

/// Whether to report an error as JSON, and whether to pretty-print it.
fn json_error_format(sink: &OutputSink, tool_run_json_output: Option<bool>) -> Option<bool> {
    if let Some(pretty) = tool_run_json_output {
        return Some(pretty);
    }
    matches!(sink.mode(), OutputMode::Json | OutputMode::Ndjson).then(|| sink.pretty_json())
}
