//! Concrete repository for the commit steps reserved tool calls record
//! (`audit_steps`), and the owner's resolution of a call whose outcome Orbit
//! did not observe.
//!
//! Steps are written by the host store's own write transactions (see
//! `driver/sqlite/commit_step.rs`), never here. Reached through
//! [`Snapshot::audit_step`] (read-only) and [`Tx::audit_step`] (read-write
//! inside [`crate::Store::write`]).

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::AuditOwnerResolution;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::marker::PhantomData;

use super::event::insert_on_connection;
use super::reservation::{consume_on_connection, exactly_one, get_on_connection};
use crate::contract::{
    AuditEffect, AuditEffectReceipt, AuditEventInsertParams, AuditInvocationFields,
    AuditOwnerResolved, AuditReservation, AuditStep, AuditStepOutcome, AuditStepRef,
    BundleWriteReceipt, PreparedBundleWrite,
};
use crate::driver::sqlite::codec::stamp;
use crate::driver::sqlite::commit_step::TASK_BUNDLE_STEP;
use crate::store::{Snapshot, Tx};

/// The SQL condition, on an `audit_events` row, that keeps it from pruning:
/// a step of its call is still prepared, so the call's account is not
/// settled even though it has a final row. A prepared task bundle write
/// always holds it, until its journal's recovery settles the step; a prepared
/// effect holds it until the owner records what they found.
pub(crate) const HELD_BY_PREPARED_STEP: &str = "EXISTS (SELECT 1 FROM audit_steps AS held \
     WHERE held.execution_id = audit_events.execution_id AND held.outcome = 'prepared' \
       AND (held.kind = 'task_bundle' OR audit_events.owner_finding IS NULL))";

