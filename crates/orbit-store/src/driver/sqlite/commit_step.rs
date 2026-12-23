//! Commit evidence for a reserved tool call (`audit_steps`), in each of
//! Orbit's SQLite stores.
//!
//! While a dispatch that reserved its audit record runs, it holds an
//! [`AuditStepScope`] on its thread. Every write transaction on that thread
//! that changes a row then inserts one step for the call inside the same
//! transaction, in the database it changes, so a step exists exactly when its
//! commit does: the commit and its step land or roll back together, and a
//! step that cannot be written refuses the commit. A transaction that changes
//! nothing records nothing, and one on another thread is not this call's to
//! record. The host store (`orbit.db`) records a step only when it holds the
//! call's reservation; the task registry and the recovery authority keep
//! their steps in their own `audit_steps`, beside the commits they record.
//!
//! Audit bookkeeping (the reservation, the final row) is written under a
//! [`AuditStepScope::paused`] frame, so a nested call's reservation or
//! completion is never recorded as a step of the call around it.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, OptionalExtension, params};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::panic::Location;

use crate::contract::{AuditStep, AuditStepOutcome};
use crate::driver::sqlite::codec::stamp;

/// The `kind` of a step a host-store write transaction records.
pub(crate) const STORE_COMMIT_STEP: &str = "store_commit";

/// The `kind` of a step a task bundle write records: prepared before any
/// file changes, settled by its receipt.
pub(crate) const TASK_BUNDLE_STEP: &str = "task_bundle";

/// The `kind` of a step a task registry write transaction records.
pub(crate) const REGISTRY_COMMIT_STEP: &str = "registry_commit";

/// The `kind` of a step a recovery authority write transaction records.
pub(crate) const AUTHORITY_COMMIT_STEP: &str = "authority_commit";

thread_local! {
    /// The step frames on this thread, innermost last: a call's execution id,
    /// or `None` where audit bookkeeping writes.
    static FRAMES: RefCell<Vec<Option<String>>> = const { RefCell::new(Vec::new()) };
}

/// Where this thread's host-store write transactions record their steps
/// while the value lives. Frames nest; drop them in the reverse order they
/// were made, as scoped values are.
#[must_use = "the frame ends when this value is dropped"]
pub struct AuditStepScope {
    /// A frame belongs to the thread that made it.
    _thread: PhantomData<*const ()>,
}

impl AuditStepScope {
    /// Record a step under `execution_id` for every write transaction on
    /// this thread that changes a row, until this value is dropped.
    pub fn record_for(execution_id: &str) -> Self {
        Self::push(Some(execution_id.to_owned()))
    }

    /// Record no step until this value is dropped: audit bookkeeping, which
    /// is not a change the surrounding call made.
    pub fn paused() -> Self {
        Self::push(None)
    }

    fn push(frame: Option<String>) -> Self {
        FRAMES.with(|frames| frames.borrow_mut().push(frame));
        Self {
            _thread: PhantomData,
        }
    }
}

impl Drop for AuditStepScope {
    fn drop(&mut self) {
        FRAMES.with(|frames| {
            frames.borrow_mut().pop();
        });
    }
}

/// The execution id this thread's write transactions record steps under now.
pub(crate) fn current() -> Option<String> {
    FRAMES.with(|frames| frames.borrow().last().cloned().flatten())
}

/// Insert the next step of `execution_id`, written by `code_path`, on the
/// transaction's connection when that database holds the call's
/// reservation. A step that cannot be written is an error, so the commit it
/// records rolls back with it.
pub(crate) fn record_step(
    conn: &Connection,
    execution_id: &str,
    code_path: &Location<'_>,
) -> Result<(), OrbitError> {
    let inserted = conn
        .execute(
            "INSERT INTO audit_steps (execution_id, step, recorded_at, kind, code_path)
             SELECT ?1,
                    COALESCE((SELECT MAX(step) FROM audit_steps WHERE execution_id = ?1), 0) + 1,
                    ?2, ?3, ?4
             WHERE EXISTS (SELECT 1 FROM audit_reservations WHERE execution_id = ?1)",
            params![
                execution_id,
                stamp(chrono::Utc::now()),
                STORE_COMMIT_STEP,
                format!("{}:{}", code_path.file(), code_path.line()),
            ],
        )
        .map_err(sqlite_store_error)?;
    // No row: the reservation is in another database.
    if inserted <= 1 {
        Ok(())
    } else {
        Err(OrbitError::Store(format!(
            "could not record the commit step of execution '{execution_id}': the write changed \
             {inserted} rows, not one; the commit is refused"
        )))
    }
}

