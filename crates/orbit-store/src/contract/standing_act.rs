//! One standing act: a command line the operator approves ahead of time.

use chrono::{DateTime, Utc};

/// What the operator sets on a standing act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingActFields {
    /// Whether the act may settle a line now.
    pub enabled: bool,
    /// The line pattern.
    pub line: String,
    /// The absolute directory a matching act must name.
    pub cwd: String,
    /// The branch the checkout must be on, clean, when set.
    pub branch: Option<String>,
    /// Only a resident of the checkout's workspace may use it.
    pub resident_only: bool,
    /// Each use waits for an approval of its own.
    pub require_approval: bool,
    /// Seconds a matched line may run, when set.
    pub timeout_seconds: Option<u64>,
}

/// One standing act as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingAct {
    /// Its id, never reused on this host.
    pub id: i64,
    /// What the operator set.
    pub fields: StandingActFields,
    /// When it was added.
    pub created_at: DateTime<Utc>,
    /// The operator who added it.
    pub created_by: String,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// The operator who last changed it.
    pub updated_by: String,
}
