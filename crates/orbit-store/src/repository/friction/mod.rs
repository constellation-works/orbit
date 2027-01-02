//! Workspace-partitioned friction records and their legacy import codec.

mod backfill;
mod identity;
pub(crate) mod legacy;
mod queries;
mod sql_write;
mod stats;
mod submission;
pub(crate) mod taxonomy;

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::record::{FrictionDedupeKey, FrictionRecord};
use rusqlite::{Connection, OptionalExtension};

use crate::{Snapshot, Tx};

pub use backfill::backfill_friction_identities;
pub use submission::{add, add_or_reuse, add_or_reuse_with_key, next_friction_sequence, submit};
pub(crate) use submission::{allocate, project_committed_friction};

/// Friction records in one host-store snapshot or write transaction. Each
/// query is explicitly scoped to a workspace because IDs are workspace-local.
pub struct FrictionRepository<'a, Access> {
    conn: &'a Connection,
    access: &'a Access,
}

impl<'a, 's> FrictionRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            access: snapshot,
        }
    }
}

impl<'a, 'tx> FrictionRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            access: tx,
        }
    }

    /// Insert or replace a friction row and its indexed tags.
    pub fn put(
        &self,
        workspace_id: &str,
        record: &FrictionRecord,
        month: &str,
        seq: u32,
        legacy_path: Option<&str>,
    ) -> Result<(), OrbitError> {
        sql_write::upsert_record(
            self.access,
            workspace_id,
            record,
            month,
            seq,
            legacy_path,
            None,
        )
    }

    /// Insert or replace a friction row with its typed automatic dedupe key.
    pub fn put_with_dedupe_key(
        &self,
        workspace_id: &str,
        record: &FrictionRecord,
        month: &str,
        seq: u32,
        legacy_path: Option<&str>,
        automatic_dedupe_key: Option<&FrictionDedupeKey>,
    ) -> Result<(), OrbitError> {
        sql_write::upsert_record(
            self.access,
            workspace_id,
            record,
            month,
            seq,
            legacy_path,
            automatic_dedupe_key,
        )
    }
}

impl<Access> FrictionRepository<'_, Access> {
    /// Revision changes on any committed report write, regardless of address.
    pub fn revision(&self) -> Result<i64, OrbitError> {
        self.conn
            .query_row("SELECT version FROM friction_revision", [], |row| {
                row.get(0)
            })
            .map_err(sqlite_store_error)
    }

    /// Resolve a legacy key in an already-authorized workspace to its hub ID.
    /// A historical row can lack an identity until its backfill batch commits.
    pub fn canonical_id(
        &self,
        workspace_id: &str,
        legacy_id: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.conn
            .query_row(
                "SELECT canonical_id FROM friction_identity
                 WHERE workspace_id = ?1 AND friction_id = ?2",
                rusqlite::params![workspace_id, legacy_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    /// Whether any report is stored under `workspace_id`, including a
    /// workspace since renamed or retired.
    pub fn holds_workspace(&self, workspace_id: &str) -> Result<bool, OrbitError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM friction_records WHERE workspace_id = ?1)",
                [workspace_id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)
    }

    /// Whether a workspace already holds the ID, without decoding its row.
    pub(crate) fn contains(&self, workspace_id: &str, id: &str) -> Result<bool, OrbitError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM friction_records WHERE workspace_id = ?1 AND friction_id = ?2",
                rusqlite::params![workspace_id, id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        Ok(count > 0)
    }
}

#[cfg(test)]
mod tests;
