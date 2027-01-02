//! Concrete repository for v2 workflow audit envelopes (`v2_audit_events`).
//!
//! Reached only through [`Snapshot::v2_audit`] (read-only) and [`Tx::v2_audit`]
//! (read-write inside [`crate::Store::write`]). Multi-statement reads (`tail`,
//! `kind_forward_payloads`) inherit the `BEGIN DEFERRED` snapshot that
//! [`crate::Store::read`] opens.

mod query;
mod read;
mod rows;
mod write;

use rusqlite::Connection;
use std::marker::PhantomData;

use crate::store::{Snapshot, Tx};

pub(crate) use read::V2AuditRunEventRow;

/// Concrete v2 audit-event repository scoped to a [`Snapshot`] (read-only) or a
/// [`Tx`] (read-write).
pub struct V2AuditRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> V2AuditRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> V2AuditRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }
}

#[cfg(test)]
mod rendezvous;
#[cfg(test)]
mod tests;
