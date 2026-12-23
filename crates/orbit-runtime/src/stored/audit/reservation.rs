//! Audit reservations a mutating tool call made before it ran and has not
//! completed: what each one is, and the resolution pass store maintenance
//! runs over them.
//!
//! A reservation completes with its call's `audit_events` row in one
//! transaction. One still held is either `pending`, its process still alive
//! (running the call, or a long-lived server whose completion failed), or
//! `unresolved`, its process ended before recording an outcome. Whether an
//! unresolved call's change was made is not known, so no pass turns it into
//! a row and nothing runs the call again. Each one shows the commits its call
//! recorded as steps; the operator checks the call's effect and settles it
//! with [`Stored::resolve_audit_reservation_by_owner`], which writes its one
//! final row as the owner's finding, never as an outcome Orbit observed.
//!
//! A call that completed can still hold a step with no receipt: an effect
//! outside Orbit's databases whose answer never came back. Its row and steps
//! are kept, listed by [`Stored::calls_held_by_unknown_steps`], until the
//! owner records what they found on that row.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::process::identity::{ProcessLiveness, probe_process_liveness};
use orbit_store::AuditStepScope;
use orbit_store::contract::{
    AuditEventInsertParams, AuditOwnerResolved, AuditReservation, AuditStep,
};
use orbit_types::telemetry::{AuditEvent, AuditOwnerFinding, AuditOwnerResolution};
use serde::Serialize;
use std::collections::BTreeSet;
use std::ffi::OsStr;

use crate::stored::Stored;

pub use orbit_store::contract::AuditStepOutcome;

/// Where a held reservation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditReservationState {
    /// The reserving process is still alive: it may still be running the
    /// call, or it finished the call without recording its row.
    Pending,
    /// The reserving process ended without recording the call's outcome;
    /// its change may or may not have been made.
    Unresolved,
}

/// One held reservation, where it stands now, and the commits its call
/// recorded so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldAuditReservation {
    pub reservation: AuditReservation,
    pub state: AuditReservationState,
    /// The call's steps, in the order they were recorded: its host-store
    /// commits, its task bundle writes with their receipts or none yet, and
    /// its commits to the task registry and the recovery authority, which
    /// those stores keep beside the commits. Evidence only when
    /// [`AuditReservation::records_steps`] is set; a reservation made before
    /// steps existed has none, whatever its call did.
    pub steps: Vec<AuditStep>,
}

/// A call that completed with its row while a step of it has no receipt,
/// and all its steps.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldAuditCall {
    pub event: AuditEvent,
    /// The call's steps, in the order they were recorded, as
    /// [`HeldAuditReservation::steps`] lists them.
    pub steps: Vec<AuditStep>,
}

/// What one resolution pass changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct AuditReservationPass {
    /// Reservations deleted because their own call's row already exists.
    pub cleared: u64,
    /// Reservations newly marked unresolved.
    pub marked_unresolved: u64,
}

impl Stored {
    /// Every held reservation, oldest first, with its state judged now. A
    /// reservation is unresolved once marked, or when it names this host and
    /// its process has ended; this read writes nothing.
    pub fn held_audit_reservations(&self) -> Result<Vec<HeldAuditReservation>, OrbitError> {
        let host = self.audit_host();
        let snapshot = self.stores().host_store().read()?;
        snapshot
            .audit_reservation()
            .list()?
            .into_iter()
            .map(|reservation| {
                let state = if is_unresolved(&reservation, host.as_deref()) {
                    AuditReservationState::Unresolved
                } else {
                    AuditReservationState::Pending
                };
                let steps = self.call_steps(&snapshot, &reservation.reservation.execution_id)?;
                Ok(HeldAuditReservation {
                    reservation,
                    state,
                    steps,
                })
            })
            .collect()
    }

    /// Every call that completed with its row while a step of it has no
    /// receipt, oldest first, with its steps.
    pub fn calls_held_by_unknown_steps(&self) -> Result<Vec<HeldAuditCall>, OrbitError> {
        let snapshot = self.stores().host_store().read()?;
        snapshot
            .audit_event()
            .held_by_unknown_steps()?
            .into_iter()
            .map(|event| {
                let steps = self.call_steps(&snapshot, &event.execution_id)?;
                Ok(HeldAuditCall { event, steps })
            })
            .collect()
    }

    /// Settle the call `execution_id` with what the owner found it did. An
    /// unresolved call gets its one final row, marked as the owner's
    /// resolution and not an outcome Orbit observed, and its reservation is
    /// removed, in one transaction; its steps stay with that row. A call
    /// that completed while an effect it began has no receipt gets the
    /// finding marked on its row, which then prunes with its steps.
    ///
    /// A call whose process may still be running it is refused, as is one
    /// already settled with another finding, or recorded as Orbit observed it
    /// with nothing unknown; a repeat with the same finding changes nothing.
    /// Nothing runs the call.
    pub fn resolve_audit_reservation_by_owner(
        &self,
        execution_id: &str,
        resolution: &AuditOwnerResolution,
    ) -> Result<AuditOwnerResolved, OrbitError> {
        let host = self.audit_host();
        // Audit bookkeeping, not a change of the call that may surround it.
        let _bookkeeping = AuditStepScope::paused();
        self.stores().host_store().write(|tx| {
            tx.audit_step()
                .resolve_by_owner(execution_id, resolution, |reservation| {
                    if !is_unresolved(reservation, host.as_deref()) {
                        return Err(OrbitError::InvalidInput(format!(
                            "the call '{execution_id}' is still pending: its process may still \
                             be running it. Resolve it once that process has ended."
                        )));
                    }
                    Ok(owner_resolved_row(reservation, resolution.finding))
                })
        })
    }

