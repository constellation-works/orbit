//! The frames a call stream carries: the request, the `accepted` frame, and
//! the reply with the error a refusal travels as.

use orbit_common::{DecisionRefusalCode, OrbitError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::HostRouteEntryPoint;

/// Largest request frame the host reads. A submission's raw message is
/// bounded at 256 KiB before JSON escaping.
pub(super) const MAX_REQUEST_BYTES: u32 = 4 * 1024 * 1024;

/// Largest response frame a caller reads: a digest lists every open request.
pub(super) const MAX_RESPONSE_BYTES: u32 = 64 * 1024 * 1024;

/// The frame a pre-commit recheck is stated in. Plugin backends write it
/// themselves (`docs/design/plugins/2_design.md` §4.2), so it is a published
/// contract: one request `{schema_version, tool, input}`, one reply.
pub(super) const RECHECK_SCHEMA_VERSION: u64 = 1;

/// The frame a tool call is stated in: the recheck's request plus the
/// `workspace` the call was made from, the `entry_point` that received it
/// and the caller's `key` for it, answered with an `accepted` frame before
/// the call runs and the reply after. An invocation report is stated in it
/// too and gets one reply. Only a nested `orbit` writes it, so nothing but
/// this module reads or writes it.
pub(super) const CALL_SCHEMA_VERSION: u64 = 2;

/// The longest key a caller may give a call or a report.
const KEY_MAX_BYTES: usize = 128;

/// The reply frame's shape, which the call frame left as it was.
const REPLY_SCHEMA_VERSION: u64 = 1;

/// The message a refusal carries when the frame names none a caller can read.
const UNREADABLE_ERROR_MESSAGE: &str = "the host route answered with an unreadable error";

/// The code a caller reads when its host's route had no free worker.
const BUSY_CODE: &str = "plugin_host_route_busy";

/// A host error as the route carries it. The kinds a caller branches on keep
/// their variant, decision refusals their stable code; everything else keeps
/// its rendered message.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PluginHostRouteError {
    DecisionRefused {
        code: DecisionRefusalCode,
        message: String,
    },
    PolicyDenied {
        message: String,
    },
    CapabilityDenied {
        message: String,
    },
    InvalidInput {
        message: String,
    },
    Execution {
        message: String,
    },
    /// The route had no free worker; the same call can succeed shortly.
    #[cfg_attr(
        not(unix),
        allow(dead_code, reason = "non-unix builds have no host route to be busy")
    )]
    Busy {
        message: String,
    },
}

impl From<&OrbitError> for PluginHostRouteError {
    fn from(error: &OrbitError) -> Self {
        match error {
            OrbitError::DecisionRefused { code, message } => Self::DecisionRefused {
                code: *code,
                message: message.clone(),
            },
            OrbitError::PolicyDenied(message) => Self::PolicyDenied {
                message: message.clone(),
            },
            OrbitError::CapabilityDenied(message) => Self::CapabilityDenied {
                message: message.clone(),
            },
            OrbitError::InvalidInput(message) => Self::InvalidInput {
                message: message.clone(),
            },
            OrbitError::Execution(message) => Self::Execution {
                message: message.clone(),
            },
            other => Self::Execution {
                message: other.to_string(),
            },
        }
    }
}

impl From<PluginHostRouteError> for OrbitError {
    fn from(error: PluginHostRouteError) -> Self {
        match error {
            PluginHostRouteError::DecisionRefused { code, message } => {
                Self::DecisionRefused { code, message }
            }
            PluginHostRouteError::PolicyDenied { message } => Self::PolicyDenied(message),
            PluginHostRouteError::CapabilityDenied { message } => Self::CapabilityDenied(message),
            PluginHostRouteError::InvalidInput { message } => Self::InvalidInput(message),
            PluginHostRouteError::Execution { message } => Self::Execution(message),
            PluginHostRouteError::Busy { message } => Self::RemoteTool {
                code: BUSY_CODE.into(),
                payload: serde_json::json!({
                    "code": BUSY_CODE,
                    "message": message,
                    "retryable": true,
                }),
                message,
            },
        }
    }
}

impl From<ErrorFrame> for PluginHostRouteError {
    fn from(frame: ErrorFrame) -> Self {
        let message = frame
            .message
            .unwrap_or_else(|| UNREADABLE_ERROR_MESSAGE.to_string());
        match (frame.kind, frame.code) {
            (Some(ErrorFrameKind::DecisionRefused), Some(code)) => {
                Self::DecisionRefused { code, message }
            }
            (Some(ErrorFrameKind::PolicyDenied), _) => Self::PolicyDenied { message },
            (Some(ErrorFrameKind::CapabilityDenied), _) => Self::CapabilityDenied { message },
            (Some(ErrorFrameKind::InvalidInput), _) => Self::InvalidInput { message },
            (Some(ErrorFrameKind::Busy), _) => Self::Busy { message },
            _ => Self::Execution { message },
        }
    }
}

