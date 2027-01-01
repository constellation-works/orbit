//! Tool-boundary adapter for the distributed drain's owner surface.
//!
//! Every authority fact these handlers use comes from the trusted session
//! envelope the transport built, never from the tool payload: a caller cannot
//! name a machine to borrow its capabilities, and the MCP server and
//! `orbit tool run` reach the same application entry points, so the two
//! surfaces cannot drift into different lifecycle checks.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::drain::{CLAIM_OBSERVE_SWEEP_CLOCK_HINT, DrainVerb};
use orbit_common::governance::operation::{OperationInput, OperationVerb};
use orbit_store::contract::{
    AdmissionRequest, ClaimAttribution, ClaimMutation, ClaimMutationResult, LateLeafReport,
    LeafInvocationReport, PROVIDER_DEFAULT_REPORTED_EFFORT,
};
use orbit_types::tool::ToolSessionContext;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::exec::Operation;
use crate::app::run::Command;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::distributed::drain_probe;
use crate::unit::distributed::inspect_distributed_claims;
use crate::unit::distributed::lookup_admission_receipt;
use crate::unit::distributed::serve_claim_bind;
use crate::unit::distributed::serve_claim_effort_with_crew;
use crate::unit::distributed::serve_claim_observe;
use crate::unit::distributed::serve_claim_settle;
use crate::unit::distributed::serve_task_pull;
use crate::unit::distributed::{ClaimSelection, DeclaredCallerContract};

#[derive(Serialize)]
struct ClaimSettlementResponse {
    #[serde(flatten)]
    result: ClaimMutationResult,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dropped_invocations: Vec<DroppedInvocation>,
}

#[derive(Serialize)]
struct DroppedInvocation {
    index: usize,
    kind: &'static str,
    field: &'static str,
}

#[derive(Default)]
struct SettlementInvocations {
    reports: Vec<LeafInvocationReport>,
    dropped: Vec<DroppedInvocation>,
}

/// The run command for one drain operation of the owner surface.
pub(crate) fn tool<'a>(
    session: &'a ToolSessionContext,
    verb: DrainVerb,
    input: Value,
) -> Command<'a, Value> {
    Command::new(Operation::of(verb, &input), move |core| {
        dispatch(core.run()?, session, verb, input)
    })
}

/// Run a drain operation. Compatibility precedes validation, including for
/// in-process host callers that did not enter through the generic tool.
fn dispatch(
    runtime: &Run,
    session: &ToolSessionContext,
    verb: DrainVerb,
    mut input: Value,
) -> Result<Value, OrbitError> {
    prepare_input(verb, &mut input)?;
    let input = verb.spec().parse_input(input)?;
    match verb {
        DrainVerb::Probe => probe(runtime, session, &input),
        DrainVerb::ReceiptLookup => receipt_lookup(runtime.stored(), session, &input),
        DrainVerb::Pull => pull(runtime, session, &input),
        DrainVerb::ClaimBind => claim_bind(runtime.host(), session, &input),
        DrainVerb::ClaimSettle => claim_settle(runtime, session, &input),
        DrainVerb::Claims => claims(runtime.stored(), &input),
        DrainVerb::ClaimEffort => claim_effort(runtime.stored(), session, &input),
        DrainVerb::ClaimObserve => claim_observe(runtime.stored(), session, &input),
    }
}

/// A changed build's fingerprint wins over new or malformed wire fields.
pub(crate) fn prepare_input(verb: DrainVerb, input: &mut Value) -> Result<(), OrbitError> {
    match verb {
        DrainVerb::Pull => {
            if let Some(caller) = input.get("caller_fingerprint").and_then(Value::as_str)
                && caller != orbit_store::contract::distributed_drain_protocol_fingerprint()
            {
                return Err(OrbitError::ProtocolSkew(format!(
                    "caller fingerprint {caller}; owner fingerprint {}",
                    orbit_store::contract::distributed_drain_protocol_fingerprint(),
                )));
            }
            // The shipped schema asks new callers to send this diagnostic,
            // but historical requests rely on AdmissionRequest's serde default.
            // Preserve that input contract before enforcing schema requiredness.
            if let Some(object) = input.as_object_mut() {
                object
                    .entry("caller_before_pr")
                    .or_insert(Value::Bool(false));
            }
            Ok(())
        }
        DrainVerb::Probe
        | DrainVerb::ReceiptLookup
        | DrainVerb::ClaimBind
        | DrainVerb::ClaimSettle
        | DrainVerb::ClaimEffort
        | DrainVerb::ClaimObserve
        | DrainVerb::Claims => Ok(()),
    }
}

