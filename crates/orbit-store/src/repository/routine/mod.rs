//! Host-local routine cursor, fire, pause, circuit-breaker and pass records.

mod breaker;
mod cursor;
mod fingerprint;
mod fires;
mod pass_history;
mod pause;

use rusqlite::Connection;

use crate::contract::{
    RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState, RoutineCursor,
    RoutineFireIntentParams, RoutineFireRecord, RoutineFireState, RoutinePassSpan, RoutinePassView,
    RoutinePauseRecord, RoutineSlotAttempts,
};
use crate::store::{Snapshot, Tx};

/// Routine records in a host-store snapshot or write transaction.
pub struct RoutineRepository<'a, Access> {
    conn: &'a Connection,
    access: &'a Access,
}

impl<'a, 's> RoutineRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            access: snapshot,
        }
    }
}

impl<'a, 'tx> RoutineRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            access: tx,
        }
    }
}
