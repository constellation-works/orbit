use orbit_common::OrbitError;
use orbit_types::telemetry::InvocationTrace;
use orbit_types::tool::ExecutionResult;
use orbit_types::workflow::{AgentResponseEnvelope, AgentRunError};
use serde_json::{Deserializer, Value};

use super::malformed::{
    MalformedEnvelope, matches_malformed_envelope_suffix, starts_like_response_envelope,
};
use super::protocol_schema::{RESPONSE_ENVELOPE_SCHEMA_VERSION, RESPONSE_ENVELOPE_STATUSES};
use super::trace::extract_invocation_trace;
use super::wrapper::wrapper_signals;
use super::{AgentResponseStatus, ResponseParseResult};

/// The one `error.code` an implementer declares to say its authorized work
/// is unfinished and could continue in a fresh invocation [ORB-21837].
pub const IMPLEMENTATION_INCOMPLETE_CODE: &str = "implementation_incomplete";

/// The parser's refusal of an envelope that says `success` and carries `error`.
const SUCCESS_CARRYING_ERROR_VIOLATION: &str = "success status must not carry error object";

/// Most `result.remaining_work` entries a continuation request may carry.
const MAX_REMAINING_WORK_ITEMS: usize = 32;

/// Longest `result.remaining_work` entry, in bytes.
const MAX_REMAINING_WORK_ITEM_BYTES: usize = 2_000;

/// The invariant the [ORB-10449] completion guard is built on. Kept verbatim
/// as the prefix of every missing-envelope diagnostic so the failure stays
/// recognizable while [ORB-10746] appends a cause when one is available.
const MISSING_ENVELOPE_MESSAGE: &str = "stdout does not contain an Orbit response envelope";

/// Suffix JSON parses allowed while searching: the whole-string attempt plus
/// each `{` candidate that is actually deserialized.
const ENVELOPE_DISCOVERY_MAX_PARSE_ATTEMPTS: u32 = 4_096;

/// JSON nodes visited while searching for an envelope or declared failure.
const ENVELOPE_DISCOVERY_MAX_NODES: u32 = 65_536;

const DISCOVERY_LIMIT_PREFIX: &str = "response envelope discovery exceeded a work limit";

// [ORB-10746] `structured_output` first: with `--json-schema` in play it is
// the schema-validated object the provider committed to, and Claude duplicates
// it into `result` only as a JSON-encoded string. `result` is null on several
// terminal paths where `structured_output` still holds the envelope, so probing
// it first is the difference between reading the authoritative field and
// parsing a copy by luck.
const PREFERRED_OBJECT_KEYS: [&str; 9] = [
    "structured_output",
    "result",
    "response",
    "message",
    "messages",
    "content",
    "final",
    "final_message",
    "output",
];

#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredResponseFailure {
    pub status: String,
    pub error: Option<AgentRunError>,
    /// The typed unfinished-work signal, when this declaration is one
    /// [ORB-21837]. See [`IncompleteContinuationRequest`].
    pub continuation: Option<IncompleteContinuationRequest>,
}

/// A declared-failed envelope that asks for an implementation continuation
/// [ORB-21837].
///
/// The signal is narrow and typed, never read from prose: `status` is
/// `"failed"`, `error.code` is exactly [`IMPLEMENTATION_INCOMPLETE_CODE`],
/// `result` is an object with no non-null `blocker`, and
/// `result.remaining_work` is a non-empty, bounded array of non-empty
/// strings. Any other shape, including the code with a missing or malformed
/// `remaining_work`, is an ordinary declared failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteContinuationRequest {
    /// What the implementer says remains, in its words. Advisory: it is
    /// handed to the continuation invocation, never trusted as a result.
    pub remaining_work: Vec<String>,
}

/// JSON documents from one stdout capture.
///
/// CLI post-run handling peeks status, checks the completion envelope, and
/// extracts a result/trace from the same capture. Parsing JSONL once avoids
/// materialising `Vec<Value>` for each helper.
#[derive(Debug)]
pub struct ParsedStdout<'a> {
    raw: &'a str,
    documents: Result<Vec<Value>, String>,
}

impl<'a> ParsedStdout<'a> {
    pub fn parse(stdout: &'a str) -> Self {
        Self {
            raw: stdout,
            documents: parse_json_documents(stdout).map_err(protocol_violation_message),
        }
    }

