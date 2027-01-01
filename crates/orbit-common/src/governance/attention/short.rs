//! Compact `view: "short"` projection for `orbit.attention` and `orbit attention --short`.

use orbit_types::tool::{
    AttentionAwaits, AttentionCounts, AttentionCursor, AttentionEnvelope, AttentionKind,
    AttentionSeverity,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::OrbitError;

/// Reference keys for ordinary attention items, in display priority order.
const DEFAULT_REF_KEYS: &[&str] = &[
    "task_id",
    "notice_id",
    "friction_id",
    "run_id",
    "claim_id",
    "routine",
    "seat",
];

/// Reference keys for act requests: the request id leads because the holder
/// task is Orbit's, not work.
const ACT_REF_KEYS: &[&str] = &[
    "decision_id",
    "task_id",
    "notice_id",
    "friction_id",
    "run_id",
    "claim_id",
    "routine",
    "seat",
];

/// Output projection requested for an attention read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionView {
    /// Full attention envelope (default).
    #[default]
    Full,
    /// Compact projection omitting verbose item and envelope fields.
    Short,
}

/// Compact degraded source entry for `view: "short"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionShortDegraded {
    /// Workspace or host scope.
    pub scope: String,
    /// Affected kind.
    pub kind: String,
    /// Stable degradation code.
    pub code: String,
}

/// Compact item projection for `view: "short"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionShortItem {
    /// Derived urgency.
    pub severity: AttentionSeverity,
    /// Source condition.
    pub kind: AttentionKind,
    /// Who settles the item.
    pub awaits: AttentionAwaits,
    /// Workspace name (falling back to id), or `null` for host-level items.
    pub workspace: Option<String>,
    /// Host display name (falling back to machine id).
    pub host: String,
    /// Primary subject reference, or `null` when absent.
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    /// Age in seconds, or `null` when onset is unknown.
    pub age_s: Option<u64>,
    /// Single-line bounded reason.
    pub reason: String,
}

/// Compact response returned when `view: "short"` is requested.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionShortEnvelope {
    /// Page and delta counts.
    pub counts: AttentionCounts,
    /// Incomplete or unreadable sources in compact form.
    pub degraded: Vec<AttentionShortDegraded>,
    /// Stateless delta continuation.
    pub cursor: AttentionCursor,
    /// Compact items.
    pub items: Vec<AttentionShortItem>,
    /// Wait grant minted when `wait_grant: true` was also supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_grant: Option<Value>,
}

/// Parse an optional `view` input value, defaulting to [`AttentionView::Full`].
pub fn parse_attention_view(value: Option<&Value>) -> Result<AttentionView, OrbitError> {
    match value {
        None | Some(Value::Null) => Ok(AttentionView::Full),
        Some(Value::String(raw)) => match raw.as_str() {
            "full" => Ok(AttentionView::Full),
            "short" => Ok(AttentionView::Short),
            other => Err(OrbitError::InvalidInput(format!(
                "unknown view: {other}; expected full or short"
            ))),
        },
        Some(_) => Err(OrbitError::InvalidInput(
            "view must be a string: full or short".into(),
        )),
    }
}

/// Primary subject reference from an item's `kind` wire name and `refs` map.
pub fn attention_primary_ref_str(kind: &str, refs: &Value) -> Option<String> {
    let ref_keys = if matches!(kind, "act_open" | "act_failed") {
        ACT_REF_KEYS
    } else {
        DEFAULT_REF_KEYS
    };
    ref_keys.iter().copied().find_map(|key| {
        refs[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// Primary subject reference from an item's typed [`AttentionKind`] and `refs`.
pub fn attention_primary_ref(kind: AttentionKind, refs: &Value) -> Option<String> {
    attention_primary_ref_str(kind.as_str(), refs)
}

/// Collapse line breaks and whitespace runs into a single line.
pub fn attention_single_line_reason(reason: &str) -> String {
    reason.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Project a full [`AttentionEnvelope`] into [`AttentionShortEnvelope`].
pub fn project_attention_short(
    envelope: AttentionEnvelope,
    wait_grant: Option<Value>,
) -> AttentionShortEnvelope {
    let degraded = envelope
        .degraded
        .into_iter()
        .map(|entry| AttentionShortDegraded {
            scope: entry.scope,
            kind: entry.kind,
            code: entry.code,
        })
        .collect();
    let items = envelope
        .items
        .into_iter()
        .map(|item| {
            let workspace = if !item.workspace.name.is_empty() {
                Some(item.workspace.name)
            } else if !item.workspace.id.is_empty() {
                Some(item.workspace.id)
            } else {
                None
            };
            let host = if !item.host.name.is_empty() {
                item.host.name
            } else {
                item.host.machine_id
            };
            let reference = attention_primary_ref(item.kind, &item.refs);
            AttentionShortItem {
                severity: item.severity,
                kind: item.kind,
                awaits: item.awaits,
                workspace,
                host,
                reference,
                age_s: item.age_seconds,
                reason: attention_single_line_reason(&item.reason),
            }
        })
        .collect();
    AttentionShortEnvelope {
        counts: envelope.counts,
        degraded,
        cursor: envelope.cursor,
        items,
        wait_grant,
    }
}

/// Project a serialized full attention envelope JSON value into the compact
/// `view: "short"` JSON form, preserving any attached `wait_grant`.
pub fn project_attention_short_value(mut response: Value) -> Result<Value, OrbitError> {
    let wait_grant = response
        .as_object_mut()
        .and_then(|object| object.remove("wait_grant"));
    let envelope: AttentionEnvelope = serde_json::from_value(response).map_err(|error| {
        OrbitError::Execution(format!("deserialize attention envelope: {error}"))
    })?;
    serde_json::to_value(project_attention_short(envelope, wait_grant)).map_err(|error| {
        OrbitError::Execution(format!("serialize short attention response: {error}"))
    })
}
