//! Broker wire protocol (design §4.3): one length-prefixed JSON request and
//! one length-prefixed JSON response per connection.
//!
//! A frame is a 4-byte big-endian body length followed by that many bytes of
//! UTF-8 JSON. The length is checked against the cap before any body byte is
//! read, so an oversized request is refused without being buffered.

use orbit_common::{NotFoundKind, OrbitError};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::path::PathBuf;

pub use orbit_tools::INVOCATION_REPORT_TOOL;

/// The `tool` a call state read names. Nothing registers it, so a host
/// that predates call keys refuses the read and never runs a tool for it.
pub const CALL_STATE_TOOL: &str = "orbit.call.state";

/// Protocol version every frame carries.
pub(crate) const SCHEMA_VERSION: u64 = 1;

/// Largest request body the broker reads.
pub(crate) const MAX_REQUEST_BYTES: u32 = 4 * 1024 * 1024;

/// More requests than the broker runs and queues at once. Retryable.
pub(crate) const BUSY: &str = "plugin_broker_busy";

/// The request frame declared a body over [`MAX_REQUEST_BYTES`].
pub(crate) const REQUEST_TOO_LARGE: &str = "plugin_broker_request_too_large";

/// The request body is not a version-1 request object.
pub(crate) const INVALID_REQUEST: &str = "plugin_broker_invalid_request";

/// The run does not authorize this call. The broker admits a plugin tool, one
/// of the read-only `github.*` built-ins, a claimed worker's owner call, or
/// a resident cycle's ship, raise, land or move to
/// `done`. Any other tool, a call its activity policy, tool-deny policy or the
/// plugin's grants refuse, and a request naming a cwd or workspace outside the
/// run all answer with this code.
const REFUSED: &str = "plugin_broker_refused";

/// The tool's input does not satisfy its schema.
const INVALID_INPUT: &str = "plugin_broker_invalid_input";

/// The call was authorized but could not complete: the backend failed,
/// timed out, or answered with something other than its envelope.
const CALL_FAILED: &str = "plugin_broker_call_failed";

/// Why a request frame could not be read.
#[derive(Debug)]
pub(crate) enum FrameError {
    /// The declared body length exceeds the cap. No body byte was read.
    TooLarge { declared: u32 },
    /// The peer closed, timed out, or sent a short frame.
    Io(io::Error),
}

/// Where the nested `orbit` received the call. A hint for the audit row;
/// it grants nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPoint {
    Cli,
    Mcp,
}

/// What a request asks the broker for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// Run one tool call. A request that names no kind is one.
    Call,
    /// Answer one status check of an `orbit.pipeline.wait` whose loop runs in
    /// the caller from stored run state. The host may first finalize a stale
    /// run the wait is waiting on, as its own reserved act.
    PipelineWaitCheck,
    /// Store the caller's report of one invocation that ran in the caller,
    /// as an audit row the host stamps with the run's identity.
    InvocationReport,
    /// Read what is known of the run's keyed calls: one, by its key, or the
    /// newest when the input names none.
    CallState,
}

impl RequestKind {
    /// The request's `kind` spelling; a call sends none.
    pub(crate) fn wire_name(self) -> Option<&'static str> {
        match self {
            Self::Call => None,
            Self::PipelineWaitCheck => Some("pipeline_wait_check"),
            Self::InvocationReport => Some("invocation_report"),
            Self::CallState => Some("call_state"),
        }
    }
}

/// A version-1 request (design §4.3): only what the caller legitimately
/// chooses. Nothing here decides the run, task, allowlist or profile, which
/// come from the host's own dispatch record.
#[derive(Debug, Clone, PartialEq)]
pub struct BrokerRequest {
    pub tool: String,
    pub input: Value,
    /// Where the caller runs; the broker requires it to lie within the run's
    /// worktree.
    pub cwd: PathBuf,
    /// A workspace selector, which may name only the run's own workspace.
    pub workspace: Option<String>,
    pub entry_point: EntryPoint,
    pub dry_run: bool,
    /// The caller's key for this call, one per invocation and never sent
    /// twice. The host claims it with the call's audit reservation, bound to
    /// the run, the tool and this request, so a lost answer can be looked up
    /// by it and a repeat under it never runs. A caller that sends none
    /// makes an unkeyed call.
    pub call_key: Option<String>,
}

