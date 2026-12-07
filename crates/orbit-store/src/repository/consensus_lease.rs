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
    /// The term an election granted, if any.
    pub elected_term: Option<u64>,
}

impl ConsensusLease {
    /// Whether an election granted the current term, which its holder then
    /// keeps to the end of its shift.
    pub fn elected(&self) -> bool {
        self.elected_term == Some(self.term)
    }
}

impl Store {
    pub fn consensus_lease(&self) -> Result<Option<ConsensusLease>, OrbitError> {
        self.read()?
            .connection()
            .query_row(
                "SELECT seat, mandate, term, expires_at_ms, elected_term FROM consensus_lease WHERE id = 1",
                [],
                |row| {
                    Ok(ConsensusLease {
                        seat: row.get(0)?,
                        mandate: row.get(1)?,
                        term: row.get(2)?,
                        expires_at_ms: row.get(3)?,
                        elected_term: row.get(4)?,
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
                    "INSERT INTO consensus_lease (id, seat, mandate, term, expires_at_ms, elected_term)
                     VALUES (1, ?1, ?2, ?3, ?4, ?5) ON CONFLICT(id) DO NOTHING",
                    params![
                        after.seat, after.mandate, after.term, after.expires_at_ms,
                        after.elected_term
                    ],
                ),
                Some(before) => conn.execute(
                    "UPDATE consensus_lease
                     SET seat = ?1, mandate = ?2, term = ?3, expires_at_ms = ?4, elected_term = ?5
                     WHERE id = 1 AND seat = ?6 AND mandate = ?7 AND term = ?8
                       AND expires_at_ms = ?9 AND elected_term IS ?10",
                    params![
                        after.seat, after.mandate, after.term, after.expires_at_ms,
                        after.elected_term, before.seat, before.mandate, before.term,
                        before.expires_at_ms, before.elected_term
                    ],
                ),
            }
            .map_err(sqlite_store_error)?;
            Ok(changed == 1)
        })
    }
}
