mod aggregate;
mod incident;
mod listing;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{
    AuditActorAggregate, AuditAttributionAggregate, AuditEventFilter, AuditToolAggregate,
    AuditToolModelAggregate, CallerReport, CallerReportFilter, FailureIncidentQuery,
    FailureIncidentReport,
};
use orbit_types::identity::{infer_agent_family_from_model, normalize_attribution_label};
use orbit_types::telemetry::{AuditEvent, AuditEventStatus, AuditStats};
use orbit_types::tool::{McpCapability, McpTransport};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

use crate::runtime::Stored;
use aggregate::audit_agent_family_key;

pub use aggregate::*;
pub use listing::*;

/// Page size of `GET /api/audit` when the request names no limit.
const AUDIT_HTTP_DEFAULT_LIMIT: usize = 50;

/// Largest page of `GET /api/audit`, and the batch its bounded scan reads.
const AUDIT_HTTP_MAX_LIMIT: usize = 200;

/// Largest `?offset=` accepted by `GET /api/audit`. SQLite walks and discards
/// every skipped row, so an unbounded offset is an unbounded scan. Rejecting
/// (rather than clamping) keeps a too-deep page from silently returning rows
/// from the wrong position.
const AUDIT_HTTP_MAX_OFFSET: usize = 100_000;

/// Rows a single `/api/audit` request may pull from SQLite while satisfying
/// a Rust-side predicate. Bounds the cost of a needle that matches nothing
/// in a long history; a page that hits the cap simply comes back short.
const AUDIT_HTTP_POST_FILTER_SCAN_CAP: usize = 10_000;

/// The incident rollup itself is bounded to this many source rows, so an
/// exact incident drilldown never needs more IDs than this.
const AUDIT_HTTP_MAX_EXACT_IDS: usize = 10_000;