/// The error kinds a frame may name; any other kind reads as an execution
/// failure, as an unrecognized kind always has.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorFrameKind {
    DecisionRefused,
    PolicyDenied,
    CapabilityDenied,
    InvalidInput,
    Busy,
    #[serde(other)]
    Execution,
}

/// An error as a response frame spells it, read leniently: a field that is
/// missing or of another type is absent, so an old or foreign frame still
/// decodes to the same typed error it always did.
#[derive(Debug, Default, Deserialize)]
struct ErrorFrame {
    #[serde(default, deserialize_with = "lenient")]
    kind: Option<ErrorFrameKind>,
    #[serde(default, deserialize_with = "lenient")]
    code: Option<DecisionRefusalCode>,
    #[serde(default, deserialize_with = "lenient")]
    message: Option<String>,
}

/// A frame section that is a JSON object of the expected shape, else its
/// default: any other JSON value reads as an empty section.
#[derive(Debug, Default)]
struct Section<T>(T);

impl<'de, T: DeserializeOwned + Default> Deserialize<'de> for Section<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(match Value::deserialize(deserializer)? {
            object @ Value::Object(_) => serde_json::from_value(object).unwrap_or_default(),
            _ => T::default(),
        }))
    }
}

/// A response frame as it arrives, before it is read as a reply.
#[derive(Debug, Default, Deserialize)]
struct ReplyFrame {
    #[serde(default, deserialize_with = "lenient")]
    answered: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    ok: Option<bool>,
    #[serde(default)]
    output: Option<Value>,
    #[serde(default)]
    error: Section<ErrorFrame>,
}

/// One response frame of the route: the host answered and the call
/// succeeded, the host answered and refused, or the call never reached the
/// host's dispatch. An answered refusal was dispatched and audited by the
/// host; an unanswered one was not, so the caller audits it.
#[derive(Debug)]
pub(super) enum PluginHostRouteReply {
    AnsweredOk { output: Value },
    AnsweredRefused { error: PluginHostRouteError },
    Unanswered { error: PluginHostRouteError },
}

impl PluginHostRouteReply {
    /// The reply to a call the host dispatched.
    pub(super) fn answered(result: Result<Value, OrbitError>) -> Self {
        match result {
            Ok(output) => Self::AnsweredOk { output },
            Err(error) => Self::AnsweredRefused {
                error: PluginHostRouteError::from(&error),
            },
        }
    }

    /// The reply to a call the host refused before it reached dispatch.
    pub(super) fn unanswered(error: &OrbitError) -> Self {
        Self::Unanswered {
            error: PluginHostRouteError::from(error),
        }
    }

    /// Read one complete response frame body. Anything that is not JSON is an
    /// unanswered refusal; JSON of another shape decodes field by field with
    /// a missing `output` as null and an unreadable error as an execution
    /// failure, and only `answered: true` makes the reply an answer.
    pub(super) fn decode(body: &[u8]) -> Self {
        let Ok(frame) = serde_json::from_slice::<Section<ReplyFrame>>(body) else {
            return Self::Unanswered {
                error: PluginHostRouteError::Execution {
                    message: "the plugin host route answered with something other than JSON"
                        .to_string(),
                },
            };
        };
        let ReplyFrame {
            answered,
            ok,
            output,
            error: Section(error),
        } = frame.0;
        let error = PluginHostRouteError::from(error);
        match (answered, ok) {
            (Some(true), Some(true)) => Self::AnsweredOk {
                output: output.unwrap_or(Value::Null),
            },
            (Some(true), _) => Self::AnsweredRefused { error },
            _ => Self::Unanswered { error },
        }
    }

    /// The response frame body.
    pub(super) fn encode(&self) -> Vec<u8> {
        let envelope = match self {
            Self::AnsweredOk { output } => ReplyEnvelope {
                schema_version: REPLY_SCHEMA_VERSION,
                answered: true,
                ok: Some(true),
                output: Some(output),
                error: None,
            },
            Self::AnsweredRefused { error } => ReplyEnvelope {
                schema_version: REPLY_SCHEMA_VERSION,
                answered: true,
                ok: Some(false),
                output: None,
                error: Some(error),
            },
            Self::Unanswered { error } => ReplyEnvelope {
                schema_version: REPLY_SCHEMA_VERSION,
                answered: false,
                ok: None,
                output: None,
                error: Some(error),
            },
        };
        serde_json::to_vec(&envelope).unwrap_or_else(|error| {
            tracing::warn!(
                target: "orbit.tools.plugin",
                "the plugin host route could not encode a response: {error}"
            );
            Vec::new()
        })
    }
}

