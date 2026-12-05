//! The owner host's singleton leader lease.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{OptionalExtension, params};

use crate::Store;

/// The holder is fenced by mandate as well as by seat, so a new shift must
/// acquire a new term. Releasing the lease retains its last term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsensusLease {
    pub seat: String,
    pub mandate: String,
    pub term: u64,
    pub expires_at_ms: i64,
}

impl Store {
    pub fn consensus_lease(&self) -> Result<Option<ConsensusLease>, OrbitError> {
        self.read()?
            .connection()
            .query_row(
                "SELECT seat, mandate, term, expires_at_ms FROM consensus_lease WHERE id = 1",
                [],
                |row| {
                    Ok(ConsensusLease {
                        seat: row.get(0)?,
                        mandate: row.get(1)?,
                        term: row.get(2)?,
                        expires_at_ms: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    /// Replace an observed lease only if it still matches, including renewals
    /// and releases that retain the same term.
    pub fn compare_and_set_consensus_lease(
        &self,
        before: Option<&ConsensusLease>,
        after: &ConsensusLease,
    ) -> Result<bool, OrbitError> {
        self.write(|tx| {
            let conn = tx.connection();
            let changed = match before {
                None => conn.execute(
                    "INSERT INTO consensus_lease (id, seat, mandate, term, expires_at_ms)
                     VALUES (1, ?1, ?2, ?3, ?4) ON CONFLICT(id) DO NOTHING",
                    params![after.seat, after.mandate, after.term, after.expires_at_ms],
                ),
                Some(before) => conn.execute(
                    "UPDATE consensus_lease SET seat = ?1, mandate = ?2, term = ?3, expires_at_ms = ?4
                     WHERE id = 1 AND seat = ?5 AND mandate = ?6 AND term = ?7 AND expires_at_ms = ?8",
                    params![
                        after.seat, after.mandate, after.term, after.expires_at_ms,
                        before.seat, before.mandate, before.term, before.expires_at_ms
                    ],
                ),
            }
            .map_err(sqlite_store_error)?;
            Ok(changed == 1)
        })
    }
}
