//! Records of installed plugins a load pass refused.

use chrono::{DateTime, Utc};

/// What makes one refusal the same as another: the plugin, the check that
/// refused it, the reason given and what its record claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLoadRefusalReason {
    pub plugin_name: String,
    /// The check that refused, as the audit row's subcommand names it.
    pub check_name: String,
    pub message: String,
    /// The version, grants, install path, manifest digest and build the
    /// plugin's record claimed, as the audit row's `arguments_json`.
    pub claim_json: String,
}

/// One refusal from the load pass that first met it to the last that did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLoadRefusal {
    /// The audit row written when the refusal began.
    pub execution_id: String,
    pub reason: PluginLoadRefusalReason,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    /// How many load passes met it, the first included.
    pub refused_loads: i64,
    /// When a load pass found the plugin no longer refused; `None` while the
    /// refusal stands.
    pub ended_at: Option<DateTime<Utc>>,
}