/// The wire shape of a reply: `answered`, then `ok` with `output` or `error`
/// for an answered call, or `error` alone for an unanswered one.
#[derive(Serialize)]
struct ReplyEnvelope<'a> {
    schema_version: u64,
    answered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a PluginHostRouteError>,
}

/// One request frame as the host reads it.
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to read requests on"
    )
)]
pub(super) struct RouteRequest {
    pub(super) schema_version: u64,
    pub(super) tool: String,
    pub(super) input: Value,
    /// The `workspace` member when the frame has a readable one: a logical
    /// id, or `None` inside for JSON null. Absent or of another type reads
    /// as no member at all.
    pub(super) workspace: Option<Option<String>>,
    /// Where the caller received the call: `mcp` when the frame says so,
    /// else the command line. A hint for the audit row only.
    pub(super) entry_point: HostRouteEntryPoint,
    /// The caller's key for the call, when the frame carries a string.
    pub(super) key: Option<String>,
}

/// A value of `T` when the JSON has that shape, else absent.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to read requests on"
    )
)]
pub(super) fn parse_request(body: &[u8]) -> Result<RouteRequest, OrbitError> {
    let request: Value = serde_json::from_slice(body).map_err(|error| {
        OrbitError::InvalidInput(format!("plugin host route request is not JSON: {error}"))
    })?;
    let schema_version = request
        .get("schema_version")
        .and_then(Value::as_u64)
        .filter(|version| [RECHECK_SCHEMA_VERSION, CALL_SCHEMA_VERSION].contains(version))
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "plugin host route request must carry schema_version {RECHECK_SCHEMA_VERSION} \
                 (a recheck) or {CALL_SCHEMA_VERSION} (a tool call)"
            ))
        })?;
    let tool = request
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            OrbitError::InvalidInput("plugin host route request must name a `tool`".to_string())
        })?
        .to_string();
    let input = request
        .get("input")
        .filter(|input| input.is_object())
        .cloned()
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "plugin host route request `input` must be a JSON object".to_string(),
            )
        })?;
    let workspace = match request.get("workspace") {
        Some(Value::Null) => Some(None),
        Some(Value::String(workspace)) if !workspace.trim().is_empty() => {
            Some(Some(workspace.clone()))
        }
        _ => None,
    };
    let entry_point = match request.get("entry_point").and_then(Value::as_str) {
        Some("mcp") => HostRouteEntryPoint::Mcp,
        _ => HostRouteEntryPoint::Cli,
    };
    let key = request
        .get("key")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(RouteRequest {
        schema_version,
        tool,
        input,
        workspace,
        entry_point,
        key,
    })
}

/// Whether `key` can name one invocation: 1 to 128 ASCII letters, digits,
/// `-` or `_`. A caller makes one per call it forwards and per invocation it
/// reports; the host stores it as given, so it is held to plain text.
pub fn is_invocation_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= KEY_MAX_BYTES
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The frame the host writes once it has admitted a tool call, before it
/// runs it.
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to accept calls on"
    )
)]
pub(super) fn accepted_frame() -> Vec<u8> {
    serde_json::json!({ "schema_version": CALL_SCHEMA_VERSION, "accepted": true })
        .to_string()
        .into_bytes()
}

/// Whether `body` is the host's `accepted` frame and not a reply.
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to read frames from"
    )
)]
pub(super) fn is_accepted_frame(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|frame| {
        frame.get("accepted").and_then(Value::as_bool) == Some(true)
            && frame.get("answered").is_none()
    })
}

/// Whether `body` is a reply to a call the host dispatched.
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to read frames from"
    )
)]
pub(super) fn is_answered_frame(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|frame| frame.get("answered").and_then(Value::as_bool) == Some(true))
}

/// `body` as a tool call's reply, when it is one: a JSON object that says
/// whether the host answered. Anything else is no frame of this route, and
/// tells a caller nothing about whether its call ran.
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route to read frames from"
    )
)]
pub(super) fn final_reply(body: &[u8]) -> Option<PluginHostRouteReply> {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|frame| frame.get("answered").is_some_and(Value::is_boolean))
        .then(|| PluginHostRouteReply::decode(body))
}
