use orbit_common::OrbitError;
use rusqlite::Connection;
use std::time::{Duration, Instant};

use crate::driver::sqlite::host::read_pool::ReadPool;
use crate::driver::sqlite::host::read_pool::probe::{
    MAX_IDLE_READERS, MAX_OPEN_READERS, READER_CEILING, checkin, checkout_within, close_retired,
    new_pool, open_count, retire_idle, shelve,
};

/// A wait that has already expired when the checkout starts.
const NO_WAIT: Duration = Duration::ZERO;

/// A wait short enough for a test to sit through.
const SHORT_WAIT: Duration = Duration::from_millis(50);

fn check_out(pool: &ReadPool, count: usize) -> Vec<(u64, Connection)> {
    (0..count)
        .map(|_| checkout_within(pool, NO_WAIT, SHORT_WAIT).expect("check out"))
        .collect()
}

/// A reader chosen for closing keeps its slot until the close completes,
/// so a checkout whose wait expires in between cannot open a 33rd live
/// connection. The soft wait, the busy refusal and the recovery once the
/// reader closes all still hold.
#[test]
fn a_retiring_reader_still_counts_against_the_ceiling() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("pool.db");
    Connection::open(&path).expect("create the database");
    let pool = new_pool(path);

    // The soft wait holds a checkout back until it expires.
    let mut held = check_out(&pool, MAX_OPEN_READERS);
    let started = Instant::now();
    held.push(checkout_within(&pool, SHORT_WAIT, Duration::from_secs(5)).expect("past the bound"));
    assert!(started.elapsed() >= SHORT_WAIT);
    held.extend(check_out(&pool, READER_CEILING - held.len()));
    assert_eq!(open_count(&pool), READER_CEILING);

    // The check-in has chosen to close its reader but has not closed it.
    let (generation, conn) = held.pop().expect("a reader");
    let retired = shelve(&pool, generation, conn).expect("over the bound, so it closes");
    let refused = checkout_within(&pool, NO_WAIT, SHORT_WAIT);
    assert!(matches!(refused, Err(OrbitError::StorageLockBusy { .. })));
    assert_eq!(open_count(&pool), READER_CEILING);

    // Closing it frees its slot.
    close_retired(&pool, vec![retired]);
    assert_eq!(open_count(&pool), READER_CEILING - 1);
    // Idle readers being cleared hold their slots the same way.
    while open_count(&pool) > MAX_OPEN_READERS {
        let (generation, conn) = held.pop().expect("a reader");
        checkin(&pool, generation, conn);
    }
    for (generation, conn) in held.drain(..MAX_IDLE_READERS) {
        assert!(shelve(&pool, generation, conn).is_none());
    }
    let cleared = retire_idle(&pool);
    assert_eq!(cleared.len(), MAX_IDLE_READERS);
    assert_eq!(open_count(&pool), MAX_OPEN_READERS);
    close_retired(&pool, cleared);
    assert_eq!(open_count(&pool), MAX_OPEN_READERS - MAX_IDLE_READERS);

    // A freed slot is usable again.
    checkout_within(&pool, NO_WAIT, SHORT_WAIT).expect("recovers");
}