    pub fn raw(&self) -> &'a str {
        self.raw
    }

    /// Extract telemetry independently of response-envelope validity or exit
    /// alignment. A failed formatting attempt still spent provider tokens.
    /// Invalid JSON yields only the observed duration, never an answer.
    pub fn cli_invocation_trace(&self, duration_ms: u64) -> InvocationTrace {
        match self.json_documents() {
            Ok(documents) => extract_invocation_trace(documents, duration_ms),
            Err(_) => InvocationTrace {
                duration_ms,
                ..Default::default()
            },
        }
    }

    pub fn peek_response_status(&self) -> Option<String> {
        self.discover_candidate()
            .ok()
            .and_then(CandidateDiscovery::into_found)
            .and_then(|candidate| candidate.get("status")?.as_str().map(str::to_owned))
    }

    pub fn peek_declared_response_failure(&self) -> Option<DeclaredResponseFailure> {
        self.discover_candidate()
            .ok()
            .and_then(CandidateDiscovery::into_found)
            .and_then(|candidate| declared_response_failure(&candidate))
    }

    /// The newest response envelope in the capture, unvalidated. For handing a
    /// rejected reply back to its author; it never supplies a step's result.
    pub fn peek_response_envelope(&self) -> Option<Value> {
        self.discover_candidate()
            .ok()
            .and_then(CandidateDiscovery::into_found)
    }

    /// Whether bounded discovery found no valid response envelope (without
    /// exceeding a work limit) and saw a candidate that started as an Orbit
    /// response envelope with invalid JSON.
    pub fn has_malformed_response_envelope(&self) -> bool {
        matches!(
            self.discover_candidate(),
            Ok(CandidateDiscovery::Malformed(_))
        )
    }

    /// Content-blind check that a provider's stdout *terminated with* a well-formed
    /// Orbit response envelope.
    ///
    /// This is the step-completion protocol signal ([ORB-10449]), not a
    /// judgement about the work: it reads only the envelope frame — that a
    /// recognizable complete JSON envelope is present in stdout, that its
    /// `schemaVersion` is supported, and that its `status` is one of the three
    /// protocol tokens. It never reads `result` or `error`, and it does not care
    /// *which* status was declared. An agent that reports `status: "failed"`
    /// completed its invocation contract exactly as much as one that reports
    /// success; an agent that yielded mid-turn emitted no envelope at all.
    ///
    /// Deliberately excludes exit alignment. Exit agreement is a
    /// separate classification the CLI runner already performs, and folding it in
    /// here would make a `status: "failed"` envelope indistinguishable from a
    /// missing one — which is precisely the distinction this predicate exists to
    /// draw.
    pub fn response_envelope_protocol_check(&self) -> Result<(), OrbitError> {
        validate_envelope_frame(&self.response_candidate()?)
    }

    pub fn parse_and_validate(&self, exec_result: &ExecutionResult) -> ResponseParseResult {
        match parse_json_envelope(exec_result, self) {
            Ok(parsed) => Ok(parsed),
            Err(err) if is_discovery_limit_error(&err) => Err(err),
            Err(err) => synthesize_from_parsed(exec_result, self).ok_or(err),
        }
    }

    fn json_documents(&self) -> Result<&[Value], OrbitError> {
        self.documents
            .as_ref()
            .map(Vec::as_slice)
            .map_err(|message| OrbitError::AgentProtocolViolation(message.clone()))
    }

    fn discover_candidate(&self) -> Result<CandidateDiscovery, OrbitError> {
        // A provider may interleave non-protocol chatter with its output — a
        // wrapped tool writing to the same stdout, a warning line — which makes
        // the stream unparseable as a whole even though the agent did terminate
        // properly. Fall back to scanning the raw text so this gate tests for
        // the termination signal, not for the tidiness of the stream around it.
        // Response parsing and status peeking use this same bounded search:
        // only a complete JSON object supplies fields, never surrounding prose.
        // Documents and encoded/prose answers all select newest first.
        let mut budget = Budget::production();
        let mut malformed = None;
        let found = match self.json_documents() {
            Ok(documents) => discover_in_values(
                documents.iter().rev(),
                &mut budget,
                &response_candidate,
                &mut malformed,
            )?,
            Err(_) => {
                discover_in_string(self.raw, &mut budget, &response_candidate, &mut malformed)?
            }
        };
        Ok(match found {
            Some(candidate) => CandidateDiscovery::Found(candidate),
            None => match malformed {
                Some(malformed) => CandidateDiscovery::Malformed(malformed),
                None => CandidateDiscovery::Absent,
            },
        })
    }

    fn response_candidate(&self) -> Result<Value, OrbitError> {
        match self.discover_candidate()? {
            CandidateDiscovery::Found(candidate) => Ok(candidate),
            CandidateDiscovery::Malformed(malformed) => Err(OrbitError::AgentProtocolViolation(
                missing_envelope_message(self, Some(&malformed)),
            )),
            CandidateDiscovery::Absent => Err(OrbitError::AgentProtocolViolation(
                missing_envelope_message(self, None),
            )),
        }
    }
}