/// What a caller reports about one invocation that ran in the caller: the
/// `input` of an [`RequestKind::InvocationReport`] request. Only what the
/// caller observed about its own call; the host stamps everything that
/// identifies the caller (execution id, time, workspace, task, run,
/// activity, step, role, pid and host) from the run's record and the
/// authenticated peer. A report that names any other field is refused, not
/// stored without it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationReport {
    /// The caller's key for the invocation, the same from every writer that
    /// may report it. The host keeps one report per run and key, so a report
    /// sent again after its answer was lost is stored once.
    pub key: String,
    pub command: String,
    #[serde(default)]
    pub subcommand: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub target_type: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    pub status: orbit_types::telemetry::AuditEventStatus,
    pub exit_code: i32,
    pub duration_ms: i64,
    /// Redacted and bounded by the caller; the host bounds and redacts it
    /// again.
    #[serde(default)]
    pub error_message: Option<String>,
    /// The call's arguments as the caller's row would store them; the host
    /// bounds and redacts them again.
    #[serde(default)]
    pub arguments_json: Option<String>,
}

impl InvocationReport {
    /// What the audit row `params` says about its invocation, under `key`.
    /// Only what the caller observed travels.
    pub fn of_audit_row(
        params: &orbit_store::contract::AuditEventInsertParams,
        key: String,
    ) -> Self {
        Self {
            key,
            command: params.command.clone(),
            subcommand: params.subcommand.clone(),
            tool_name: params.tool_name.clone(),
            target_type: params.target_type.clone(),
            target_id: params.target_id.clone(),
            status: params.status,
            exit_code: params.exit_code,
            duration_ms: params.duration_ms,
            error_message: params.error_message.clone(),
            arguments_json: params.arguments_json.clone(),
        }
    }
}

/// Whether `code` is one the listener answers before dispatch, so no broker
/// audit row exists for the call. [`call_error_response`] never lets a
/// dispatched call answer with one, which keeps this an origin signal.
pub(crate) fn is_listener_code(code: &str) -> bool {
    matches!(code, BUSY | INVALID_REQUEST | REQUEST_TOO_LARGE)
}

/// Read one frame whose body is at most `limit` bytes.
pub(crate) fn read_frame(reader: &mut impl Read, limit: u32) -> Result<Vec<u8>, FrameError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).map_err(FrameError::Io)?;
    let declared = u32::from_be_bytes(header);
    if declared > limit {
        return Err(FrameError::TooLarge { declared });
    }
    let mut body = vec![0u8; declared as usize];
    reader.read_exact(&mut body).map_err(FrameError::Io)?;
    Ok(body)
}

/// Write one frame.
pub(crate) fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let declared = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame body too large"))?;
    writer.write_all(&declared.to_be_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}

/// A structured broker refusal, rendered as the §4.3 error response.
pub(crate) fn error_response(code: &str, message: &str, retryable: bool) -> Vec<u8> {
    json!({
        "schema_version": SCHEMA_VERSION,
        "ok": false,
        "error": {
            "code": code,
            "message": message,
            "retryable": retryable,
            "detail": Value::Null,
        },
    })
    .to_string()
    .into_bytes()
}

