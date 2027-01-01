use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

use crate::plugin::{PluginProvenance, PluginSecretUpdateStatus};
use crate::telemetry::audit_actor::{CanonicalActor, canonical_actor_for_role_label};
use crate::tool::{McpCapability, McpTransport};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum AuditEventStatus {
    Success,
    Failure,
    Denied,
}

impl Display for AuditEventStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            AuditEventStatus::Success => write!(f, "success"),
            AuditEventStatus::Failure => write!(f, "failure"),
            AuditEventStatus::Denied => write!(f, "denied"),
        }
    }
}

impl FromStr for AuditEventStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "success" => Ok(AuditEventStatus::Success),
            "failure" => Ok(AuditEventStatus::Failure),
            "denied" => Ok(AuditEventStatus::Denied),
            other => Err(format!("unknown audit event status: {other}")),
        }
    }
}

/// What the owner found a call whose outcome Orbit did not observe had done,
/// recorded when the owner settles its unresolved reservation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum AuditOwnerFinding {
    /// The call's change was made.
    Made,
    /// The call's change was not made.
    NotMade,
    /// Part of the call's change was made.
    Partial,
}

impl AuditOwnerFinding {
    /// The wire and column spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            AuditOwnerFinding::Made => "made",
            AuditOwnerFinding::NotMade => "not_made",
            AuditOwnerFinding::Partial => "partial",
        }
    }

    /// The status of the final row this finding writes: only a change found
    /// made in full is a success.
    pub fn status(self) -> AuditEventStatus {
        match self {
            AuditOwnerFinding::Made => AuditEventStatus::Success,
            AuditOwnerFinding::NotMade | AuditOwnerFinding::Partial => AuditEventStatus::Failure,
        }
    }
}

impl Display for AuditOwnerFinding {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AuditOwnerFinding {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "made" => Ok(AuditOwnerFinding::Made),
            "not_made" => Ok(AuditOwnerFinding::NotMade),
            "partial" => Ok(AuditOwnerFinding::Partial),
            other => Err(format!("unknown audit owner finding: {other}")),
        }
    }
}

/// How the owner settled a call Orbit did not see finish: the row carrying
/// it was written by the owner's resolution, not observed by Orbit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditOwnerResolution {
    pub finding: AuditOwnerFinding,
    /// The owner's own account of what they checked.
    pub note: String,
}

