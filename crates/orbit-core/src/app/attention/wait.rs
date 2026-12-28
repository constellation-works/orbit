//! Blocking wait on an attention delta for a shell caller.
//!
//! The wait polls the same derivation the MCP read uses, through a session
//! minted grant ([`super::wait_grant`]), and returns on the first of: a
//! non-empty delta, a changed `degraded` set, or the deadline. It spends no
//! model turn while nothing changes. A source it cannot read is never
//! reported as clean: the timeout answer carries the current `degraded`
//! entries, and a read that failed to the deadline is its own outcome.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::parse_duration_seconds;
use orbit_tools::ToolContext;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

use super::wait_grant::AttentionWaitScope;
use crate::Core;
use crate::app::tool_call::ToolInvocationPort;

/// Default and minimum gap between polls, in seconds.
const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 15;

const MIN_POLL_INTERVAL_SECONDS: u64 = 5;

/// Longest a single wait may run, in seconds.
const MAX_WAIT_SECONDS: u64 = 24 * 3600;

/// Why an attention wait returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionWaitStatus {
    /// The delta since the cursor is non-empty.
    Changed,
    /// The delta is empty but the `degraded` set differs from the first read.
    DegradedChanged,
    /// The deadline passed with an empty delta and an unchanged `degraded` set.
    /// The answer still lists whatever was degraded.
    TimedOut,
    /// The last read started before the deadline failed, so the current state is unknown.
    /// Earlier reads may have succeeded.
    Unreadable,
}

/// The result of one wait.
#[derive(Debug, Clone)]
pub struct AttentionWaitOutcome {
    /// Why the wait returned.
    pub status: AttentionWaitStatus,
    /// The newest attention envelope, absent for [`AttentionWaitStatus::Unreadable`].
    pub response: Option<Value>,
    /// The last read error, set for [`AttentionWaitStatus::Unreadable`].
    pub error: Option<String>,
    /// Whole seconds the wait ran.
    pub waited_seconds: u64,
}

type DegradedKey = (String, String, String, String);