    /// Resolve held reservations: delete one whose call's row already
    /// exists, and mark one unresolved, once, when it names this host and its
    /// process has ended. Each reservation is decided in its own write
    /// transaction that rereads it, so a repeated or concurrent pass changes
    /// nothing further. It writes no `audit_events` row and runs nothing.
    pub fn resolve_audit_reservations(&self) -> Result<AuditReservationPass, OrbitError> {
        let host = self.audit_host();
        let store = self.stores().host_store();
        let held = store.read()?.audit_reservation().list()?;
        let mut pass = AuditReservationPass::default();
        for reservation in &held {
            let ended = process_ended(reservation, host.as_deref());
            let execution_id = reservation.reservation.execution_id.as_str();
            let outcome = store.write(|tx| {
                let Some(current) = tx.audit_reservation().get(execution_id)? else {
                    return Ok(Resolution::Unchanged);
                };
                if tx
                    .audit_event()
                    .completes_reservation(&current.reservation)?
                {
                    // Counted only when this pass's delete removed it.
                    return Ok(if tx.audit_reservation().delete(execution_id)? {
                        Resolution::Cleared
                    } else {
                        Resolution::Unchanged
                    });
                }
                if ended
                    && current.unresolved_at.is_none()
                    && tx
                        .audit_reservation()
                        .mark_unresolved(execution_id, Utc::now())?
                {
                    return Ok(Resolution::Marked);
                }
                Ok(Resolution::Unchanged)
            })?;
            match outcome {
                Resolution::Cleared => pass.cleared += 1,
                Resolution::Marked => pass.marked_unresolved += 1,
                Resolution::Unchanged => {}
            }
        }
        Ok(pass)
    }

    /// Delete the steps the task registry and the recovery authority keep
    /// that were recorded before `cutoff`, except those of calls this host
    /// store still keeps a record of: a held reservation or a final row. A
    /// call's steps there go once its final row has been pruned, including
    /// any an interrupted earlier pass left. Returns how many went.
    pub fn prune_store_audit_steps(&self, cutoff: &DateTime<Utc>) -> Result<usize, OrbitError> {
        let on_record = |calls: &[String]| {
            self.stores()
                .host_store()
                .read()?
                .audit_step()
                .calls_on_record(calls)
        };
        let tasks = self.stores().tasks();
        let mut pruned = 0;
        let calls = tasks.registry_audit_step_calls_before(cutoff)?;
        if !calls.is_empty() {
            pruned += tasks.prune_registry_audit_steps(cutoff, &on_record(&calls)?)?;
        }
        if let Some(authority) = self.existing_recovery_authority()? {
            let calls = authority.audit_step_calls_before(cutoff)?;
            if !calls.is_empty() {
                pruned += authority.prune_audit_steps(cutoff, &on_record(&calls)?)?;
            }
        }
        Ok(pruned)
    }

    /// `execution_id`'s steps from the host store, the task registry and the
    /// recovery authority, in the order they were recorded.
    fn call_steps(
        &self,
        snapshot: &orbit_store::Snapshot<'_>,
        execution_id: &str,
    ) -> Result<Vec<AuditStep>, OrbitError> {
        let mut steps = snapshot.audit_step().list(execution_id)?;
        steps.extend(self.stores().tasks().registry_audit_steps(execution_id)?);
        steps.extend(self.authority_audit_steps(execution_id)?);
        steps.sort_by_key(|step| step.recorded_at);
        Ok(steps)
    }

    /// The host name this process's audit rows and reservations carry.
    fn audit_host(&self) -> Option<String> {
        self.base()
            .env()
            .hostname()
            .and_then(OsStr::to_str)
            .map(ToOwned::to_owned)
    }
}

enum Resolution {
    Cleared,
    Marked,
    Unchanged,
}

/// Whether a held reservation is unresolved: marked so, or its process is
/// known to have ended.
fn is_unresolved(reservation: &AuditReservation, host: Option<&str>) -> bool {
    reservation.unresolved_at.is_some() || process_ended(reservation, host)
}

/// The final row of a call the owner settled: the reservation's identity
/// and correlation, and the status the finding gives. Nothing Orbit did not
/// observe is filled in: no output, duration, working directory or session.
fn owner_resolved_row(
    reservation: &AuditReservation,
    finding: AuditOwnerFinding,
) -> AuditEventInsertParams {
    let held = &reservation.reservation;
    AuditEventInsertParams {
        execution_id: held.execution_id.clone(),
        command: "tool".to_string(),
        subcommand: Some(held.entry_point.clone()),
        tool_name: Some(held.tool_name.clone()),
        target_type: Some("tool".to_string()),
        target_id: Some(held.tool_name.clone()),
        role: held.role.clone(),
        status: finding.status(),
        exit_code: i32::from(finding != AuditOwnerFinding::Made),
        duration_ms: 0,
        working_directory: String::new(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: held.host.clone(),
        pid: held.pid,
        session_id: None,
        workspace_id: held.workspace_id.clone(),
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: BTreeSet::new(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: held.task_id.clone(),
        job_run_id: held.job_run_id.clone(),
        activity_id: held.activity_id.clone(),
        step_index: None,
    }
}

/// Whether the reservation's process is known to have ended. Only a
/// reservation that names this host as its audit rows do (`HOSTNAME`, unset
/// on both sides alike) is judged; a pid that may still be the same process
/// (alive, not probeable, or recorded in another pid namespace) is not.
fn process_ended(reservation: &AuditReservation, host: Option<&str>) -> bool {
    let held = &reservation.reservation;
    held.host.as_deref() == host
        && probe_process_liveness(held.pid, held.pid_start_time.as_deref())
            == ProcessLiveness::Exited
}
