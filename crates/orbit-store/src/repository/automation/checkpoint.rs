//! Generation- and byte-fenced checkpoint writes.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::workflow::automation::AutomationState;
use rusqlite::{Connection, OptionalExtension, params};

use super::codec::{decode, encode};

#[derive(Clone, Copy)]
pub(in crate::repository) enum StateTable {
    Automation,
    Condition,
}

impl StateTable {
    fn name(self) -> &'static str {
        match self {
            Self::Automation => "automation_consumers",
            Self::Condition => "automation_condition_states",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Automation => "automation",
            Self::Condition => "condition",
        }
    }
}

/// Call inside the write transaction. Match the decoded snapshot, then fence
/// on the bytes actually stored: legacy defaults and JSON formatting need not
/// match the current serializer, but a changed snapshot must still be refused.
pub(super) fn previous_json(
    conn: &Connection,
    previous: &AutomationState,
) -> Result<Option<String>, OrbitError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT state_json FROM automation_consumers WHERE consumer=?1 AND generation=?2",
            params![previous.consumer, previous.generation],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_store_error)?;

    match raw {
        Some(raw) if decode::<AutomationState>(&raw)? == *previous => Ok(Some(raw)),
        _ => Ok(None),
    }
}

/// Advance inside the write transaction. Fence on the stored bytes after
/// matching the decoded snapshot, so non-canonical JSON does not strand a
/// legacy consumer.
pub(super) fn advance(
    conn: &Connection,
    previous: &AutomationState,
    next: &AutomationState,
) -> Result<bool, OrbitError> {
    replace(
        conn,
        StateTable::Automation,
        &previous.consumer,
        (previous.generation, next.generation),
        previous,
        next,
        |_, raw| decode(raw),
    )
}

pub(in crate::repository) fn states_page<T>(
    conn: &Connection,
    table: StateTable,
    prefix: &str,
    after: Option<&str>,
    limit: usize,
    decode_state: impl Fn(&str, &str) -> Result<T, OrbitError>,
) -> Result<Vec<T>, OrbitError> {
    if limit == 0 {
        return Err(OrbitError::InvalidInput(format!(
            "{} state page limit must be nonzero",
            table.label()
        )));
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT consumer,state_json FROM {} WHERE consumer >= ?1 AND consumer > ?2 \
         AND substr(consumer,1,length(?1)) = ?1 ORDER BY consumer LIMIT ?3",
            table.name()
        ))
        .map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(
            params![prefix, after.unwrap_or(""), limit.min(100)],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(sqlite_store_error)?;
    rows.map(|row| {
        let (key, raw) = row.map_err(sqlite_store_error)?;
        decode_state(&key, &raw)
    })
    .collect()
}

pub(in crate::repository) fn replace<T: serde::Serialize + PartialEq>(
    conn: &Connection,
    table: StateTable,
    consumer: &str,
    generations: (u64, u64),
    previous: &T,
    next: &T,
    decode_state: impl Fn(&str, &str) -> Result<T, OrbitError>,
) -> Result<bool, OrbitError> {
    let raw: Option<String> = conn
        .query_row(
            &format!(
                "SELECT state_json FROM {} WHERE consumer=?1 AND generation=?2",
                table.name()
            ),
            params![consumer, generations.0],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_store_error)?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    if decode_state(consumer, &raw)? != *previous {
        return Ok(false);
    }
    conn.execute(
        &format!(
            "UPDATE {} SET generation=?1,state_json=?2 \
            WHERE consumer=?3 AND generation=?4 AND state_json=?5",
            table.name()
        ),
        params![generations.1, encode(next)?, consumer, generations.0, raw],
    )
    .map(|changed| changed == 1)
    .map_err(sqlite_store_error)
}