/// The identity of the degraded entries, sorted so a repeated identity counts.
///
/// An entry is its scope, kind, code and optional stable `subject` identity
/// (such as a workflow key when `ci_red` degrades per workflow), ignoring
/// free-text diagnostic messages.
fn degraded_signature(response: &Value) -> Vec<DegradedKey> {
    let mut signature: Vec<DegradedKey> = response["degraded"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["scope"].as_str().unwrap_or_default().to_owned(),
                entry["kind"].as_str().unwrap_or_default().to_owned(),
                entry["code"].as_str().unwrap_or_default().to_owned(),
                entry["subject"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    signature.sort();
    signature
}

/// Wait for the attention delta since `input.since` to become non-empty or
/// for its `degraded` set to change, for at most `timeout`.
///
/// `read` performs one attention read for an input. `input` is an
/// `orbit.attention` input with a required `since` cursor and the ordinary
/// filters. A refused read or invalid input is an error at once; only
/// transient read failures are retried until the deadline.
fn wait_for_attention_delta(
    mut input: Value,
    timeout: &str,
    interval: Option<&str>,
    read: &mut dyn FnMut(Value) -> Result<Value, OrbitError>,
) -> Result<AttentionWaitOutcome, OrbitError> {
    if input["since"]
        .as_str()
        .is_none_or(|since| since.trim().is_empty())
    {
        return Err(OrbitError::InvalidInput(
            "attention wait needs --since <cursor.next from a previous read>".into(),
        ));
    }
    let timeout_seconds = parse_duration_seconds(timeout)?.clamp(1, MAX_WAIT_SECONDS);
    let interval_seconds = match interval {
        Some(raw) => parse_duration_seconds(raw)?.max(MIN_POLL_INTERVAL_SECONDS),
        None => DEFAULT_POLL_INTERVAL_SECONDS,
    };
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout_seconds);
    let mut baseline: Option<Vec<DegradedKey>> = None;
    let mut last: Option<Value> = None;
    let mut last_error: Option<String>;
    loop {
        match read(input.clone()) {
            Ok(response) => {
                last_error = None;
                let has_items = response["items"].as_array().is_some_and(|i| !i.is_empty());
                let signature = degraded_signature(&response);
                let status = if has_items {
                    Some(AttentionWaitStatus::Changed)
                } else if baseline.as_ref().is_some_and(|seen| *seen != signature) {
                    Some(AttentionWaitStatus::DegradedChanged)
                } else {
                    None
                };
                baseline.get_or_insert(signature);
                if let Some(next) = response["cursor"]["next"].as_str() {
                    input["since"] = Value::String(next.to_owned());
                }
                if let Some(status) = status {
                    return Ok(AttentionWaitOutcome {
                        status,
                        response: Some(response),
                        error: None,
                        waited_seconds: started.elapsed().as_secs(),
                    });
                }
                last = Some(response);
            }
            Err(error @ (OrbitError::CapabilityDenied(_) | OrbitError::InvalidInput(_))) => {
                return Err(error);
            }
            Err(error) => last_error = Some(error.to_string()),
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_secs(interval_seconds).min(deadline - now));
        // A sleep cut short by the deadline ends the wait: no poll starts
        // once it has passed.
        if Instant::now() >= deadline {
            break;
        }
    }
    let waited_seconds = started.elapsed().as_secs();
    // The newest read decides: a failing last read must not hide behind an
    // earlier good one.
    Ok(match (last, last_error) {
        (Some(response), None) => AttentionWaitOutcome {
            status: AttentionWaitStatus::TimedOut,
            response: Some(response),
            error: None,
            waited_seconds,
        },
        (_, error) => AttentionWaitOutcome {
            status: AttentionWaitStatus::Unreadable,
            response: None,
            error: error.or_else(|| Some("attention could not be read".into())),
            waited_seconds,
        },
    })
}

/// Wait for an attention delta on behalf of a shell that presents a wait
/// grant minted by a session.
///
/// Every poll re-redeems the grant, so an expiry mid-wait ends it, and runs
/// as an agent-capability session limited to the grant's workspaces:
/// runtime kinds and host health stay `degraded` as for any agent, and the
/// whole-host, cross-host and grant-minting inputs are refused. A token
/// that is missing, unknown or expired is `capability_denied`, never read
/// as clean.
pub fn wait_with_grant(
    core: &Core,
    token: &str,
    input: Value,
    timeout: &str,
    interval: Option<&str>,
) -> Result<AttentionWaitOutcome, OrbitError> {
    let runtime = core.run()?;
    wait_within_grant(
        &runtime.base().global_root(),
        token,
        input,
        timeout,
        interval,
        &mut |input, session_context| {
            ToolInvocationPort::run_tool_with_context(
                runtime,
                "orbit.attention",
                input,
                ToolContext {
                    session_context,
                    ..Default::default()
                },
            )
        },
    )
}

/// [`wait_with_grant`] with a chosen workspace read deadline, so a test can
/// stall a read without waiting out the production one.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn wait_with_workspace_timeout_for_test(
    core: &Core,
    token: &str,
    input: Value,
    timeout: &str,
    workspace_read_timeout: Duration,
) -> Result<AttentionWaitOutcome, OrbitError> {
    let runtime = core.run()?;
    wait_within_grant(
        &runtime.base().global_root(),
        token,
        input,
        timeout,
        None,
        &mut |input, session_context| {
            super::query::query_with_workspace_timeout_for_test(
                runtime.clone(),
                input,
                &session_context,
                workspace_read_timeout,
            )
        },
    )
}

/// The wait with every `read` held inside the grant `token` names.
fn wait_within_grant(
    global_root: &Path,
    token: &str,
    input: Value,
    timeout: &str,
    interval: Option<&str>,
    read: &mut dyn FnMut(Value, ToolSessionContext) -> Result<Value, OrbitError>,
) -> Result<AttentionWaitOutcome, OrbitError> {
    wait_for_attention_delta(input, timeout, interval, &mut |input| {
        let scope = AttentionWaitScope::redeem(global_root, token)?;
        scope.check_input(&input)?;
        let session_context = ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into(),
            ..ToolSessionContext::default()
        };
        let response = read(input, session_context)?;
        scope.check_response(&response)?;
        Ok(response)
    })
}