/// Caps for one envelope or declared-failure search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EnvelopeDiscoveryBudget {
    max_parse_attempts: u32,
    max_nodes: u32,
}

impl EnvelopeDiscoveryBudget {
    const fn production() -> Self {
        Self {
            max_parse_attempts: ENVELOPE_DISCOVERY_MAX_PARSE_ATTEMPTS,
            max_nodes: ENVELOPE_DISCOVERY_MAX_NODES,
        }
    }
}

/// Parse/traversal accounting for one bounded search.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct EnvelopeDiscoveryStats {
    parse_attempts: u32,
    nodes_visited: u32,
}

struct Budget {
    max_parse_attempts: u32,
    max_nodes: u32,
    stats: EnvelopeDiscoveryStats,
}

impl Budget {
    fn new(limits: EnvelopeDiscoveryBudget) -> Self {
        Self {
            max_parse_attempts: limits.max_parse_attempts,
            max_nodes: limits.max_nodes,
            stats: EnvelopeDiscoveryStats::default(),
        }
    }

    fn production() -> Self {
        Self::new(EnvelopeDiscoveryBudget::production())
    }

    fn visit(&mut self) -> Result<(), OrbitError> {
        self.stats.nodes_visited = self.stats.nodes_visited.saturating_add(1);
        if self.stats.nodes_visited > self.max_nodes {
            Err(discovery_limit_error(
                "traversed nodes",
                self.stats.nodes_visited,
                self.max_nodes,
            ))
        } else {
            Ok(())
        }
    }

    fn parse(&mut self) -> Result<(), OrbitError> {
        self.stats.parse_attempts = self.stats.parse_attempts.saturating_add(1);
        if self.stats.parse_attempts > self.max_parse_attempts {
            Err(discovery_limit_error(
                "parse attempts",
                self.stats.parse_attempts,
                self.max_parse_attempts,
            ))
        } else {
            Ok(())
        }
    }
}

enum CandidateDiscovery {
    Found(Value),
    Malformed(MalformedEnvelope),
    Absent,
}

impl CandidateDiscovery {
    fn into_found(self) -> Option<Value> {
        match self {
            Self::Found(candidate) => Some(candidate),
            Self::Malformed(_) | Self::Absent => None,
        }
    }
}

/// Is `parse_error` exactly the parser's refusal of an envelope that says
/// `success` and carries an `error` object [ORB-22426]?
///
/// Exact equality, so that an error quoting agent text can never match.
pub fn is_success_carrying_error_violation(parse_error: &str) -> bool {
    parse_error
        == OrbitError::AgentProtocolViolation(SUCCESS_CARRYING_ERROR_VIOLATION.to_string())
            .to_string()
}

/// Is `parse_error` the parser's refusal of a capture with no valid envelope
/// (absent or malformed JSON) [ORB-22427]?
///
/// Exact match on either the generic refusal or the closed malformed-envelope
/// diagnostic grammar: a refusal that names an abnormal provider ending, or
/// quotes agent text, is not this one.
pub fn is_missing_envelope_violation(parse_error: &str) -> bool {
    let generic =
        OrbitError::AgentProtocolViolation(MISSING_ENVELOPE_MESSAGE.to_string()).to_string();
    if parse_error == generic {
        return true;
    }
    parse_error
        .strip_prefix(&generic)
        .and_then(|rest| rest.strip_prefix(": "))
        .is_some_and(matches_malformed_envelope_suffix)
}

fn protocol_violation_message(error: OrbitError) -> String {
    match error {
        OrbitError::AgentProtocolViolation(message) => message,
        other => other.to_string(),
    }
}