/// Insert the next step of the call this thread records for, if one is, on
/// `conn`'s open write transaction in a store other than the host's, when
/// the transaction changed a row since `changes_before`. The step is kept in
/// that store's own `audit_steps`, numbered after the call's earlier steps
/// there. A step that cannot be written is an error, so the commit it
/// records rolls back with it.
pub(crate) fn record_store_step(
    conn: &Connection,
    changes_before: u64,
    kind: &str,
    code_path: &Location<'_>,
) -> Result<(), OrbitError> {
    let Some(execution_id) = current() else {
        return Ok(());
    };
    if conn.total_changes() == changes_before {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO audit_steps (execution_id, step, recorded_at, kind, code_path)
         SELECT ?1,
                COALESCE((SELECT MAX(step) FROM audit_steps WHERE execution_id = ?1), 0) + 1,
                ?2, ?3, ?4",
        params![
            execution_id,
            stamp(chrono::Utc::now()),
            kind,
            format!("{}:{}", code_path.file(), code_path.line()),
        ],
    )
    .map_err(sqlite_store_error)?;
    Ok(())
}

/// The steps `execution_id` committed to a store other than the host's, in
/// order. A store whose schema predates steps holds none.
pub(crate) fn list_store_steps(
    conn: &Connection,
    execution_id: &str,
) -> Result<Vec<AuditStep>, OrbitError> {
    if !has_store_steps(conn)? {
        return Ok(Vec::new());
    }
    let mut statement = conn
        .prepare(
            "SELECT execution_id, step, recorded_at, kind, code_path
             FROM audit_steps WHERE execution_id = ?1 ORDER BY step",
        )
        .map_err(sqlite_store_error)?;
    let rows = statement
        .query_map([execution_id], |row| {
            Ok(AuditStep {
                execution_id: row.get(0)?,
                step: row.get(1)?,
                recorded_at: crate::parse_timestamp_column(&row.get::<_, String>(2)?, 2)?,
                kind: row.get(3)?,
                code_path: row.get(4)?,
                target: None,
                generation: None,
                outcome: AuditStepOutcome::Committed,
                receipt: None,
            })
        })
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

/// The calls with a step recorded in a store other than the host's before
/// `cutoff`.
pub(crate) fn store_step_calls_before(
    conn: &Connection,
    cutoff: &str,
) -> Result<Vec<String>, OrbitError> {
    if !has_store_steps(conn)? {
        return Ok(Vec::new());
    }
    let mut statement = conn
        .prepare("SELECT DISTINCT execution_id FROM audit_steps WHERE recorded_at < ?1")
        .map_err(sqlite_store_error)?;
    let rows = statement
        .query_map([cutoff], |row| row.get(0))
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

/// Delete the steps recorded in a store other than the host's before
/// `cutoff`, except those of the calls in `held`, whose records the host
/// store still keeps. Returns how many went.
pub(crate) fn prune_store_steps(
    conn: &Connection,
    cutoff: &str,
    held: &[String],
) -> Result<usize, OrbitError> {
    if !has_store_steps(conn)? {
        return Ok(0);
    }
    let held = serde_json::to_string(held).map_err(|e| OrbitError::Store(e.to_string()))?;
    conn.execute(
        "DELETE FROM audit_steps
         WHERE recorded_at < ?1
           AND execution_id NOT IN (SELECT value FROM json_each(?2))",
        params![cutoff, held],
    )
    .map_err(sqlite_store_error)
}

fn has_store_steps(conn: &Connection) -> Result<bool, OrbitError> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'audit_steps'",
        [],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
    .map_err(sqlite_store_error)
}
