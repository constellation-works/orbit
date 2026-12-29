//! The read-only admission probe, receipt reconciliation and claim listing.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_store::contract::{
    ADMISSION_RECEIPT_LOOKUP_SCHEMA, AdmissionLookup, AdmissionShipContract,
    DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
};
use orbit_types::task::is_valid_orb_task_id;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde::Serialize;

use super::contract::{
    DeclaredCallerContract, is_remote, owner_binary_version, session_machine_id, trusted_identity,
};
use crate::app::review::{
    ClaimInspectionProfile, DistributedClaimState, OwnerClaimRead, ReviewSwitches,
    inspect_owner_claims, raw_claim_json, review_switches,
};
use crate::app::run::local_pull_request_settings;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::authorization::resolved_caller_capabilities;

/// What the owner reports about itself before a follower enables pull.
///
/// Read-only by construction: every field is derived from workspace
/// configuration, the running binary, and the calling session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DrainProbeReport {
    /// Response shape version of the probe itself.
    pub schema_version: u32,
    /// Distributed-drain wire-protocol version this owner speaks.
    pub protocol_schema: u32,
    /// Fingerprint derived from this build's pull request and nested types.
    pub protocol_fingerprint: String,
    pub binary_version: String,
    pub workspace_id: String,
    /// Registered owner machine, absent on a standalone registry that predates
    /// machine identity.
    pub owner_machine_id: Option<String>,
    /// Session facts, for diagnostics. Capabilities are what the destination
    /// resolved for this caller — the set the chokepoint admitted the call on,
    /// which on the CLI comes from the process envelope rather than from the
    /// session; the caller machine is attribution only.
    pub session: DrainProbeSession,
    /// Ship configuration the owner would resolve at admission.
    pub ship: AdmissionShipContract,
    /// The owner's review switches. `review.timing` takes part in admission —
    /// with `before_pr` or `before_landing`, each
    /// claimed PR leaf runs the review the ship contract captures
    /// [ORB-13908] [ORB-14849]; after-landing
    /// review (the `delivery-code-review` auto-task) is reported for context
    /// and never refuses a pull [ORB-13992].
    pub review: ReviewSwitches,
    /// The owner's `workflow.required_validation_commands` and
    /// `review.baseline_commands` [ORB-15622]. Admission captures the same
    /// lists in each receipt; a follower compares them with its own when its
    /// drain starts and warns on a difference. Response-only, so it leaves
    /// the pull fingerprint unchanged.
    pub validation_gates: orbit_types::workflow::ValidationGates,
    /// The `[pr]` settings the owner decides. Admission captures the same in
    /// each receipt; a follower names its own values they override.
    /// Response-only, so it leaves the pull fingerprint unchanged.
    pub pull_request_settings: orbit_types::workflow::PullRequestSettings,
    /// The owner's `pr.required_fields` again, for a follower whose build
    /// reads only this list.
    pub pr_required_fields: Vec<String>,
    /// `true` when the caller would pass the admission ladder now.
    /// Undeclared optional caller fields are unknown and skip only the legs
    /// that compare those fields; owner-resolved ship mode and the owner's
    /// review switches are always evaluated.
    pub admits: bool,
    /// First refusal the shared admission ladder reports, by spec name.
    pub refusal: Option<String>,
    /// Human-readable detail for each mismatch the probe observed.
    pub diagnostics: Vec<String>,
    /// Pinned `false`: a probe is never an admission.
    pub creates_admission_state: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DrainProbeSession {
    pub capabilities: Vec<String>,
    /// Forwarded caller label, or this machine for a local session. Diagnostic.
    pub caller_machine_id: Option<String>,
    pub remote: bool,
}

/// Result of reading an admission receipt.
///
/// Serialized as the existing snake_case response tokens. Unknown response
/// tokens are rejected on deserialization; persisted audit records remain separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionReceiptLookupOutcome {
    Found,
    Expired,
    NotFound,
}

impl AdmissionReceiptLookupOutcome {
    /// The stable response and audit token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Expired => "expired",
            Self::NotFound => "not_found",
        }
    }
}

impl std::fmt::Display for AdmissionReceiptLookupOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outcome of one read-only receipt reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdmissionReceiptLookup {
    /// Lookup schema, versioned independently of admission.
    pub lookup_schema: u32,
    pub request_id: String,
    /// Receipt namespace the lookup read: the original caller machine.
    pub machine_id: String,
    /// `found`, `expired`, or `not_found`.
    pub outcome: AdmissionReceiptLookupOutcome,
    /// The original receipt, byte-for-byte as admission stored it. The input it
    /// records is never rewritten to match the caller's current binary.
    pub receipt: Option<serde_json::Value>,
    /// Current claim phase, separate from the stored receipt.
    pub current_claim: Option<serde_json::Value>,
    /// Pinned `false`: a receipt is historical evidence, not authority.
    pub grants_execution_authority: bool,
    /// Pinned `false`: `not_found` is not proof that an earlier transport
    /// request cannot still arrive, so it never licenses a replacement request
    /// under a new ID.
    pub permits_replacement_request: bool,
    pub guidance: String,
}

