//! Lookups over the hub's canonical friction identities and their permanent
//! legacy aliases. Every function returns keys only; callers decide which
//! workspace partitions the requester may see.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;

use super::FrictionRepository;

impl<Access> FrictionRepository<'_, Access> {
    /// The legacy key `(workspace_id, friction_id)` a canonical sequence number
    /// names, in any partition. The caller filters the result by the
    /// requester's reach.
    pub fn legacy_key_of_canonical(
        &self,
        sequence: u64,
    ) -> Result<Option<(String, String)>, OrbitError> {
        let Ok(sequence) = i64::try_from(sequence) else {
            return Ok(None);
        };
        self.conn
            .query_row(
                "SELECT workspace_id, friction_id FROM friction_identity WHERE sequence = ?1",
                [sequence],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    /// Every partition holding a monthly ID as `(workspace_id, canonical_id)`,
    /// ordered by workspace, with no canonical ID when a mapping is not yet
    /// assigned. The caller filters the result by the requester's reach.
    pub fn aliases_of(
        &self,
        friction_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, OrbitError> {
        let mut statement = self
            .conn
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

    /// Canonical IDs of the given monthly IDs inside one already-authorized
    /// workspace partition.
    pub fn canonical_ids(
        &self,
        workspace_id: &str,
        friction_ids: &[&str],
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        let mut statement = self
            .conn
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
}
