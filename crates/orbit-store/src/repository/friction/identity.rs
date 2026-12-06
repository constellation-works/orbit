//! Lookups over the hub's canonical friction identities and their permanent
//! legacy aliases. Every function returns keys only; callers decide which
//! workspace partitions the requester may see.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeMap;

/// The legacy key `(workspace_id, friction_id)` a canonical sequence names.
pub(super) fn legacy_key(
    conn: &Connection,
    sequence: u64,
) -> Result<Option<(String, String)>, OrbitError> {
    let Ok(sequence) = i64::try_from(sequence) else {
        return Ok(None);
    };
    conn.query_row(
        "SELECT workspace_id, friction_id FROM friction_identity WHERE sequence = ?1",
        [sequence],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(sqlite_store_error)
}

/// Every stored alias of one monthly ID as `(workspace_id, canonical_id)`,
/// ordered by workspace. A row without a mapping yet reports no canonical ID.
pub(super) fn aliases_of(
    conn: &Connection,
    friction_id: &str,
) -> Result<Vec<(String, Option<String>)>, OrbitError> {
    let mut statement = conn
        .prepare(
            "SELECT r.workspace_id, i.canonical_id FROM friction_records r
             LEFT JOIN friction_identity i
               ON i.workspace_id = r.workspace_id AND i.friction_id = r.friction_id
             WHERE r.friction_id = ?1
             ORDER BY r.workspace_id",
        )
        .map_err(sqlite_store_error)?;
    let rows = statement
        .query_map([friction_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

/// Canonical IDs of the given monthly IDs inside one workspace partition.
pub(super) fn canonical_ids(
    conn: &Connection,
    workspace_id: &str,
    friction_ids: &[&str],
) -> Result<BTreeMap<String, String>, OrbitError> {
    let mut statement = conn
        .prepare_cached(
            "SELECT canonical_id FROM friction_identity
             WHERE workspace_id = ?1 AND friction_id = ?2",
        )
        .map_err(sqlite_store_error)?;
    let mut found = BTreeMap::new();
    for friction_id in friction_ids {
        let canonical: Option<String> = statement
            .query_row(rusqlite::params![workspace_id, friction_id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(sqlite_store_error)?;
        if let Some(canonical) = canonical {
            found.insert((*friction_id).to_string(), canonical);
        }
    }
    Ok(found)
}
