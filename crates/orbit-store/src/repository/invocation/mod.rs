//! Concrete repository for invocation traces (`invocations`,
//! `invocation_tasks`, `tool_calls`) and agent dispatch records
//! (`agent_executions`).
//!
//! Reached only through [`Snapshot::invocation`] (read-only) and
//! [`Tx::invocation`] (read-write inside [`crate::Store::write`]).

mod executions;
mod metrics;
mod records;

use rusqlite::Connection;
use std::marker::PhantomData;

use crate::store::{Snapshot, Tx};

pub(crate) use executions::{AgentExecutionSlotRow, ExecutionSlotKey};

/// Concrete invocation and agent-execution repository scoped to a [`Snapshot`]
/// (read-only) or a [`Tx`] (read-write).
pub struct InvocationRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> InvocationRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> InvocationRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }
}