/// A comprehensive, persistent audit trail record for a CLI command execution.
/// Stored in SQLite and exposed via `orbit audit list` / `orbit audit show`.
/// Captures execution context including timing, exit code, role, tool name, and
/// truncated stdout/stderr for post-hoc review.
///
/// Contrast with [`Audit`](crate::record::Audit), which is the lightweight in-memory
/// event log entry produced by the runtime for internal observability.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditEvent {
    pub id: i64,
    pub execution_id: String,
    pub timestamp: DateTime<Utc>,
    pub command: String,
    pub subcommand: Option<String>,
    pub tool_name: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub role: String,
    pub status: AuditEventStatus,
    pub exit_code: i32,
    pub duration_ms: i64,
    pub working_directory: String,
    pub arguments_json: Option<String>,
    pub stdout_truncated: Option<String>,
    pub stderr_truncated: Option<String>,
    pub error_message: Option<String>,
    pub host: Option<String>,
    pub pid: u32,
    pub session_id: Option<String>,
    /// Stable logical workspace identity after trusted adapter/runtime
    /// resolution. The legacy working directory remains unchanged.
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub caller_machine_id: Option<String>,
    /// Permanent read alias [ORB-12725, ORB-18313]: `caller_host_id` stays
    /// readable for audit exports written before v0.24.
    #[serde(default, alias = "caller_host_id")]
    pub caller_machine_name: Option<String>,
    #[serde(default)]
    pub process_machine_id: Option<String>,
    /// Permanent read alias [ORB-12725, ORB-18313]: `process_host_id`; see
    /// [`Self::caller_machine_name`].
    #[serde(default, alias = "process_host_id")]
    pub process_machine_name: Option<String>,
    #[serde(default)]
    pub transport: Option<McpTransport>,
    /// Complete effective MCP capability set, canonically ordered by the
    /// shared enum's `Ord` implementation.
    #[serde(default)]
    pub effective_capabilities: BTreeSet<McpCapability>,
    #[serde(default)]
    pub origin_session_id: Option<String>,
    #[serde(default)]
    pub mcp_call_id: Option<String>,
    /// Transport-neutral per-invocation correlation identifier. Legacy rows
    /// and producers that predate the common invocation envelope leave this
    /// unset.
    #[serde(default)]
    pub trace_id: Option<String>,
    /// Caller network address observed by the accepting process, when the
    /// transport exposes one. This is audit metadata, not caller identity.
    #[serde(default)]
    pub caller_ip: Option<String>,
    #[serde(default)]
    pub lease_id: Option<String>,
    /// Orbit task ID the invocation was executed under, if known. CLI retains
    /// its legacy input/env precedence; MCP accepts only authenticated managed
    /// envelope correlation and never model-authored tool JSON.
    #[serde(default)]
    pub task_id: Option<String>,
    /// Canonical job run ID. For MCP, a trusted leased-run ID fills an empty
    /// value or must match authenticated managed-envelope correlation.
    #[serde(default)]
    pub job_run_id: Option<String>,
    /// Activity name the invocation was executed under (e.g. `agent_implement`).
    #[serde(default)]
    pub activity_id: Option<String>,
    /// Zero-based step index within the enclosing job run, when known.
    #[serde(default)]
    pub step_index: Option<i64>,
    /// Identity the caller claimed for itself, recorded verbatim-after-
    /// normalization and **never authenticated** [ORB-10890].
    ///
    /// This is the only attribution an MCP client started from its own config
    /// can supply, and it is deliberately kept out of [`Self::role`] and the
    /// `actor_*` projection. `None` means the caller claimed nothing usable —
    /// anonymous, never inherited from anywhere else. Any surface that renders
    /// it must mark it unverified; see
    /// [`crate::telemetry::normalize_self_reported_actor`].
    #[serde(default)]
    pub self_reported_actor: Option<String>,
    /// The plugin that backed this tool call, when one did: name, version and
    /// manifest digest, written together by plugin dispatch [design
    /// `docs/design/plugins/2_design.md` §4.4]. Absent for built-in tools and
    /// for every row written before the plugin standard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginProvenance>,
    /// The names of the declared secrets this plugin call's request carried
    /// (design `docs/design/plugins/2_design.md` §3, "Plugin secrets"). Names
    /// only — a value is never written to an audit row. Empty for every
    /// other call and for rows written before secret delivery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_secrets: Vec<String>,
    /// Each secret the plugin's backend asked to rotate through
    /// `secret_updates`, by name, and whether the update was applied or
    /// refused (design `docs/design/plugins/2_design.md` §3, "Plugin
    /// secrets"). Names and outcomes only — never a value. Empty for every
    /// call that rotated nothing and for rows written before rotation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_secret_updates: BTreeMap<String, PluginSecretUpdateStatus>,
    /// Whether a run's plugin broker executed this call on behalf of a
    /// sandboxed agent (design `docs/design/plugins/specs/agent-call-broker.md`
    /// §4.4). `false` for every in-process call and for rows written before
    /// the broker ran calls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub brokered: bool,
    /// The PID, in the host's namespace, of the authenticated peer that
    /// asked the broker for a brokered call. `None` for every other row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_pid: Option<u32>,
    /// Server-derived model for an MCP tool call. The job's resolved crew
    /// model, else the session `--orchestrator` crew's configured model, else
    /// MCP `clientInfo.name`. Not an authenticated role and not the caller's
    /// tool-input `model`. `None` on CLI rows and on rows written before the
    /// column existed.
    #[serde(default)]
    pub session_model: Option<String>,
    /// The human answer a plugin decision request's apply call, and every
    /// callback it made, ran under. `None` for every other row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<crate::task::DecisionApplyProvenance>,
    /// The id and revision of the run binding a plugin call served under
    /// (design `docs/design/plugins/2_design.md` §4.2, "Run bindings"), on a
    /// bound run's call to the binding's plugin, served or refused. `None` for
    /// every other row and for rows written before run bindings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_binding: Option<crate::workflow::PluginCallBinding>,
    /// Set on the one row an owner wrote to settle a call whose outcome
    /// Orbit did not observe; such a row says what the owner found, not what
    /// Orbit saw. `None` on every row Orbit observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_resolution: Option<AuditOwnerResolution>,
}

