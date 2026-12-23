//! Workspace-partitioned friction records and their legacy import codec.

mod backfill;
mod identity;
pub(crate) mod legacy;
mod queries;
mod sql_write;
mod stats;
mod submission;
pub(crate) mod taxonomy;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::record::{FrictionDedupeKey, FrictionRecord};
use rusqlite::{Connection, OptionalExtension};
use std::collections::BTreeMap;

use crate::contract::{
    FrictionCounts, FrictionListFilter, FrictionReadFilter, FrictionReportedCount,
    FrictionTagExclusions, IdentifiedFriction, StoredFrictionRecord,
};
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

    /// Replace the applicability of one report in the same transaction as its edit.
    pub fn set_applicability(
        &self,
        workspace_id: &str,
        id: &str,
        targets: &[String],
    ) -> Result<(), OrbitError> {
        sql_write::set_applicability(self.access, workspace_id, id, targets)
    }

    /// Next monthly sequence for a friction row, under the writer lock.
    pub fn next_month_seq(&self, workspace_id: &str, month: &str) -> Result<i64, OrbitError> {
        sql_write::next_month_seq(self.access, workspace_id, month)
    }
}

impl<Access> FrictionRepository<'_, Access> {
    /// One page of friction records.
    pub fn list(
        &self,
        workspace_id: &str,
        filter: &FrictionListFilter,
    ) -> Result<Vec<StoredFrictionRecord>, OrbitError> {
        queries::list_records(self.conn, workspace_id, filter)
    }

    /// Revision changes on any committed report write, regardless of address.
    pub fn revision(&self) -> Result<i64, OrbitError> {
        self.conn
            .query_row("SELECT version FROM friction_revision", [], |row| {
                row.get(0)
            })
            .map_err(sqlite_store_error)
    }

    /// One ordered page over explicitly authorized origin partitions.
    pub fn list_visible(
        &self,
        workspace_ids: &[String],
        filter: &FrictionReadFilter,
    ) -> Result<Vec<IdentifiedFriction>, OrbitError> {
        queries::list_visible(self.conn, workspace_ids, filter)
    }

    /// Aggregate reports from the same predicate used by a shared page.
    pub fn visible_counts(
        &self,
        workspace_ids: &[String],
        filter: &FrictionReadFilter,
        month_start: DateTime<Utc>,
        next_month_start: DateTime<Utc>,
    ) -> Result<FrictionCounts, OrbitError> {
        stats::visible_counts(
            self.conn,
            workspace_ids,
            filter,
            month_start,
            next_month_start,
        )
    }

    /// One friction row by its workspace-local ID.
    pub fn get(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Option<StoredFrictionRecord>, OrbitError> {
        queries::show_record(self.conn, workspace_id, id)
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

    /// The legacy key a canonical sequence number names, in any partition.
    /// The caller filters the result by the requester's reach.
    pub fn legacy_key_of_canonical(
        &self,
        sequence: u64,
    ) -> Result<Option<(String, String)>, OrbitError> {
        identity::legacy_key(self.conn, sequence)
    }

    /// Every partition holding a monthly ID, with its canonical ID when one
    /// is assigned. The caller filters the result by the requester's reach.
    pub fn aliases_of(
        &self,
        friction_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, OrbitError> {
        identity::aliases_of(self.conn, friction_id)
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

    /// Canonical IDs of monthly IDs in one already-authorized partition.
    pub fn canonical_ids(
        &self,
        workspace_id: &str,
        friction_ids: &[&str],
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        identity::canonical_ids(self.conn, workspace_id, friction_ids)
    }

    /// Whether a workspace already holds the ID, without decoding its row.
    pub(crate) fn contains(&self, workspace_id: &str, id: &str) -> Result<bool, OrbitError> {
        let count: i64 = self.conn
            .query_row(
                "SELECT COUNT(*) FROM friction_records WHERE workspace_id = ?1 AND friction_id = ?2",
                rusqlite::params![workspace_id, id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        Ok(count > 0)
    }

    /// Workspace IDs outside this partition holding the same friction ID.
    pub fn foreign_owners_of(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Vec<String>, OrbitError> {
        queries::foreign_owners_of(self.conn, workspace_id, id)
    }

    /// Persisted typed automatic dedupe key for one friction row, if any.
    pub fn dedupe_key(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Option<FrictionDedupeKey>, OrbitError> {
        queries::record_dedupe_key(self.conn, workspace_id, id)
    }

    /// Oldest row in `workspace_id` matching `dedupe_key`.
    pub fn first_with_dedupe_key(
        &self,
        workspace_id: &str,
        dedupe_key: &FrictionDedupeKey,
    ) -> Result<Option<StoredFrictionRecord>, OrbitError> {
        queries::find_by_dedupe_key(self.conn, workspace_id, dedupe_key)
    }

    /// Record counts by status.
    pub fn counts_by_status(
        &self,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, u64>, OrbitError> {
        stats::status_counts(self.conn, workspace_id)
    }

    /// Records resolved within the given time window.
    pub fn resolved_in_window(
        &self,
        workspace_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<u64, OrbitError> {
        stats::resolved_in_window(self.conn, workspace_id, start, end)
    }

    /// Record counts by reporting model.
    pub fn counts_by_model(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<FrictionReportedCount>, OrbitError> {
        stats::counts_by_model(self.conn, workspace_id)
    }

    /// Record counts by tag and reporting model.
    pub fn counts_by_tag_and_model(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<(String, String, u64)>, OrbitError> {
        stats::counts_by_tag_and_model(self.conn, workspace_id)
    }

    /// Records the per-tag rate table cannot place, by reason.
    pub fn tag_exclusions(&self, workspace_id: &str) -> Result<FrictionTagExclusions, OrbitError> {
        stats::tag_exclusions(self.conn, workspace_id)
    }
}

#[cfg(test)]
mod tests;
