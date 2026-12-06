use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;

use crate::Store;

const BATCH_SIZE: usize = 256;

/// Assign hub identities to historical reports in independent transactions.
/// Each committed mapping is the resume marker. Live writes assign missing
/// mappings in their own transactions using the same SQLite allocator.
pub fn backfill_friction_identities(store: &Store) -> Result<usize, OrbitError> {
    let mut assigned = 0;
    loop {
        let batch = backfill_batch(store, BATCH_SIZE)?;
        assigned += batch;
        if batch < BATCH_SIZE {
            return Ok(assigned);
        }
    }
}

fn backfill_batch(store: &Store, limit: usize) -> Result<usize, OrbitError> {
    store.write(|tx| {
        tx.connection()
            .execute(
                "INSERT INTO friction_identity (workspace_id, friction_id)
                 SELECT r.workspace_id, r.friction_id FROM friction_records r
                 WHERE NOT EXISTS (
                     SELECT 1 FROM friction_identity i
                     WHERE i.workspace_id = r.workspace_id AND i.friction_id = r.friction_id
                 )
                 ORDER BY r.workspace_id, r.friction_id
                 LIMIT ?1",
                [limit],
            )
            .map_err(sqlite_store_error)
    })
}
