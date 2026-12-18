//! Host-side state for a bound plugin invocation's pre-commit recheck callback.
//!
//! A bound plugin call delivers a snapshot in `context.binding` with a fresh
//! host-minted `invocation_id`. Before committing an external effect, the
//! backend may send [`RUN_BINDING_RECHECK_CALLBACK`] over the authenticated
//! host route (`PLUGIN_HOST_ROUTE_FD`) carrying only that `invocation_id`.
//!
//! The host never looks up a run, binding or operation by caller-supplied ID:
//! it matches the presented `invocation_id` in constant time against this
//! route's single active [`BoundRunInvocation`], atomically consumes the
//! invocation's one-shot recheck slot to refuse replays, and re-evaluates the
//! original operation on its issuing owner.

use orbit_common::OrbitError;
use orbit_common::security::token::constant_time_eq;
use orbit_types::workflow::{
    BoundRunInvocation, RunBindingRecheckDecision, RunBindingRecheckReason,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

/// Host-route callback name for a bound plugin's pre-commit authorization
/// recheck. Not a registered agent tool and requires no `orbit_tools` grant.
pub(crate) const RUN_BINDING_RECHECK_CALLBACK: &str = "orbit.run_binding.recheck";

/// Maximum accepted length of a presented `invocation_id`.
const MAX_INVOCATION_ID_BYTES: usize = 256;

/// Cap on prior invocation ids remembered on one long-lived route (MCP) so
/// replay detection stays bounded in memory.
const MAX_REMEMBERED_INVOCATIONS: usize = 256;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecheckRequestInput {
    invocation_id: String,
}

#[derive(Debug)]
struct ActiveBoundInvocation {
    invocation: BoundRunInvocation,
    consumed: bool,
}

/// Outcome of claiming this route's single-use pre-commit recheck slot.
pub(super) enum RecheckClaim {
    /// Slot claimed atomically; caller must evaluate `invocation` on the
    /// issuing owner without holding the slot mutex.
    Evaluate(Box<BoundRunInvocation>),
    /// Refused immediately before touching owner state.
    Refuse(RunBindingRecheckReason),
}

/// Per-route state binding one `HostRoute` to the currently active bound plugin
/// invocation (if any) and remembering consumed or ended invocation ids.
#[derive(Debug, Default)]
pub(super) struct BoundInvocationSlot {
    ever_bound: bool,
    active: Option<ActiveBoundInvocation>,
    consumed_ids: VecDeque<String>,
    ended_ids: VecDeque<String>,
}

impl BoundInvocationSlot {
    /// A route opened solely for non-binding callbacks (e.g. decision channel).
    pub(super) fn unbound() -> Self {
        Self::default()
    }

    /// A route opened for a bound plugin session (`Some` for per-call `exec`,
    /// `None` for long-lived `mcp` whose calls arm/disarm via [`BoundInvocationGuard`]).
    pub(super) fn bound(initial: Option<BoundRunInvocation>) -> Self {
        Self {
            ever_bound: true,
            active: initial.map(|invocation| ActiveBoundInvocation {
                invocation,
                consumed: false,
            }),
            consumed_ids: VecDeque::new(),
            ended_ids: VecDeque::new(),
        }
    }

    /// Arm one active bound invocation for the duration of a call.
    pub(super) fn arm(&mut self, invocation: BoundRunInvocation) {
        self.end_active();
        self.ever_bound = true;
        self.active = Some(ActiveBoundInvocation {
            invocation,
            consumed: false,
        });
    }

    /// Mark the active invocation matching `invocation_id` as ended.
    pub(super) fn end_invocation(&mut self, invocation_id: &str) {
        if self.active.as_ref().is_some_and(|active| {
            constant_time_eq(
                active.invocation.invocation_id.as_bytes(),
                invocation_id.as_bytes(),
            )
        }) {
            self.end_active();
        }
    }

    /// Mark whatever invocation is currently active as ended.
    pub(super) fn end_active(&mut self) {
        if let Some(active) = self.active.take()
            && !active.consumed
        {
            remember(&mut self.ended_ids, active.invocation.invocation_id);
        }
    }

    /// Atomically claim the single-use pre-commit recheck for `provided_id`.
    pub(super) fn claim(&mut self, provided_id: &str, session_plugin: &str) -> RecheckClaim {
        if !self.ever_bound {
            return RecheckClaim::Refuse(RunBindingRecheckReason::Revoked);
        }
        if contains_constant_time(&self.consumed_ids, provided_id) {
            return RecheckClaim::Refuse(RunBindingRecheckReason::Replayed);
        }
        match &mut self.active {
            Some(active) => {
                if constant_time_eq(
                    provided_id.as_bytes(),
                    active.invocation.invocation_id.as_bytes(),
                ) {
                    if active.consumed {
                        return RecheckClaim::Refuse(RunBindingRecheckReason::Replayed);
                    }
                    if active.invocation.plugin != session_plugin {
                        return RecheckClaim::Refuse(RunBindingRecheckReason::Changed);
                    }
                    active.consumed = true;
                    remember(
                        &mut self.consumed_ids,
                        active.invocation.invocation_id.clone(),
                    );
                    RecheckClaim::Evaluate(Box::new(active.invocation.clone()))
                } else if contains_constant_time(&self.ended_ids, provided_id) {
                    RecheckClaim::Refuse(RunBindingRecheckReason::Replayed)
                } else {
                    RecheckClaim::Refuse(RunBindingRecheckReason::Changed)
                }
            }
            None => RecheckClaim::Refuse(RunBindingRecheckReason::Ended),
        }
    }
}

/// RAII guard that keeps a bound invocation armed on a long-lived session's
/// host route only while its `tools/call` is in flight, marking it ended as
/// soon as the call returns or unwinds.
#[derive(Debug)]
pub(crate) struct BoundInvocationGuard {
    slot: Arc<Mutex<BoundInvocationSlot>>,
    invocation_id: String,
}

impl BoundInvocationGuard {
    pub(super) fn arm(
        slot: Arc<Mutex<BoundInvocationSlot>>,
        invocation: BoundRunInvocation,
    ) -> Self {
        let invocation_id = invocation.invocation_id.clone();
        slot.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .arm(invocation);
        Self {
            slot,
            invocation_id,
        }
    }
}

impl Drop for BoundInvocationGuard {
    fn drop(&mut self) {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .end_invocation(&self.invocation_id);
    }
}

/// Strictly validate the recheck request `input`: exactly one non-empty
/// `invocation_id` string, rejecting any caller-supplied run, binding, actor,
/// workspace or operation fields.
pub(super) fn parse_recheck_input(input: Value) -> Result<String, OrbitError> {
    let parsed: RecheckRequestInput = serde_json::from_value(input).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "{RUN_BINDING_RECHECK_CALLBACK} accepts only {{\"invocation_id\": \"<id>\"}}: {error}"
        ))
    })?;
    let id = parsed.invocation_id;
    if id.is_empty()
        || id.trim() != id
        || id.len() > MAX_INVOCATION_ID_BYTES
        || id.chars().any(char::is_control)
    {
        return Err(OrbitError::InvalidInput(format!(
            "{RUN_BINDING_RECHECK_CALLBACK} requires a non-empty host-minted invocation_id"
        )));
    }
    Ok(id)
}

