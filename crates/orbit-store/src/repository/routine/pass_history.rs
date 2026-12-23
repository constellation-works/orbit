//! History of scheduler passes, as spans of passes that saw the same thing.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_common::storage::timestamp::parse_stored_timestamp;
use rusqlite::params;
use std::collections::BTreeSet;

use super::RoutineRepository;
use super::{RoutinePassSpan, RoutinePassView};
use crate::Tx;

/// How long a span is kept after its last pass. A slot older than the history
/// has no known reason.
const PASS_HISTORY_DAYS: i64 = 90;

impl<Access> RoutineRepository<'_, Access> {
    /// Spans that reach `from` or later, plus the newest one that ended before
    /// it, in the order they were recorded.
    pub fn pass_spans_since(
        &self,
        from: DateTime<Utc>,
    ) -> Result<Vec<RoutinePassSpan>, OrbitError> {
        let conn = self.conn;
        let mut stmt = conn
            .prepare(
                "SELECT first_at, last_at, off_routines, unloaded_workspaces
                 FROM routine_pass_spans
                 WHERE last_at >= COALESCE(
                     (SELECT MAX(last_at) FROM routine_pass_spans WHERE last_at < ?1), ?1)
                 ORDER BY id",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(params![stamp(from)], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        let mut spans = Vec::new();
        for row in rows {
            let (first_at, last_at, off, unloaded) = row.map_err(sqlite_store_error)?;
            spans.push(RoutinePassSpan {
                first_at: parse_stored_timestamp(&first_at)?.with_timezone(&Utc),
                last_at: parse_stored_timestamp(&last_at)?.with_timezone(&Utc),
                view: RoutinePassView {
                    off_routines: names(&off)?,
                    unloaded_workspaces: names(&unloaded)?,
                },
            });
        }
        Ok(spans)
    }
}

impl RoutineRepository<'_, Tx<'_>> {
    /// Record a pass that started at `at`. It extends the newest span when it
    /// saw the same `view` no more than `max_gap` after that span's last pass,
    /// so no slot inside a span went without a pass in time. Otherwise it
    /// starts a span and drops those past their retention.
    pub fn record_pass(
        &self,
        at: DateTime<Utc>,
        max_gap: Duration,
        view: &RoutinePassView,
    ) -> Result<(), OrbitError> {
        let conn = self.access.connection();
        let off = json(&view.off_routines)?;
        let unloaded = json(&view.unloaded_workspaces)?;
        let extended = conn
            .execute(
                "UPDATE routine_pass_spans SET last_at = ?1
                 WHERE id = (SELECT MAX(id) FROM routine_pass_spans)
                   AND last_at BETWEEN ?2 AND ?1
                   AND off_routines = ?3 AND unloaded_workspaces = ?4",
                params![stamp(at), stamp(at - max_gap), off, unloaded],
            )
            .map_err(sqlite_store_error)?;
        if extended > 0 {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO routine_pass_spans
             (first_at, last_at, off_routines, unloaded_workspaces)
             VALUES (?1, ?1, ?2, ?3)",
            params![stamp(at), off, unloaded],
        )
        .map_err(sqlite_store_error)?;
        conn.execute(
            "DELETE FROM routine_pass_spans WHERE last_at < ?1",
            params![stamp(at - Duration::days(PASS_HISTORY_DAYS))],
        )
        .map_err(sqlite_store_error)?;
        Ok(())
    }
}

/// Fixed-width UTC text, so SQLite compares instants as text.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn json(names: &BTreeSet<String>) -> Result<String, OrbitError> {
    serde_json::to_string(names)
        .map_err(|error| OrbitError::Store(format!("encode routine pass names: {error}")))
}

fn names(json: &str) -> Result<BTreeSet<String>, OrbitError> {
    serde_json::from_str(json)
        .map_err(|error| OrbitError::Store(format!("decode routine pass names: {error}")))
}