pub fn is_timeout(exec_result: &ExecutionResult) -> bool {
    exec_result.timed_out
}

/// [ORB-10746] Explain *why* a run ended without an envelope when the
/// provider's own wrapper says the ending was abnormal, or when a terminal
/// candidate began as an Orbit response envelope with invalid JSON.
///
/// A turn-limit or otherwise-errored ending exits 0 with no envelope, exactly
/// like an agent that answered in prose, and used to be indistinguishable from
/// it. This changes only the message: the decision to fail was already made by
/// the caller, and no wrapper signal or malformed candidate can reverse it.
fn missing_envelope_message(
    parsed: &ParsedStdout<'_>,
    malformed: Option<&MalformedEnvelope>,
) -> String {
    if let Some(diagnostic) = parsed
        .json_documents()
        .ok()
        .and_then(|documents| wrapper_signals(documents).terminal_ending_diagnostic())
    {
        return format!("{MISSING_ENVELOPE_MESSAGE}: {diagnostic}");
    }
    if let Some(malformed) = malformed {
        return format!("{MISSING_ENVELOPE_MESSAGE}: {}", malformed.diagnostic());
    }
    MISSING_ENVELOPE_MESSAGE.to_string()
}

fn parse_json_documents(stdout: &str) -> Result<Vec<Value>, OrbitError> {
    let mut documents = Vec::new();
    for item in Deserializer::from_str(stdout).into_iter::<Value>() {
        let value = item.map_err(|error| {
            OrbitError::AgentProtocolViolation(format!("stdout is not valid JSON: {error}"))
        })?;
        documents.push(value);
    }
    if documents.is_empty() {
        return Err(OrbitError::AgentProtocolViolation(
            "stdout does not contain a JSON document".to_string(),
        ));
    }
    Ok(documents)
}

fn validate_exit_alignment(
    exec_result: &ExecutionResult,
    envelope: &AgentResponseEnvelope,
) -> Result<(), OrbitError> {
    let timed_out = is_timeout(exec_result);

    if timed_out && envelope.status != "timeout" {
        return Err(OrbitError::AgentProtocolViolation(
            "timeout process must report status=timeout".to_string(),
        ));
    }

    if timed_out {
        return Ok(());
    }

    let exit_code = exec_result.exit_code.unwrap_or(1);
    if exit_code == 0 && envelope.status != "success" {
        return Err(OrbitError::AgentProtocolViolation(
            "exit_code=0 must report status=success".to_string(),
        ));
    }
    if exit_code != 0 && envelope.status == "success" {
        return Err(OrbitError::AgentProtocolViolation(
            "non-zero exit code cannot report status=success".to_string(),
        ));
    }

    Ok(())
}

fn parse_json_envelope(
    exec_result: &ExecutionResult,
    parsed: &ParsedStdout<'_>,
) -> ResponseParseResult {
    let candidate = parsed.response_candidate()?;
    validate_envelope_frame(&candidate)?;
    let envelope = deserialize_envelope(candidate)?;
    let trace = synthesize_trace_from_parsed(exec_result, parsed);

    // The provider schema does not enforce status/error correlation
    // (protocol_schema.rs): `status` and `error` are independent properties
    // with no conditional branches, so this parser is the layer that enforces
    // it, including for transports that emit no schema-constrained output.
    let state = match envelope.status.as_str() {
        "success" => {
            if envelope.error.is_some() {
                return Err(OrbitError::AgentProtocolViolation(
                    SUCCESS_CARRYING_ERROR_VIOLATION.to_string(),
                ));
            }
            AgentResponseStatus::Success
        }
        "failed" => {
            require_status_error(&envelope, "failed")?;
            AgentResponseStatus::Failed
        }
        "timeout" => {
            require_status_error(&envelope, "timeout")?;
            AgentResponseStatus::Timeout
        }
        other => {
            return Err(OrbitError::AgentProtocolViolation(format!(
                "unknown status: {other}"
            )));
        }
    };

    validate_exit_alignment(exec_result, &envelope)?;
    Ok((envelope, state, trace))
}

