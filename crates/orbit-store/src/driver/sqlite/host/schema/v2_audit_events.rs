use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// Extend the v2 event-type index with `ts`, so one index serves a read of one
/// event type over a window (the audit summary's policy denials). The old
/// two-column index is a prefix of the new one.
pub(super) fn apply_v2_audit_event_type_ts_index(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_v2_audit_events_ws_event_type_ts
         ON v2_audit_events(workspace_id, event_type, ts);
         DROP INDEX IF EXISTS idx_v2_audit_events_ws_event_type;",
    )
    .map_err(sqlite_store_error)
}

/// v101: index v2 envelopes by `body_kind` and payload `crew`, so one crew's
/// newest checks of a kind are an index range read that never visits another
/// crew's rows or the workspace's unrelated history.
///
/// Partial over rows with valid JSON and a crew, so a malformed payload never
/// reaches `json_extract` and the index holds only crew-attributed events. The
/// expressions and `WHERE` match `list_for_body_kind_crew` verbatim, which is
/// what lets the planner use it. Index-only, which an older binary neither
/// names nor needs.
pub(super) fn apply_v2_audit_body_kind_crew_index(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_v2_audit_events_ws_body_kind_crew_ts
         ON v2_audit_events(
             workspace_id,
             json_extract(payload_json, '$.body_kind'),
             json_extract(payload_json, '$.crew'),
             ts
         )
         WHERE json_valid(payload_json)
           AND json_extract(payload_json, '$.crew') IS NOT NULL;",
    )
    .map_err(sqlite_store_error)
}
