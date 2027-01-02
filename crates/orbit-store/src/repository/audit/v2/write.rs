use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;

use super::V2AuditRepository;
use crate::contract::V2AuditEventInsertParams;
use crate::store::Tx;

impl V2AuditRepository<'_, Tx<'_>> {
    /// Insert one v2 audit event (redacting its payload and ignoring duplicates
    /// by `(workspace_id, event_id)`).
    pub fn insert(&self, params: &V2AuditEventInsertParams) -> Result<(), OrbitError> {
        let payload_json = redact_payload_json(&params.payload_json);
        self.conn
            .execute(
                r#"INSERT OR IGNORE INTO v2_audit_events(
                    workspace_id, event_id, source, schema_version, event_type, ts,
                    run_id, agent_identity, parent_event_id, workspace_path, payload_json
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"#,
                rusqlite::params![
                    params.workspace_id,
                    params.event_id,
                    params.source,
                    i64::from(params.schema_version),
                    params.event_type,
                    params.ts.to_rfc3339(),
                    params.run_id,
                    params.agent_identity,
                    params.parent_event_id,
                    params.workspace_path,
                    payload_json,
                ],
            )
            .map_err(sqlite_store_error)?;
        Ok(())
    }
}

/// Redact a payload without destroying its JSON syntax.
///
/// A parseable payload is redacted per string leaf and re-serialized, so
/// patterns that match across a value (for example a URL `?key=` at the end
/// of a message) cannot consume the closing quote or braces of the
/// serialized document. A payload that is not a JSON document keeps the
/// previous whole-text redaction.
fn redact_payload_json(payload_json: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(payload_json) {
        Ok(value) => {
            let redacted = orbit_common::security::redaction::redact_all_json(value);
            serde_json::to_string(&redacted)
                .unwrap_or_else(|_| orbit_common::security::redaction::redact_all(payload_json))
        }
        Err(_) => orbit_common::security::redaction::redact_all(payload_json),
    }
}
