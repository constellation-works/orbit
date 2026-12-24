//! Concrete repositories for command audit events (`audit_events`), the
//! reservations mutating tool calls make before they run
//! (`audit_reservations`), the reports a run's caller makes of calls that ran
//! in the caller (`caller_reports`), the commit steps a reserved call records
//! (`audit_steps`), the keys callers claim for their calls
//! (`audit_call_keys`), and v2 workflow audit envelopes (`v2_audit_events`).

mod bundle_write;
pub(crate) mod call_key;
pub(crate) mod caller_report;
mod effect;
pub(crate) mod event;
pub(crate) mod reservation;
pub(crate) mod step;
pub(crate) mod v2;

use orbit_common::OrbitError;
use rusqlite::Connection;

use crate::repository::plugin_load_refusal;

pub use call_key::AuditCallKeyRepository;
pub use caller_report::CallerReportRepository;
pub use event::AuditEventRepository;
pub use reservation::AuditReservationRepository;
pub use step::AuditStepRepository;
pub use v2::V2AuditRepository;

/// The SQL condition, on an `audit_events` row, that keeps it from pruning:
/// a prepared step of its call ([`step::HELD_BY_PREPARED_STEP`]) or, when
/// this store has `plugin_load_refusals`, a standing plugin load refusal
/// ([`plugin_load_refusal::HELD_BY_STANDING_REFUSAL`]). Parenthesised so
/// every prune, preview and companion cleanup writes `AND NOT {held}` and
/// agrees on which rows stay.
pub(crate) fn held_from_pruning(conn: &Connection) -> Result<String, OrbitError> {
    if plugin_load_refusal::table_exists(conn)? {
        Ok(format!(
            "({} OR {})",
            step::HELD_BY_PREPARED_STEP,
            plugin_load_refusal::HELD_BY_STANDING_REFUSAL
        ))
    } else {
        Ok(format!("({})", step::HELD_BY_PREPARED_STEP))
    }
}
