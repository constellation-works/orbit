//! How a process whose stores another process owns reports its audit rows to
//! that host: the reporter composition supplies, the key that makes one
//! report per invocation, and how long a report may wait.

use orbit_common::{OrbitError, RemoteToolCode};
use orbit_store::contract::AuditEventInsertParams;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Sends one audit row to the host that owns this process's stores, for a
/// process that reports its rows instead of writing them.
pub type AuditRowReporter =
    fn(&crate::StoreHost, &AuditEventInsertParams, ReportDelivery) -> Result<(), OrbitError>;

/// How long a report to the run's broker may wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportConnect {
    /// The report's whole budget.
    #[default]
    Full,
    /// The invocation being reported, or an earlier report of it, already
    /// found the broker unavailable or lost its answer: the report still
    /// tries, so a broker that recovered gets it, but waits only briefly.
    Brief,
}

impl ReportConnect {
    /// The limit for reporting an invocation that ended with `error`: brief
    /// when the error is that the broker was unavailable, directly or as the
    /// cause a claimed owner call's refusal carries.
    pub fn after(error: &OrbitError) -> Self {
        match error {
            OrbitError::RemoteTool { code, payload, .. }
                if *code == RemoteToolCode::PluginBrokerUnavailable
                    || payload["cause"]["code"].as_str().map(RemoteToolCode::from)
                        == Some(RemoteToolCode::PluginBrokerUnavailable) =>
            {
                Self::Brief
            }
            _ => Self::Full,
        }
    }

    /// The limit for sending a report again after an earlier send of it
    /// failed with `error`: brief when it was not delivered because the
    /// broker was unavailable, or its delivery is unknown because the answer
    /// was lost.
    pub fn after_report(error: &OrbitError) -> Self {
        match error {
            OrbitError::OutcomeUnknown { .. } => Self::Brief,
            other => Self::after(other),
        }
    }

    /// The briefer of two limits.
    pub fn shorter(self, other: Self) -> Self {
        if self == Self::Brief || other == Self::Brief {
            Self::Brief
        } else {
            Self::Full
        }
    }
}

/// The caller's key for one invocation's report. Every writer that may
/// report the invocation sends the same key, and the host keeps one report
/// per run and key. Unique within this process, and across processes by the
/// pid and the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportKey {
    nanos: u128,
    pid: u32,
    sequence: u64,
}

impl ReportKey {
    /// A key no other invocation of this process has.
    pub fn fresh() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        Self {
            nanos: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0),
            pid: std::process::id(),
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl fmt::Display for ReportKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:x}-{}-{}", self.nanos, self.pid, self.sequence)
    }
}

/// How one report travels: its key and how long it may wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportDelivery {
    pub key: ReportKey,
    pub connect: ReportConnect,
}

impl ReportDelivery {
    /// A report of its own, with the full budget.
    pub fn fresh() -> Self {
        Self {
            key: ReportKey::fresh(),
            connect: ReportConnect::Full,
        }
    }
}