fn require_status_error(envelope: &AgentResponseEnvelope, status: &str) -> Result<(), OrbitError> {
    let Some(error) = &envelope.error else {
        return Err(OrbitError::AgentProtocolViolation(format!(
            "{status} status requires error object"
        )));
    };
    if error.code.trim().is_empty() {
        return Err(OrbitError::AgentProtocolViolation(format!(
            "{status} status requires non-empty error.code"
        )));
    }
    if error.message.trim().is_empty() {
        return Err(OrbitError::AgentProtocolViolation(format!(
            "{status} status requires non-empty error.message"
        )));
    }
    Ok(())
}

fn synthesize_from_parsed(
    exec_result: &ExecutionResult,
    parsed: &ParsedStdout<'_>,
) -> Option<(AgentResponseEnvelope, AgentResponseStatus, InvocationTrace)> {
    if is_timeout(exec_result) {
        return Some((
            AgentResponseEnvelope {
                schema_version: 1,
                status: "timeout".to_string(),
                result: None,
                error: Some(AgentRunError {
                    code: "AGENT_TIMEOUT".to_string(),
                    message: "agent timed out".to_string(),
                    details: Value::Null,
                }),
                duration_ms: Some(exec_result.duration_ms),
            },
            AgentResponseStatus::Timeout,
            synthesize_trace_from_parsed(exec_result, parsed),
        ));
    }

    // [ORB-10746] An exit-0 ending the provider itself flagged as abnormal —
    // a turn limit, an errored terminal reason — carries no envelope, so the
    // guard above would have returned `None` and the run would surface only
    // the generic missing-envelope text. Synthesize the failure it plainly is,
    // with the provider's own reason attached.
    //
    // This is the only new synthesis path, and it is failure-only by
    // construction: no combination of `is_error`, `subtype`, `terminal_reason`,
    // exit code, or provider prose can produce a `success` envelope here.
    if let Some(diagnostic) = exit_zero_terminal_failure(exec_result, parsed) {
        return Some(synthesized_failure(
            exec_result,
            parsed,
            "AGENT_TERMINAL_ENDING",
            diagnostic,
        ));
    }

    if exec_result.exit_code.unwrap_or(1) == 0 || !exec_result.stdout.trim().is_empty() {
        return None;
    }

    Some(synthesized_failure(
        exec_result,
        parsed,
        "AGENT_INVOCATION_FAILED",
        synthetic_error_message(exec_result),
    ))
}

fn synthesized_failure(
    exec_result: &ExecutionResult,
    parsed: &ParsedStdout<'_>,
    code: &str,
    message: String,
) -> (AgentResponseEnvelope, AgentResponseStatus, InvocationTrace) {
    (
        AgentResponseEnvelope {
            schema_version: RESPONSE_ENVELOPE_SCHEMA_VERSION,
            status: "failed".to_string(),
            result: None,
            error: Some(AgentRunError {
                code: code.to_string(),
                message,
                details: Value::Null,
            }),
            duration_ms: Some(exec_result.duration_ms),
        },
        AgentResponseStatus::Failed,
        synthesize_trace_from_parsed(exec_result, parsed),
    )
}

/// A clean exit whose wrapper nonetheless reports an abnormal ending, with no
/// envelope anywhere in stdout.
///
/// Requires the absence of an envelope: a real envelope is the authoritative
/// outcome whatever its status, and must never be displaced by a synthesized
/// one — that would let wrapper prose overrule the protocol.
fn exit_zero_terminal_failure(
    exec_result: &ExecutionResult,
    parsed: &ParsedStdout<'_>,
) -> Option<String> {
    if exec_result.exit_code.unwrap_or(1) != 0 {
        return None;
    }
    let documents = parsed.json_documents().ok()?;
    match parsed.discover_candidate() {
        Ok(CandidateDiscovery::Absent | CandidateDiscovery::Malformed(_)) => {}
        Ok(CandidateDiscovery::Found(_)) | Err(_) => return None,
    }
    wrapper_signals(documents).terminal_ending_diagnostic()
}

fn synthesize_trace_from_parsed(
    exec_result: &ExecutionResult,
    parsed: &ParsedStdout<'_>,
) -> InvocationTrace {
    parsed.cli_invocation_trace(exec_result.duration_ms)
}

fn synthetic_error_message(exec_result: &ExecutionResult) -> String {
    let stderr = exec_result.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = exec_result.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    "agent execution failed".to_string()
}

fn discovery_limit_error(what: &str, actual: u32, max: u32) -> OrbitError {
    OrbitError::AgentProtocolViolation(format!(
        "{DISCOVERY_LIMIT_PREFIX}: {what} {actual} > max {max}"
    ))
}