impl AuditEvent {
    /// Canonical actor identity for this event, derived from [`Self::role`].
    ///
    /// Derived rather than stored so a row always reads back under the current
    /// alias map. The persisted `actor_*` columns exist for SQL grouping and
    /// carry the alias version that produced them; see
    /// [`crate::telemetry::canonical_actor_for_role_label`].
    pub fn actor(&self) -> CanonicalActor {
        canonical_actor_for_role_label(&self.role)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditStats {
    /// Audit rows in scope.
    pub total: i64,
    pub success_count: i64,
    pub failure_count: i64,
    /// Refusals in scope, a refused tool call counted once. Such a call can
    /// leave two rows (the authorization decision and the call), so the three
    /// counts can add up to less than `total`.
    pub denied_count: i64,
    pub avg_duration_ms: f64,
    pub p95_duration_ms: i64,
    pub max_duration_ms: i64,
    /// Reports a run's caller made of calls that ran in the caller, kept
    /// apart from the audit rows. No count above includes them.
    #[serde(default)]
    pub caller_reports: i64,
}

/// The audit fields every JSON projection shares, under their wire names. Each
/// surface appends only the keys it alone carries, so the shared keys keep one
/// order and one encoding across the CLI and the dashboard API.
pub fn audit_event_base_json(event: &AuditEvent) -> Value {
    let mut value = json!({
        "id": event.id,
        "execution_id": event.execution_id,
        "timestamp": event.timestamp.to_rfc3339(),
        "command": event.command,
        "subcommand": event.subcommand,
        "tool_name": event.tool_name,
        "target_type": event.target_type,
        "target_id": event.target_id,
        "role": event.role,
        "status": event.status.to_string(),
        "exit_code": event.exit_code,
        "duration_ms": event.duration_ms,
        "working_directory": event.working_directory,
        "arguments_json": event.arguments_json,
        "stdout_truncated": event.stdout_truncated,
        "stderr_truncated": event.stderr_truncated,
        "error_message": event.error_message,
        "host": event.host,
        "pid": event.pid,
        "session_id": event.session_id,
        "workspace_id": event.workspace_id,
        "caller_machine_id": event.caller_machine_id,
        "caller_machine_name": event.caller_machine_name,
        "process_machine_id": event.process_machine_id,
        "process_machine_name": event.process_machine_name,
        "transport": event.transport,
        "trace_id": event.trace_id,
        "caller_ip": event.caller_ip,
        "effective_capabilities": event.effective_capabilities,
        "origin_session_id": event.origin_session_id,
        "mcp_call_id": event.mcp_call_id,
        "lease_id": event.lease_id,
        "task_id": event.task_id,
        "job_run_id": event.job_run_id,
        "activity_id": event.activity_id,
        "step_index": event.step_index,
        "session_model": event.session_model,
    });
    if let Some(decision) = &event.decision {
        value["decision"] = json!(decision);
    }
    if let Some(binding) = &event.plugin_binding {
        value["plugin_binding"] = json!(binding);
    }
    if let Some(resolution) = &event.owner_resolution {
        value["owner_resolution"] = json!(resolution);
    }
    value
}