/// Concrete audit-step repository scoped to a [`Snapshot`] (read-only) or a
/// [`Tx`] (read-write).
pub struct AuditStepRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> AuditStepRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> AuditStepRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Settle the reserved call `execution_id`, whose outcome Orbit did not
    /// observe, with the owner's finding: write the row `final_row` builds
    /// from its reservation as the call's one final row, marked as the
    /// owner's resolution, and remove the reservation, in this transaction.
    /// `final_row` may refuse the reservation; nothing is written then.
    ///
    /// A call that already has its row, as Orbit observed it, is settled
    /// only while an effect it began has no receipt: the owner's finding is
    /// then marked on that row, which no longer holds its steps from
    /// pruning. It is refused while a task bundle write of the call is still
    /// prepared, because that write's journal settles it. Otherwise a call
    /// with its row is not settled again: one the owner settled with the
    /// same finding is left as it is, and one settled with another finding,
    /// or whose outcome Orbit observed and holds nothing unknown, is refused,
    /// as is a call with neither a reservation nor a row.
    pub fn resolve_by_owner(
        &self,
        execution_id: &str,
        resolution: &AuditOwnerResolution,
        final_row: impl FnOnce(&AuditReservation) -> Result<AuditEventInsertParams, OrbitError>,
    ) -> Result<AuditOwnerResolved, OrbitError> {
        let recorded = self
            .conn
            .query_row(
                "SELECT 1 FROM audit_events WHERE execution_id = ?1",
                [execution_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(sqlite_store_error)?
            .is_some();
        let reservation = get_on_connection(self.conn, execution_id)?;
        let Some(reservation) = reservation.filter(|_| !recorded) else {
            return resolve_recorded(self.conn, execution_id, resolution);
        };
        let row = final_row(&reservation)?;
        if row.execution_id != execution_id {
            return Err(OrbitError::Store(format!(
                "the owner's resolution of '{execution_id}' built a row for '{}'",
                row.execution_id
            )));
        }
        let invocation = AuditInvocationFields {
            brokered_peer_pid: reservation.reservation.peer_pid,
            ..AuditInvocationFields::default()
        };
        insert_on_connection(self.conn, &row, invocation)?;
        let marked = self
            .conn
            .execute(
                "UPDATE audit_events SET owner_finding = ?2, owner_note = ?3
                 WHERE execution_id = ?1 AND owner_finding IS NULL",
                params![execution_id, resolution.finding.as_str(), resolution.note],
            )
            .map_err(sqlite_store_error)?;
        exactly_one(marked, "mark the owner's resolution", execution_id)?;
        consume_on_connection(self.conn, execution_id)?;
        Ok(AuditOwnerResolved::Resolved)
    }

    /// Give a write to the task bundle `target` its next generation and,
    /// when `execution_id` names a call whose reservation is in this store,
    /// its next step, as `prepared`: begun, with no receipt yet. Called
    /// under the bundle's write lock, before any file changes.
    pub(crate) fn prepare_bundle_write(
        &self,
        target: &str,
        execution_id: Option<&str>,
        code_path: &str,
    ) -> Result<PreparedBundleWrite, OrbitError> {
        let now = stamp(chrono::Utc::now());
        let generation: i64 = self
            .conn
            .query_row(
                "INSERT INTO task_bundle_generations (task_id, generation, updated_at)
                 VALUES (?1, 1, ?2)
                 ON CONFLICT (task_id) DO UPDATE
                     SET generation = generation + 1, updated_at = excluded.updated_at
                 RETURNING generation",
                params![target, now],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        let Some(execution_id) = execution_id else {
            return Ok(PreparedBundleWrite {
                generation,
                step: None,
            });
        };
        // No row: the call's reservation is in another database.
        let step: Option<i64> = self
            .conn
            .query_row(
                "INSERT INTO audit_steps
                     (execution_id, step, recorded_at, kind, code_path, target, generation, outcome)
                 SELECT ?1,
                        COALESCE((SELECT MAX(step) FROM audit_steps WHERE execution_id = ?1), 0)
                            + 1,
                        ?2, ?3, ?4, ?5, ?6, ?7
                 WHERE EXISTS (SELECT 1 FROM audit_reservations WHERE execution_id = ?1)
                 RETURNING step",
                params![
                    execution_id,
                    now,
                    TASK_BUNDLE_STEP,
                    code_path,
                    target,
                    generation,
                    AuditStepOutcome::Prepared.as_str(),
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        Ok(PreparedBundleWrite {
            generation,
            step: step.map(|step| AuditStepRef {
                execution_id: execution_id.to_owned(),
                step,
            }),
        })
    }

    /// Store the receipt that settles a prepared task bundle step.
    ///
    /// The same receipt again is accepted and changes nothing, so a
    /// recovery that stored it and then failed to remove its journal can
    /// run again. A step that says otherwise, or none at all, refuses the
    /// receipt: the caller keeps its journal as evidence.
    pub(crate) fn settle_bundle_write(
        &self,
        receipt: &BundleWriteReceipt<'_>,
    ) -> Result<(), OrbitError> {
        let BundleWriteReceipt {
            step,
            target,
            generation,
            outcome,
        } = *receipt;
        if outcome == AuditStepOutcome::Prepared {
            return Err(OrbitError::Store(format!(
                "a receipt for step {} of execution '{}' must say committed or aborted",
                step.step, step.execution_id
            )));
        }
        let settled = self
            .conn
            .execute(
                "UPDATE audit_steps SET outcome = ?6
                 WHERE execution_id = ?1 AND step = ?2 AND kind = ?3 AND target = ?4
                   AND generation = ?5 AND outcome = 'prepared'",
                params![
                    step.execution_id,
                    step.step,
                    TASK_BUNDLE_STEP,
                    target,
                    generation,
                    outcome.as_str(),
                ],
            )
            .map_err(sqlite_store_error)?;
        if settled == 1 {
            return Ok(());
        }
        let found: Option<(String, Option<String>, Option<i64>, String)> = self
            .conn
            .query_row(
                "SELECT kind, target, generation, outcome FROM audit_steps
                 WHERE execution_id = ?1 AND step = ?2",
                params![step.execution_id, step.step],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        let described = format!(
            "step {} of execution '{}' (task {target}, generation {generation})",
            step.step, step.execution_id
        );
        match found {
            Some((kind, Some(found_target), Some(found_generation), found_outcome))
                if kind == TASK_BUNDLE_STEP
                    && found_target == target
                    && found_generation == generation =>
            {
                if found_outcome == outcome.as_str() {
                    Ok(())
                } else {
                    Err(OrbitError::Store(format!(
                        "{described} already has the receipt '{found_outcome}'; the \
                         conflicting receipt '{}' is refused and the journal is kept",
                        outcome.as_str()
                    )))
                }
            }
            Some(_) => Err(OrbitError::Store(format!(
                "{described} is recorded for another write; the receipt is refused and the \
                 journal is kept"
            ))),
            None => Err(OrbitError::Store(format!(
                "{described} is not recorded in this store; the receipt is refused and the \
                 journal is kept"
            ))),
        }
    }

    /// Record `effect` on `target` as the next step of `execution_id`, as
    /// `prepared`, when that call's reservation is in this store. Called
    /// before the effect is attempted.
    pub(crate) fn prepare_effect(
        &self,
        effect: AuditEffect,
        target: &str,
        execution_id: &str,
        code_path: &str,
    ) -> Result<Option<AuditStepRef>, OrbitError> {
        // No row: the call's reservation is in another database.
        let step: Option<i64> = self
            .conn
            .query_row(
                "INSERT INTO audit_steps
                     (execution_id, step, recorded_at, kind, code_path, target, outcome)
                 SELECT ?1,
                        COALESCE((SELECT MAX(step) FROM audit_steps WHERE execution_id = ?1), 0)
                            + 1,
                        ?2, ?3, ?4, ?5, 'prepared'
                 WHERE EXISTS (SELECT 1 FROM audit_reservations WHERE execution_id = ?1)
                 RETURNING step",
                params![
                    execution_id,
                    stamp(chrono::Utc::now()),
                    effect.as_str(),
                    code_path,
                    target,
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        Ok(step.map(|step| AuditStepRef {
            execution_id: execution_id.to_owned(),
            step,
        }))
    }

    /// Store the receipt that settles a prepared effect step. The same
    /// receipt again changes nothing; a step that says otherwise, or is not
    /// this effect, refuses it. [`AuditEffectReceipt::Unknown`] is no receipt
    /// and is refused: the step stays prepared.
    pub(crate) fn settle_effect(
        &self,
        step: &AuditStepRef,
        effect: AuditEffect,
        receipt: &AuditEffectReceipt,
    ) -> Result<(), OrbitError> {
        let (outcome, text) = match receipt {
            AuditEffectReceipt::Made(text) => (AuditStepOutcome::Committed, text),
            AuditEffectReceipt::NotMade(text) => (AuditStepOutcome::Aborted, text),
            AuditEffectReceipt::Unknown => {
                return Err(OrbitError::Store(format!(
                    "step {} of execution '{}' has no receipt to store",
                    step.step, step.execution_id
                )));
            }
        };
        let settled = self
            .conn
            .execute(
                "UPDATE audit_steps SET outcome = ?4, receipt = ?5
                 WHERE execution_id = ?1 AND step = ?2 AND kind = ?3 AND outcome = 'prepared'",
                params![
                    step.execution_id,
                    step.step,
                    effect.as_str(),
                    outcome.as_str(),
                    text
                ],
            )
            .map_err(sqlite_store_error)?;
        if settled == 1 {
            return Ok(());
        }
        let found: Option<(String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT kind, outcome, receipt FROM audit_steps
                 WHERE execution_id = ?1 AND step = ?2",
                params![step.execution_id, step.step],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        let described = format!("step {} of execution '{}'", step.step, step.execution_id);
        match found {
            Some((kind, found_outcome, found_receipt))
                if kind == effect.as_str()
                    && found_outcome == outcome.as_str()
                    && found_receipt.as_deref() == Some(text.as_str()) =>
            {
                Ok(())
            }
            Some((kind, _, _)) if kind == effect.as_str() => Err(OrbitError::Store(format!(
                "{described} already has another receipt; this one is refused"
            ))),
            Some(_) => Err(OrbitError::Store(format!(
                "{described} records another effect; the receipt is refused"
            ))),
            None => Err(OrbitError::Store(format!(
                "{described} is not recorded in this store; the receipt is refused"
            ))),
        }
    }
}

impl<Access> AuditStepRepository<'_, Access> {
    /// The steps `execution_id` recorded, in order.
    pub fn list(&self, execution_id: &str) -> Result<Vec<AuditStep>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT execution_id, step, recorded_at, kind, code_path, target, generation,
                        outcome, receipt
                 FROM audit_steps WHERE execution_id = ?1 ORDER BY step",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map([execution_id], step_from_row)
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Those of `execution_ids` this store still keeps a record of: a held
    /// reservation or a final row. The steps another store keeps for such a
    /// call stay with that record.
    pub fn calls_on_record(&self, execution_ids: &[String]) -> Result<Vec<String>, OrbitError> {
        let ids =
            serde_json::to_string(execution_ids).map_err(|e| OrbitError::Store(e.to_string()))?;
        let mut statement = self
            .conn
            .prepare(
                "SELECT value FROM json_each(?1)
                 WHERE value IN (SELECT execution_id FROM audit_reservations)
                    OR value IN (SELECT execution_id FROM audit_events
                                 WHERE execution_id IS NOT NULL)",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map([ids], |row| row.get(0))
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

/// Delete the steps of the calls whose rows fall before `cutoff`, ahead of
/// pruning those rows: a call's steps go with its final row. Steps of a call
/// still reserved have no row and are never removed, and a row kept from
/// pruning (by a prepared step or a standing plugin load refusal) keeps its
/// row and its steps.
pub(crate) fn delete_steps_of_rows_before(
    conn: &Connection,
    cutoff: &str,
) -> Result<usize, OrbitError> {
    let held = super::held_from_pruning(conn)?;
    conn.execute(
        &format!(
            "DELETE FROM audit_steps WHERE execution_id IN (
                 SELECT execution_id FROM audit_events
                 WHERE timestamp < ?1 AND NOT {held})"
        ),
        [cutoff],
    )
    .map_err(sqlite_store_error)
}

/// Delete the steps of the calls whose final rows were just pruned.
pub(crate) fn delete_steps_of(
    conn: &Connection,
    execution_ids: &[String],
) -> Result<(), OrbitError> {
    let mut statement = conn
        .prepare("DELETE FROM audit_steps WHERE execution_id = ?1")
        .map_err(sqlite_store_error)?;
    for execution_id in execution_ids {
        statement
            .execute([execution_id])
            .map_err(sqlite_store_error)?;
    }
    Ok(())
}

/// A resolution for a call that holds no reservation: marked on its row
/// when an effect it began has no receipt, and otherwise accepted once more
/// only when the owner already settled it with the same finding.
fn resolve_recorded(
    conn: &Connection,
    execution_id: &str,
    resolution: &AuditOwnerResolution,
) -> Result<AuditOwnerResolved, OrbitError> {
    let row: Option<Option<String>> = conn
        .query_row(
            "SELECT owner_finding FROM audit_events WHERE execution_id = ?1",
            [execution_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_store_error)?;
    match row {
        None => Err(OrbitError::InvalidInput(format!(
            "no call with execution id '{execution_id}' is reserved or recorded"
        ))),
        Some(None) => mark_unknown_effects(conn, execution_id, resolution),
        Some(Some(finding)) if finding == resolution.finding.as_str() => {
            Ok(AuditOwnerResolved::AlreadyResolved)
        }
        Some(Some(finding)) => Err(OrbitError::InvalidInput(format!(
            "the call '{execution_id}' was already resolved as '{finding}'; a different \
             finding is refused"
        ))),
    }
}

/// Mark the owner's finding on the row of a recorded call that began an
/// effect with no receipt, or refuse when there is nothing unknown to
/// resolve or a task bundle write of the call is still settling.
fn mark_unknown_effects(
    conn: &Connection,
    execution_id: &str,
    resolution: &AuditOwnerResolution,
) -> Result<AuditOwnerResolved, OrbitError> {
    let (bundle_writes, effects): (i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(kind = ?2), 0), COALESCE(SUM(kind <> ?2), 0) FROM audit_steps
             WHERE execution_id = ?1 AND outcome = 'prepared'",
            params![execution_id, TASK_BUNDLE_STEP],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sqlite_store_error)?;
    if bundle_writes > 0 {
        return Err(OrbitError::InvalidInput(format!(
            "a task write of the call '{execution_id}' is still being settled; the next write \
             to that task settles it, and the call can be resolved after"
        )));
    }
    if effects == 0 {
        return Err(OrbitError::InvalidInput(format!(
            "the call '{execution_id}' was recorded as Orbit observed it; there is nothing \
             to resolve"
        )));
    }
    let marked = conn
        .execute(
            "UPDATE audit_events SET owner_finding = ?2, owner_note = ?3
             WHERE execution_id = ?1 AND owner_finding IS NULL",
            params![execution_id, resolution.finding.as_str(), resolution.note],
        )
        .map_err(sqlite_store_error)?;
    exactly_one(marked, "mark the owner's resolution", execution_id)?;
    Ok(AuditOwnerResolved::Resolved)
}

fn step_from_row(row: &Row<'_>) -> rusqlite::Result<AuditStep> {
    Ok(AuditStep {
        execution_id: row.get(0)?,
        step: row.get(1)?,
        recorded_at: crate::parse_timestamp_column(&row.get::<_, String>(2)?, 2)?,
        kind: row.get(3)?,
        code_path: row.get(4)?,
        target: row.get(5)?,
        generation: row.get(6)?,
        outcome: {
            let outcome: String = row.get(7)?;
            AuditStepOutcome::parse(&outcome).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    7,
                    rusqlite::types::Type::Text,
                    format!("unknown audit step outcome '{outcome}'").into(),
                )
            })?
        },
        receipt: row.get(8)?,
    })
}