fn probe(
    runtime: &Run,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let value = input.as_value();
    let declared = DeclaredCallerContract {
        caller_version: optional_string(value, "caller_version"),
        caller_schema: optional_u32(value, "caller_schema")?,
        caller_fingerprint: value
            .get("caller_fingerprint")
            .and_then(Value::as_str)
            .map(str::to_owned),
        caller_before_pr: input.optional_bool("caller_before_pr")?,
    };
    let report = drain_probe(runtime, session, &declared)?;
    serde_json::to_value(report).map_err(|error| OrbitError::Store(error.to_string()))
}

fn receipt_lookup(
    runtime: &Stored,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    let request_id = orbit_tools::require_str(input, "request_id")?;
    let lookup_schema = optional_u32(input, "lookup_schema")?
        .unwrap_or(orbit_store::contract::ADMISSION_RECEIPT_LOOKUP_SCHEMA);
    let machine_id = optional_string(input, "machine_id");
    let lookup = lookup_admission_receipt(
        runtime,
        session,
        &request_id,
        machine_id.as_deref(),
        lookup_schema,
    )?;
    serde_json::to_value(lookup).map_err(|error| OrbitError::Store(error.to_string()))
}

/// `orbit.task.pull`. The request is the caller's durable admission request,
/// parsed whole so the owner's replay comparison sees exactly what was sent.
fn pull(
    runtime: &Run,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    // The allowed keys come from the actual request type, so a new field
    // cannot be fingerprinted but silently dropped by a parallel field list.
    let schema = orbit_store::contract::admission_request_schema();
    let properties = schema["properties"]
        .as_object()
        .ok_or_else(|| OrbitError::Store("pull request schema has no properties".into()))?;
    let request: AdmissionRequest = parse_fields(
        input,
        &properties.keys().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let response = serve_task_pull(runtime, session, &request)?;
    serde_json::to_value(response).map_err(|error| OrbitError::Store(error.to_string()))
}

/// `orbit.drain.claim.bind`.
fn claim_bind(
    runtime: &Host,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    let claim_id = orbit_tools::require_str(input, "claim_id")?;
    let run_id = orbit_tools::require_str(input, "run_id")?;
    let ship = parse_field(input, "ship")?;
    let result = serve_claim_bind(runtime, session, &claim_id, &run_id, ship)?;
    serde_json::to_value(result).map_err(|error| OrbitError::Store(error.to_string()))
}

/// `orbit.drain.claim.settle`.
fn claim_settle(
    runtime: &Run,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    let claim_id = orbit_tools::require_str(input, "claim_id")?;
    let run_id = optional_string(input, "run_id");
    let settlement: ClaimMutation = parse_field(input, "settlement")?;
    let SettlementInvocations { reports, dropped } = settlement_invocations(input)?;
    let attribution = ClaimAttribution {
        crew: optional_string(input, "crew"),
        crew_model: optional_string(input, "crew_model"),
        branch: optional_string(input, "branch"),
        worktree_path: optional_string(input, "worktree_path"),
        reasoning_effort: reported_effort(input),
        invocations: reports,
    };
    let result = serve_claim_settle(
        runtime,
        session,
        &claim_id,
        run_id.as_deref(),
        settlement,
        attribution,
    )?;
    for entry in &dropped {
        tracing::warn!(
            index = entry.index,
            kind = entry.kind,
            field = entry.field,
            "dropped follower invocation from claim settlement"
        );
    }
    serde_json::to_value(ClaimSettlementResponse {
        result,
        dropped_invocations: dropped,
    })
    .map_err(|error| OrbitError::Store(error.to_string()))
}

fn settlement_invocations(input: &Value) -> Result<SettlementInvocations, OrbitError> {
    let mut invocations = SettlementInvocations::default();
    let entries = match input.get("invocations") {
        None | Some(Value::Null) => return Ok(invocations),
        Some(Value::Array(entries)) => entries,
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "`invocations` must be an array of objects".into(),
            ));
        }
    };
    for (index, entry) in entries.iter().enumerate() {
        // Serde errors can echo a raw follower value. Use fixed diagnostics.
        let (kind, field) = match LeafInvocationReport::deserialize(entry) {
            Ok(report) => match report.invalid_invocation_field() {
                Some(field) => ("invalid_field", field),
                None => {
                    invocations.reports.push(report);
                    continue;
                }
            },
            Err(_) => ("unreadable_entry", "invocations"),
        };
        invocations
            .dropped
            .push(DroppedInvocation { index, kind, field });
    }
    Ok(invocations)
}