/// Parse and validate a request body. `schema_version`, `tool`, `input` and
/// an absolute `cwd` are required; `kind` defaults to a call, `workspace` to
/// none, `entry_point` to `cli` and `dry_run` to false.
pub(crate) fn parse_request(body: &[u8]) -> Result<(RequestKind, BrokerRequest), String> {
    let request: Value =
        serde_json::from_slice(body).map_err(|error| format!("request is not JSON: {error}"))?;
    let object = request
        .as_object()
        .ok_or_else(|| "request must be a JSON object".to_string())?;
    match object.get("schema_version").and_then(Value::as_u64) {
        Some(SCHEMA_VERSION) => {}
        other => {
            return Err(format!(
                "unsupported schema_version {}; this broker speaks {SCHEMA_VERSION}",
                other.map_or_else(|| "(missing)".to_string(), |value| value.to_string())
            ));
        }
    }
    let kind = match object.get("kind") {
        None => RequestKind::Call,
        Some(value) => match value.as_str() {
            Some("call") => RequestKind::Call,
            Some("pipeline_wait_check") => RequestKind::PipelineWaitCheck,
            Some("invocation_report") => RequestKind::InvocationReport,
            Some("call_state") => RequestKind::CallState,
            _ => {
                return Err("request `kind` must be \"call\", \"pipeline_wait_check\", \
                            \"invocation_report\" or \"call_state\""
                    .to_string());
            }
        },
    };
    let tool = object
        .get("tool")
        .and_then(Value::as_str)
        .filter(|tool| !tool.is_empty())
        .ok_or_else(|| "request must name a `tool`".to_string())?;
    let input = object
        .get("input")
        .filter(|input| input.is_object())
        .ok_or_else(|| "request `input` must be a JSON object".to_string())?;
    let cwd = object
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|cwd| cwd.is_absolute())
        .ok_or_else(|| "request `cwd` must be an absolute path".to_string())?;
    let workspace = match object.get("workspace") {
        None | Some(Value::Null) => None,
        Some(Value::String(workspace)) if !workspace.is_empty() => Some(workspace.clone()),
        Some(_) => return Err("request `workspace` must be a string or null".to_string()),
    };
    let entry_point = match object.get("entry_point") {
        None => EntryPoint::Cli,
        Some(value) => match value.as_str() {
            Some("cli") => EntryPoint::Cli,
            Some("mcp") => EntryPoint::Mcp,
            _ => return Err("request `entry_point` must be \"cli\" or \"mcp\"".to_string()),
        },
    };
    let dry_run = match object.get("dry_run") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| "request `dry_run` must be a boolean".to_string())?,
    };
    let call_key = match object.get("call_key") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) if orbit_types::tool::is_call_key(key) => Some(key.clone()),
        Some(_) => {
            return Err(
                "request `call_key` must be 16 to 64 letters, digits, `-` or `_`".to_string(),
            );
        }
    };
    Ok((
        kind,
        BrokerRequest {
            tool: tool.to_string(),
            input: input.clone(),
            cwd,
            workspace,
            entry_point,
            dry_run,
            call_key,
        },
    ))
}

/// A call's result, rendered as the §4.3 success response.
pub(crate) fn output_response(output: Value) -> Vec<u8> {
    json!({
        "schema_version": SCHEMA_VERSION,
        "ok": true,
        "output": output,
    })
    .to_string()
    .into_bytes()
}

/// Build an error envelope, adding the resident ledger `action_key` when
/// a ledgered write was admitted before it failed or was refused.
fn error_envelope(
    code: &str,
    message: &str,
    retryable: bool,
    detail: Value,
    action_key: Option<&str>,
) -> Vec<u8> {
    let mut envelope = json!({
        "schema_version": SCHEMA_VERSION,
        "ok": false,
        "error": {
            "code": code,
            "message": message,
            "retryable": retryable,
            "detail": detail,
        },
    });
    if let Some(key) = action_key.filter(|key| !key.is_empty()) {
        envelope["action_key"] = json!(key);
        envelope["error"]["action_key"] = json!(key);
    }
    envelope.to_string().into_bytes()
}