fn is_discovery_limit_error(err: &OrbitError) -> bool {
    match err {
        OrbitError::AgentProtocolViolation(message) => message.starts_with(DISCOVERY_LIMIT_PREFIX),
        _ => false,
    }
}

fn discover_in_values<'a, T, I, F>(
    values: I,
    budget: &mut Budget,
    inspect: &F,
    malformed: &mut Option<MalformedEnvelope>,
) -> Result<Option<T>, OrbitError>
where
    I: IntoIterator<Item = &'a Value>,
    F: Fn(&Value) -> Option<T>,
{
    for value in values {
        if let Some(found) = walk(value, budget, inspect, malformed)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn discover_in_string<T, F>(
    raw: &str,
    budget: &mut Budget,
    inspect: &F,
    malformed: &mut Option<MalformedEnvelope>,
) -> Result<Option<T>, OrbitError>
where
    F: Fn(&Value) -> Option<T>,
{
    walk_string(raw, budget, inspect, malformed)
}

fn walk<T, F>(
    value: &Value,
    budget: &mut Budget,
    inspect: &F,
    malformed: &mut Option<MalformedEnvelope>,
) -> Result<Option<T>, OrbitError>
where
    F: Fn(&Value) -> Option<T>,
{
    budget.visit()?;
    if let Some(found) = inspect(value) {
        return Ok(Some(found));
    }
    match value {
        Value::String(raw) => walk_string(raw, budget, inspect, malformed),
        Value::Array(items) => {
            for item in items.iter().rev() {
                if let Some(found) = walk(item, budget, inspect, malformed)? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        }
        Value::Object(map) => walk_object(map, budget, inspect, malformed),
        _ => Ok(None),
    }
}

fn walk_object<T, F>(
    map: &serde_json::Map<String, Value>,
    budget: &mut Budget,
    inspect: &F,
    malformed: &mut Option<MalformedEnvelope>,
) -> Result<Option<T>, OrbitError>
where
    F: Fn(&Value) -> Option<T>,
{
    for key in PREFERRED_OBJECT_KEYS {
        if let Some(child) = map.get(key)
            && let Some(found) = walk(child, budget, inspect, malformed)?
        {
            return Ok(Some(found));
        }
    }

    for (key, child) in map {
        if PREFERRED_OBJECT_KEYS.contains(&key.as_str()) {
            continue;
        }
        if let Some(found) = walk(child, budget, inspect, malformed)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn walk_string<T, F>(
    raw: &str,
    budget: &mut Budget,
    inspect: &F,
    malformed: &mut Option<MalformedEnvelope>,
) -> Result<Option<T>, OrbitError>
where
    F: Fn(&Value) -> Option<T>,
{
    budget.parse()?;
    let whole_err = match serde_json::from_str::<Value>(raw) {
        Ok(nested) => return walk(&nested, budget, inspect, malformed),
        Err(err) => err,
    };

    // Scan forward to respect JSON container boundaries, then use the same
    // newest-first traversal as stdout documents. Searching backwards for `{`
    // would mistake a nested result or wrapper field for a later document.
    // The shared parse budget bounds this collection; exhaustion must fail
    // before any earlier envelope can become authoritative.
    let mut documents = Vec::new();
    let mut outer_malformed = None;
    let mut local_malformed = None;
    let mut search_from = 0;
    while let Some(rel) = raw[search_from..].find('{') {
        let start = search_from + rel;
        budget.parse()?;
        let slice = &raw[start..];
        let mut stream = Deserializer::from_str(slice).into_iter::<Value>();
        match stream.next() {
            Some(Ok(nested)) => {
                let consumed = stream.byte_offset().max(1);
                documents.push(nested);
                search_from = start + consumed;
            }
            Some(Err(err)) => {
                if starts_like_response_envelope(slice) {
                    if raw[..start].trim().is_empty() && outer_malformed.is_none() {
                        outer_malformed = Some(MalformedEnvelope::from_serde_error(&whole_err));
                    } else {
                        local_malformed = Some(MalformedEnvelope::from_serde_error(&err));
                    }
                }
                search_from = start + 1;
            }
            None => {
                search_from = start + 1;
            }
        }
    }
    let mut nested_malformed = None;
    let found = discover_in_values(
        documents.iter().rev(),
        budget,
        inspect,
        &mut nested_malformed,
    )?;
    if found.is_none() && malformed.is_none() {
        *malformed = outer_malformed.or(local_malformed).or(nested_malformed);
    }
    Ok(found)
}

fn response_candidate(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    // Selection depends only on the frame keys. Invalid field types must be
    // rejected on this candidate, never make discovery return an older answer
    // or descend into a quoted envelope in its result/error payload.
    (object.contains_key("schemaVersion") && object.contains_key("status")).then(|| value.clone())
}

fn validate_envelope_frame(candidate: &Value) -> Result<(), OrbitError> {
    let schema_version = candidate
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            OrbitError::AgentProtocolViolation(
                "schemaVersion must be a non-negative integer".to_string(),
            )
        })?;
    if schema_version != u64::from(RESPONSE_ENVELOPE_SCHEMA_VERSION) {
        return Err(OrbitError::AgentProtocolViolation(format!(
            "unsupported schemaVersion: {schema_version}"
        )));
    }
    let status = candidate
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| OrbitError::AgentProtocolViolation("status must be a string".to_string()))?;
    if !RESPONSE_ENVELOPE_STATUSES.contains(&status) {
        return Err(OrbitError::AgentProtocolViolation(format!(
            "unknown status: {status}"
        )));
    }
    Ok(())
}

fn declared_response_failure(value: &Value) -> Option<DeclaredResponseFailure> {
    let object = value.as_object()?;
    let schema_version = object.get("schemaVersion")?.as_u64()?;
    if schema_version != RESPONSE_ENVELOPE_SCHEMA_VERSION as u64 {
        return None;
    }

    let status = object.get("status")?.as_str()?;
    if !matches!(status, "failed" | "timeout") {
        return None;
    }

    let error = object
        .get("error")
        .and_then(Value::as_object)
        .and_then(|error| {
            let code = error.get("code")?.as_str()?.trim();
            let message = error.get("message")?.as_str()?.trim();
            (!code.is_empty() && !message.is_empty()).then(|| AgentRunError {
                code: code.to_string(),
                message: message.to_string(),
                details: Value::Null,
            })
        });

    let continuation = (status == "failed")
        .then(|| incomplete_continuation_request(object, error.as_ref()))
        .flatten();
    Some(DeclaredResponseFailure {
        status: status.to_string(),
        error,
        continuation,
    })
}

fn incomplete_continuation_request(
    envelope: &serde_json::Map<String, Value>,
    error: Option<&AgentRunError>,
) -> Option<IncompleteContinuationRequest> {
    if error?.code != IMPLEMENTATION_INCOMPLETE_CODE {
        return None;
    }
    let result = envelope.get("result")?.as_object()?;
    // A declared blocker is a legitimate stop, never unfinished work.
    if result
        .get("blocker")
        .is_some_and(|blocker| !blocker.is_null())
    {
        return None;
    }
    let items = result.get("remaining_work")?.as_array()?;
    if items.is_empty() || items.len() > MAX_REMAINING_WORK_ITEMS {
        return None;
    }
    let remaining_work = items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::trim)
                .filter(|item| !item.is_empty() && item.len() <= MAX_REMAINING_WORK_ITEM_BYTES)
                .map(str::to_string)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(IncompleteContinuationRequest { remaining_work })
}

fn deserialize_envelope(mut candidate: Value) -> Result<AgentResponseEnvelope, OrbitError> {
    // [ORB-10770] Claude's constrained decoder, given an untyped `error` and a
    // description that said "null when status is success", emits the JSON
    // *string* `"null"` (`jrun-20260813-0451-3`). `Option<AgentRunError>`
    // cannot accept a string, so the finder used to miss a completed
    // envelope. Treat `"null"` / `""` as absent; JSON null is already `None`
    // via `#[serde(default)]`. This only makes a recognizable frame parse —
    // it does not infer success from wrapper signals.
    if candidate
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(is_absent_error_string)
        && let Some(object) = candidate.as_object_mut()
    {
        object.remove("error");
    }
    serde_json::from_value(candidate).map_err(|error| {
        OrbitError::AgentProtocolViolation(format!("invalid Orbit response envelope: {error}"))
    })
}

fn is_absent_error_string(token: &str) -> bool {
    let trimmed = token.trim();
    trimmed.is_empty() || trimmed == "null"
}