/// Encode `decision` into the narrow JSON output object (`{verdict, reason}`).
pub(super) fn decision_output(decision: RunBindingRecheckDecision) -> Value {
    serde_json::to_value(decision).unwrap_or_else(|_| {
        serde_json::json!({
            "verdict": "refuse",
            "reason": "unreachable",
        })
    })
}

/// Decode a host-route reply output into a [`RunBindingRecheckDecision`],
/// failing closed as `unreachable` for any malformed or inconsistent payload.
pub(super) fn decode_decision_output(output: Value) -> RunBindingRecheckDecision {
    match serde_json::from_value::<RunBindingRecheckDecision>(output) {
        Ok(decision) => {
            // Defense in depth: only `allow` + `current` is an allow verdict.
            if decision.verdict == orbit_types::workflow::RunBindingRecheckVerdict::Allow
                && decision.reason != RunBindingRecheckReason::Current
            {
                RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable)
            } else {
                decision
            }
        }
        Err(_) => RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable),
    }
}

fn contains_constant_time(entries: &VecDeque<String>, candidate: &str) -> bool {
    let mut found = false;
    for entry in entries {
        found |= constant_time_eq(entry.as_bytes(), candidate.as_bytes());
    }
    found
}

fn remember(entries: &mut VecDeque<String>, id: String) {
    if contains_constant_time(entries, &id) {
        return;
    }
    if entries.len() >= MAX_REMEMBERED_INVOCATIONS {
        entries.pop_front();
    }
    entries.push_back(id);
}