/// The stored resident action key a `RemoteTool` error already carries,
/// in its detail (ORB-25279) or as a payload `action_key`.
fn remote_action_key(payload: &Value) -> Option<&str> {
    payload
        .get("action_key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .or_else(|| {
            payload
                .get("detail")
                .and_then(|detail| detail.get("resident_action_key"))
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
        })
}

/// A call's error as the §4.3 error response. A backend's own structured
/// error keeps its code, retryability and detail; the host's refusals and
/// failures map onto the broker's codes, none of them retryable.
///
/// `action_key` is the already-assigned resident ledger key for a
/// post-admission failure or refusal of a ledgered write (ORB-25284,
/// Daniel's option (a), 2026-11-16). It is carried as an optional
/// top-level field on the error envelope (mirrored inside `error` for
/// clients that parse only that object); omitted when there is no key,
/// so pre-admission denials and non-ledgered calls are unchanged and
/// clients that ignore unknown fields keep working.
///
/// A backend code that is also a listener code becomes
/// [`CALL_FAILED`], not retryable: the client reads listener codes as "no
/// broker audit row", so a dispatched call must never answer with one.
pub(crate) fn call_error_response(error: &OrbitError, action_key: Option<&str>) -> Vec<u8> {
    let code = match error {
        OrbitError::RemoteTool {
            code,
            message,
            payload,
        } => {
            let code = payload
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or(code.as_str());
            let message = payload
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or(message);
            let retryable = payload
                .get("retryable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (code, message, retryable) = if is_listener_code(code) {
                (
                    CALL_FAILED,
                    format!(
                        "the backend answered with the broker's reserved code {code}: {message}"
                    ),
                    false,
                )
            } else {
                (code, message.to_string(), retryable)
            };
            let effective_key = action_key.or_else(|| remote_action_key(payload));
            return error_envelope(
                code,
                &message,
                retryable,
                payload.get("detail").cloned().unwrap_or(Value::Null),
                effective_key,
            );
        }
        // A run binding refusal keeps its own stable code, so the nested
        // caller can tell an expired or changed binding from a broken call.
        OrbitError::RunBindingRefused { code, message } => {
            return error_envelope(code.as_str(), message, false, Value::Null, action_key);
        }
        // A key claimed twice keeps its code and names the call that claimed
        // it, which is the account of that key.
        OrbitError::CallKeyClaimed {
            execution_id,
            message,
            ..
        } => {
            return error_envelope(
                error.wire_code(),
                message,
                false,
                json!({ "execution_id": execution_id }),
                action_key,
            );
        }
        OrbitError::PolicyDenied(_)
        | OrbitError::CapabilityDenied(_)
        | OrbitError::CapabilityRefused(_)
        | OrbitError::PluginDisabledInWorkspace { .. }
        | OrbitError::PluginDisabledOnHost { .. }
        | OrbitError::PluginBuildConsentRequired(_)
        | OrbitError::PluginBuildConsentUnavailable(_)
        | OrbitError::PluginBuildFetchUnsupported(_)
        | OrbitError::NotFound {
            kind: NotFoundKind::Tool,
            ..
        } => REFUSED,
        OrbitError::InvalidInput(_)
        | OrbitError::InvalidInputDiagnostic { .. }
        | OrbitError::ResidentCheckpointRefused(_)
        | OrbitError::UnknownWorkspaceSelector(_)
        | OrbitError::RequeueReasonRequired
        | OrbitError::ClaimRefused { .. } => INVALID_INPUT,
        // The host's own delivery lost its answer, as a claimed worker's call
        // to its owner can: the call may have run, so its caller checks its
        // effect rather than reading a failure.
        OrbitError::OutcomeUnknown { .. } => orbit_common::OUTCOME_UNKNOWN_ERROR_CODE,
        _ => CALL_FAILED,
    };
    error_envelope(code, &error.to_string(), false, Value::Null, action_key)
}