/// Which owner claims `orbit.drain.claims` lists: an optional task and a
/// lifecycle state. The default selects every claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimSelection {
    task_id: Option<String>,
    state: DistributedClaimState,
}

impl ClaimSelection {
    /// Parse the tool's optional `task_id` and `state` inputs. A malformed
    /// task id or an unknown state is invalid input; neither widens the
    /// selection to every claim.
    pub fn parse(task_id: Option<&str>, state: Option<&str>) -> Result<Self, OrbitError> {
        let task_id = match task_id {
            None => None,
            Some(id) if is_valid_orb_task_id(id) => Some(id.to_owned()),
            Some(_) => {
                return Err(OrbitError::InvalidInput(
                    "`task_id` must be a task id: an uppercase-letter prefix, `-`, then digits"
                        .into(),
                ));
            }
        };
        let state = match state {
            None | Some("all") => DistributedClaimState::All,
            Some("active") => DistributedClaimState::Active,
            Some("settled") => DistributedClaimState::Settled,
            Some(_) => {
                return Err(OrbitError::InvalidInput(
                    "`state` must be one of `active`, `settled` or `all`".into(),
                ));
            }
        };
        Ok(Self { task_id, state })
    }
}

impl Default for ClaimSelection {
    fn default() -> Self {
        Self {
            task_id: None,
            state: DistributedClaimState::All,
        }
    }
}

/// Inspect owner admission receipt storage without compacting or recovering
/// interrupted task commits. Claim-mutation receipt usage is separate.
pub fn inspect_admission_receipt_storage(
    rt: &Stored,
) -> Result<orbit_store::contract::AdmissionReceiptStorage, OrbitError> {
    super::contract::ensure_distributed_owner_workspace(rt)?;
    rt.stores().tasks().inspect_admission_receipt_storage()
}

/// Serve the read-only admission probe for this workspace.
///
/// Refusal order matches the spec ladder: caller capability first, at the
/// tool chokepoint every surface traverses, then the selector resolved by
/// the surface that opened this runtime, then destination authority (a
/// replica serves no control-plane work), then the store-owned
/// shape/version/mode/policy ladder — which the probe reports rather than
/// raising, because observing a mismatch before admission is the whole
/// point of a preflight.
pub fn drain_probe(
    rt: &Run,
    session: &ToolSessionContext,
    declared: &DeclaredCallerContract,
) -> Result<DrainProbeReport, OrbitError> {
    super::contract::ensure_distributed_owner_workspace(rt.stored())?;
    let fingerprint = orbit_store::contract::distributed_drain_protocol_fingerprint();
    if let Some(caller) = declared.caller_fingerprint.as_deref()
        && caller != fingerprint
    {
        return Err(OrbitError::ProtocolSkew(format!(
            "caller fingerprint {caller}; owner fingerprint {fingerprint}; deploy matching builds on both endpoints and restart their long-lived processes"
        )));
    }
    let ship =
        super::contract::owner_ship_contract_for(rt.host(), session_machine_id(session).as_deref());
    let mut diagnostics = Vec::new();
    let refusal = super::contract::declared_contract_refusal(
        rt.base(),
        session,
        declared,
        &ship,
        &mut diagnostics,
    )?;
    let protocol_fingerprint = fingerprint.to_string();
    let binary_version = owner_binary_version().to_string();
    let workspace_id = rt.base().workspace_id()?;
    let owner_machine_id = super::contract::distributed_owner_machine_id(rt.stored());
    let session = probe_session(rt.base().env(), session);
    let review = review_switches(rt, Utc::now())?;
    let validation_gates = super::contract::owner_validation_gates(rt.base());
    let pull_request_settings = local_pull_request_settings(rt.base());
    let pr_required_fields = pull_request_settings.required_fields.clone();

    Ok(DrainProbeReport {
        schema_version: DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
        protocol_schema: DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
        protocol_fingerprint,
        binary_version,
        workspace_id,
        owner_machine_id,
        session,
        ship,
        review,
        validation_gates,
        pull_request_settings,
        pr_required_fields,
        admits: refusal.is_none(),
        refusal: refusal.map(|refusal| refusal.as_str().to_string()),
        diagnostics,
        creates_admission_state: false,
    })
}

