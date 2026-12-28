//! Where a dispatch's reservation and final row are written.

use orbit_common::OrbitError;
use orbit_store::contract::{
    AuditCallKey, AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
};
use orbit_store::{AuditStepScope, Store};
use std::path::PathBuf;

#[cfg(unix)]
use crate::runtime::plugin::report_audit_row;
use crate::runtime::stored::ReportDelivery;
use crate::runtime::{StoreHost, Stored};

/// Where an audited dispatch writes: a mutating call's reservation before the
/// tool runs, and the final row after it.
pub(in crate::adapter::command::dispatch::execute) trait AuditRecorder {
    /// Record `reservation` in its own committed transaction, claiming
    /// `call_key` for it in the same one.
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError>;

    /// Insert the final row and delete the call's reservation in one
    /// transaction.
    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError>;

    /// Insert the final row of a call that made no reservation. `delivery`
    /// is how a report of it travels to the run's broker.
    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError>;

    /// The audit database these writes go to, for a refusal that names it.
    fn database_path(&mut self) -> Option<PathBuf>;

    /// Whether these writes go to a run's host as the caller's reports,
    /// which reserve nothing: a call that runs in the caller is reported
    /// once it ends.
    fn reports_to_host(&mut self) -> bool {
        false
    }
}

/// Where one dispatch's audit writes go: `recorder`, or, when another
/// process owns this one's stores, that host as this process's reports.
/// Nothing here opens the stores to write then.
pub(super) enum Recording<R> {
    Local(R),
    #[cfg(unix)]
    Host(StoreHost),
}

impl<R: AuditRecorder> Recording<R> {
    pub(super) fn for_process(store_host: Option<StoreHost>, recorder: R) -> Self {
        #[cfg(unix)]
        if let Some(host) = store_host {
            return Self::Host(host);
        }
        let _ = store_host;
        Self::Local(recorder)
    }
}

impl<R: AuditRecorder> AuditRecorder for Recording<R> {
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.reserve(reservation, call_key),
            #[cfg(unix)]
            Self::Host(_) => Err(OrbitError::Store(format!(
                "tool '{}' did not run: this process reports its calls to the host that owns \
                 its stores and holds no audit reservation",
                reservation.tool_name
            ))),
        }
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.complete(params, invocation),
            #[cfg(unix)]
            Self::Host(host) => report_audit_row(host, params, ReportDelivery::fresh()),
        }
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.record(params, invocation, delivery),
            #[cfg(unix)]
            Self::Host(host) => report_audit_row(host, params, delivery),
        }
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        match self {
            Self::Local(recorder) => recorder.database_path(),
            #[cfg(unix)]
            Self::Host(_) => None,
        }
    }

    fn reports_to_host(&mut self) -> bool {
        match self {
            Self::Local(recorder) => recorder.reports_to_host(),
            #[cfg(unix)]
            Self::Host(_) => true,
        }
    }
}

/// An [`AuditRecorder`] over a host store `open` returns for each write.
pub(in crate::adapter::command::dispatch::execute) struct StoreAuditRecorder<F>(
    pub(in crate::adapter::command::dispatch::execute) F,
);

impl<F> AuditRecorder for StoreAuditRecorder<F>
where
    F: FnMut() -> Result<Store, OrbitError>,
{
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| {
            tx.audit_reservation().insert(reservation)?;
            match call_key {
                Some(key) => tx.audit_call_key().claim(key, &reservation.execution_id),
                None => Ok(()),
            }
        })
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| {
            tx.audit_event()
                .insert_with_invocation(params, invocation)?;
            tx.audit_reservation().consume(&params.execution_id)
        })
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        _delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| tx.audit_event().insert_with_invocation(params, invocation))
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        (self.0)().ok()?.database_path()
    }
}

/// The runtime's own store, through its write-free path when the runtime
/// may not open the store for writes.
impl AuditRecorder for &Stored {
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        self.reserve_audit_record(reservation, call_key)
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        self.complete_reserved_audit_record(params, invocation)
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        self.record_audit_event_reporting(params, invocation, delivery)
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        Some(self.base().persistence().audit_db.clone())
    }

    fn reports_to_host(&mut self) -> bool {
        Stored::reports_to_host(self)
    }
}

/// Write the final row: with the reservation's delete when the call made one.
/// The row is audit bookkeeping, never a step of a call this one is nested
/// in.
pub(super) fn persist_audit<R: AuditRecorder>(
    recorder: &mut R,
    reserved: bool,
    params: &AuditEventInsertParams,
    invocation: AuditInvocationFields<'_>,
    delivery: ReportDelivery,
) -> Result<(), OrbitError> {
    let _bookkeeping = AuditStepScope::paused();
    if reserved {
        recorder.complete(params, invocation)
    } else {
        recorder.record(params, invocation, delivery)
    }
}