/// `orbit.drain.claim.effort`: a follower's late report of a settled leaf's
/// effort [ORB-24115] and model [ORB-24150].
fn claim_effort(
    runtime: &Stored,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    let claim_id = orbit_tools::require_str(input, "claim_id")?;
    let run_id = orbit_tools::require_str(input, "run_id")?;
    let effort = reported_effort(input).ok_or_else(|| {
        OrbitError::InvalidInput("`reasoning_effort` is required and must not be empty".into())
    })?;
    let crew = optional_string(input, "crew");
    let model = input
        .get("crew_model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let invocations = optional_invocations(input)?;
    let result = serve_claim_effort_with_crew(
        runtime,
        session,
        &claim_id,
        &run_id,
        LateLeafReport {
            effort,
            crew,
            model,
            invocations,
        },
    )?;
    serde_json::to_value(result).map_err(|error| OrbitError::Store(error.to_string()))
}

/// `orbit.drain.claim.observe`: the executing machine's report of a live leaf.
fn claim_observe(
    runtime: &Stored,
    session: &ToolSessionContext,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    let input = input.as_value();
    let claim_id = require_observe_field(input, "claim_id")?;
    let run_id = require_observe_field(input, "run_id")?;
    let memory_stalled_since = input
        .get("memory_stalled_since")
        .filter(|value| !value.is_null())
        .map(|_| parse_field::<DateTime<Utc>>(input, "memory_stalled_since"))
        .transpose()?;
    let result = serve_claim_observe(runtime, session, &claim_id, &run_id, memory_stalled_since)?;
    serde_json::to_value(result).map_err(|error| OrbitError::Store(error.to_string()))
}

fn require_observe_field(input: &Value, key: &str) -> Result<String, OrbitError> {
    // Mirror the spec-layer hint so blank strings and direct calls refuse the same way.
    orbit_tools::require_str(input, key).map_err(|_| {
        OrbitError::InvalidInput(format!("missing `{key}`: {CLAIM_OBSERVE_SWEEP_CLOCK_HINT}"))
    })
}

fn parse_field<T: serde::de::DeserializeOwned>(input: &Value, key: &str) -> Result<T, OrbitError> {
    let value = input
        .get(key)
        .cloned()
        .ok_or_else(|| OrbitError::InvalidInput(format!("`{key}` is required")))?;
    serde_json::from_value(value)
        .map_err(|error| OrbitError::InvalidInput(format!("`{key}`: {error}")))
}

/// Deserialize the named fields together as one value, ignoring the routing
/// and attribution envelope fields every tool accepts.
fn parse_fields<T: serde::de::DeserializeOwned>(
    input: &Value,
    keys: &[&str],
) -> Result<T, OrbitError> {
    let object: serde_json::Map<String, Value> = keys
        .iter()
        .filter_map(|key| {
            input
                .get(*key)
                .map(|value| ((*key).to_string(), value.clone()))
        })
        .collect();
    serde_json::from_value(Value::Object(object))
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))
}

/// `orbit.drain.claims`: every claim, or the ones `task_id` and `state` select.
fn claims(runtime: &Stored, input: &OperationInput) -> Result<Value, OrbitError> {
    let selection = ClaimSelection::parse(
        input.optional_string("task_id")?.as_deref(),
        input.optional_string("state")?.as_deref(),
    )?;
    Ok(Value::Array(inspect_distributed_claims(
        runtime, &selection,
    )?))
}

fn optional_invocations(input: &Value) -> Result<Vec<LeafInvocationReport>, OrbitError> {
    match input.get("invocations") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| OrbitError::InvalidInput(format!("`invocations`: {error}"))),
    }
}

fn optional_string(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// The leaf's reported reasoning effort in the scorecards' encoding: absent
/// when the key is (unknown, as an older follower sends), `Some(None)` for
/// [`PROVIDER_DEFAULT_REPORTED_EFFORT`] (the tool input drops a `null`, so the
/// provider default travels by name), else the trimmed wire name.
/// Attribution only: an empty value reports nothing rather than refusing the
/// settlement.
fn reported_effort(input: &Value) -> Option<Option<String>> {
    let name = optional_string(input, "reasoning_effort")?;
    Some((name != PROVIDER_DEFAULT_REPORTED_EFFORT).then_some(name))
}

/// A malformed version field is invalid input, not a compatibility comparison.
fn optional_u32(input: &Value, key: &str) -> Result<Option<u32>, OrbitError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(Some)
            .ok_or_else(|| invalid_version_field(key)),
        Some(Value::String(raw)) => raw
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| invalid_version_field(key)),
        Some(_) => Err(invalid_version_field(key)),
    }
}

fn invalid_version_field(key: &str) -> OrbitError {
    OrbitError::InvalidInput(format!("`{key}` must be a non-negative integer version"))
}