/// Reconcile one admission request identity without touching admission
/// state.
///
/// `requested_machine` names the receipt namespace. A worker session reads
/// its own namespace: the trusted session machine, never a machine named in
/// tool input. An operator session may inspect across attempts, which is
/// the cross-attempt access the design keeps for deliberate recovery — not
/// a revival of the retired cross-caller ACL, because it is decided by the
/// capability the destination serves this session.
pub fn lookup_admission_receipt(
    rt: &Stored,
    session: &ToolSessionContext,
    request_id: &str,
    requested_machine: Option<&str>,
    lookup_schema: u32,
) -> Result<AdmissionReceiptLookup, OrbitError> {
    super::contract::ensure_distributed_owner_workspace(rt)?;
    if lookup_schema != ADMISSION_RECEIPT_LOOKUP_SCHEMA {
        // An incompatible lookup protocol refuses; the remedy is owner
        // claim inspection and deliberate recovery, never a replacement
        // request under a new ID.
        return Err(OrbitError::InvalidInput(format!(
            "version_mismatch: this owner serves receipt lookup schema \
                 {ADMISSION_RECEIPT_LOOKUP_SCHEMA}, not {lookup_schema}; reconcile through owner \
                 claim inspection instead"
        )));
    }
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return Err(OrbitError::InvalidInput("`request_id` is required".into()));
    }
    let session_machine = session_machine_id(session);
    let machine_id = match requested_machine.map(str::trim).filter(|m| !m.is_empty()) {
        None => session_machine.clone().ok_or_else(|| {
            OrbitError::InvalidInput(
                "no trusted caller machine on this session; name the original \
                     caller machine with `machine_id` from an operator session"
                    .into(),
            )
        })?,
        Some(requested) => {
            // Input-dependent, so it cannot be a tool-name-keyed governed
            // row; it asks the shared resolution instead of the session so
            // the answer matches the chokepoint's on every surface.
            if !resolved_caller_capabilities(rt.base().env(), session)
                .contains(&McpCapability::Operator)
                && session_machine.as_deref() != Some(requested)
            {
                return Err(OrbitError::CapabilityRefused(
                    "cross-attempt receipt inspection requires operator capability; a worker \
                         session reads its own receipt namespace. Omit `machine_id` to read it, \
                         or leave it to an operator (their own shell, or a session served by \
                         `orbit mcp serve --operator`)"
                        .into(),
                ));
            }
            requested.to_string()
        }
    };
    let identity = trusted_identity(&machine_id, session, None);
    let lookup = rt
        .stores()
        .tasks()
        .lookup_admission(&identity, request_id)?;
    let (outcome, receipt, current_claim) = match lookup {
        AdmissionLookup::Found {
            receipt,
            current_claim,
        } => (
            AdmissionReceiptLookupOutcome::Found,
            Some(serde_json::to_value(&*receipt).map_err(json_error)?),
            current_claim
                .map(|claim| serde_json::to_value(&*claim))
                .transpose()
                .map_err(json_error)?,
        ),
        AdmissionLookup::Expired => (AdmissionReceiptLookupOutcome::Expired, None, None),
        AdmissionLookup::NotFound => (AdmissionReceiptLookupOutcome::NotFound, None, None),
    };
    Ok(AdmissionReceiptLookup {
        lookup_schema: ADMISSION_RECEIPT_LOOKUP_SCHEMA,
        request_id: request_id.to_string(),
        machine_id,
        outcome,
        receipt,
        current_claim,
        grants_execution_authority: false,
        permits_replacement_request: false,
        guidance: lookup_guidance(outcome).to_string(),
    })
}

/// Owner-side claim listing for inspection and deliberate recovery: the raw
/// owner-inspection profile of the shared owner claim read, narrowed by
/// `selection`. Each claim keeps its raw rendering.
///
/// Age, reservation expiry, and an absent local run are diagnostics, not
/// proof of death: nothing here reclaims, rebinds, or repairs.
pub fn inspect_distributed_claims(
    rt: &Stored,
    selection: &ClaimSelection,
) -> Result<Vec<serde_json::Value>, OrbitError> {
    let profile = ClaimInspectionProfile::RawOwnerInspection {
        task_id: selection.task_id.as_deref(),
        state: selection.state,
    };
    match inspect_owner_claims(rt, profile)? {
        OwnerClaimRead::Owner(claims) => claims.iter().map(raw_claim_json).collect(),
        OwnerClaimRead::Replica(error) => {
            Err(super::contract::distributed_owner_workspace_refusal(
                rt.base().role().replica_owner(),
                error,
            ))
        }
    }
}

fn probe_session(env: &orbit_common::Env, session: &ToolSessionContext) -> DrainProbeSession {
    DrainProbeSession {
        capabilities: resolved_caller_capabilities(env, session)
            .iter()
            .map(ToString::to_string)
            .collect(),
        caller_machine_id: session_machine_id(session),
        remote: is_remote(session),
    }
}

fn lookup_guidance(outcome: AdmissionReceiptLookupOutcome) -> &'static str {
    match outcome {
        AdmissionReceiptLookupOutcome::Found => {
            "Historical evidence only. Launch authority comes from the current claim phase, and a \
             saved ship contract incompatible with this executor is preserved for explicit \
             recovery rather than rewritten."
        }
        AdmissionReceiptLookupOutcome::Expired => {
            "The receipt was compacted to a non-reusable tombstone. Replay returns \
             `request_expired`; it never yields a new task."
        }
        AdmissionReceiptLookupOutcome::NotFound => {
            "`not_found` is not proof that an earlier request cannot still arrive. Retry the \
             original request ID while it remains admissible, or quiesce old sends and reconcile \
             on the owner; do not mint a replacement ID."
        }
    }
}

fn json_error(error: serde_json::Error) -> OrbitError {
    OrbitError::Store(error.to_string())
}
