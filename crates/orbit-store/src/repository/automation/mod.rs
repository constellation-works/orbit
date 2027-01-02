//! Concrete repository for host automation records.

pub(super) mod checkpoint;
pub(super) mod codec;
mod read;
mod write;

use orbit_types::workflow::automation::Delivery;
use rusqlite::Connection;
use std::marker::PhantomData;

use crate::store::{Snapshot, Tx};

/// Host automation records scoped to a snapshot or write transaction.
pub struct AutomationRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> AutomationRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 't> AutomationRepository<'a, Tx<'t>> {
    pub(crate) fn for_tx(tx: &'a Tx<'t>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }
}

fn record_id(delivery: &Delivery) -> String {
    intent_id(&delivery.key, &delivery.after.commit)
}

fn intent_id(key: &str, after: &str) -> String {
    format!("{key}:{after}")
}

#[cfg(test)]
mod tests;
