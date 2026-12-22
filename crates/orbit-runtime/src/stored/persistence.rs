//! Roots, persistence readiness, and audit stores.

use orbit_common::OrbitError;
use orbit_store::contract::{
    AuditCallKey, AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
    V2AuditEventFilter, V2AuditEventRow,
};
use orbit_store::{Store, workspace_id_for_orbit_dir};

use crate::base::Base;
use crate::base::binding::selected_explicit_root_workspace_id;
use crate::stored::{ReportDelivery, Stored};

impl Base {
    pub fn ensure_persistence_ready(&self) -> Result<(), OrbitError> {
        orbit_store::Store::ensure_sqlite_store_ready(&self.persistence().audit_db)
    }

    /// Identity used by this runtime's workspace-partitioned stores. A
    /// selected explicit root uses its logical workspace binding; a checkout
    /// uses its persisted partition ID, which may differ from the logical ID.
    pub fn workspace_id(&self) -> Result<String, OrbitError> {
        if let Some(id) = selected_explicit_root_workspace_id(
            self.global_root_path(),
            &self.paths().orbit_dir,
            self.workspace_runtime_binding(),
        ) {
            return Ok(id.to_owned());
        }
        workspace_id_for_orbit_dir(&self.paths().orbit_dir)
    }

    /// The logical workspace this runtime serves: its binding's, or the
    /// store identity of a runtime opened without one. A process that hands a
    /// call to another runtime names its workspace with this, and the
    /// receiver compares it with [`Self::serves_workspace`].
    pub fn logical_workspace_id(&self) -> Result<String, OrbitError> {
        match self.workspace_runtime_binding() {
            Some(binding) => Ok(binding.logical_workspace_id.clone()),
            None => self.workspace_id(),
        }
    }

    /// Whether `workspace` names the workspace this runtime serves, by its
    /// store identity, its logical id or its checkout's partition id.
    pub fn serves_workspace(&self, workspace: &str) -> bool {
        self.workspace_id().is_ok_and(|id| id == workspace)
            || self.workspace_runtime_binding().is_some_and(|binding| {
                binding.logical_workspace_id == workspace || binding.task_partition_id == workspace
            })
    }

    /// Check write readiness at the configured path without recreating or
    /// migrating the database, independently of cached runtime connections.
    pub fn check_sqlite_store_writable(&self) -> Result<(), OrbitError> {
        Store::check_path_writable(&self.persistence().audit_db)
    }
}

impl Stored {
    pub fn sqlite_store(&self) -> Result<Store, OrbitError> {
        Ok(self.stores().host.clone())
    }

    /// The host this process reports its audit rows to instead of writing
    /// them: the run's host when it runs inside an agent's run, beside the
    /// run's broker, or the host that spawned the confined plugin backend it
    /// descends from. That host owns the audit database, and the stores open
    /// write-free.
    pub fn store_host(&self) -> Option<&crate::StoreHost> {
        self.base().store_host()
    }

    /// Whether this process reports its audit rows to the host that owns its
    /// stores rather than writing them. Such a process reserves nothing:
    /// what it runs is reported once it ends.
    pub fn reports_to_host(&self) -> bool {
        self.store_host().is_some()
    }

    /// Persist native CLI and tool-dispatch telemetry without widening a
    /// foreign-generation reader's state access or running database migrations.
    /// Inside an agent's run the row goes to the run's host as a report,
    /// which the host keeps apart from its audit rows.
    pub fn record_audit_event_with_invocation(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        self.record_audit_event_reporting(params, invocation, ReportDelivery::fresh())
    }

    /// [`Self::record_audit_event_with_invocation`], with how a report to the
    /// run's broker travels: under the invocation's key, shared by every
    /// writer that may report it, and briefly once the broker was found
    /// unavailable.
    pub fn record_audit_event_reporting(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        if let Some(host) = self.store_host() {
            return self.report_audit_row(host, params, delivery);
        }
        if self.is_write_free() {
            Store::append_audit_event_at_path(
                &self.base().persistence().audit_db,
                params,
                invocation,
            )
        } else {
            self.stores()
                .host
                .write(|tx| tx.audit_event().insert_with_invocation(params, invocation))
        }
    }

    /// Reserve a mutating tool call's audit record before it runs, through
    /// the same write path as [`Self::record_audit_event_with_invocation`],
    /// claiming the caller's `call_key` for it in the same transaction. A key
    /// already claimed refuses the reservation, so the call does not run.
    pub fn reserve_audit_record(
        &self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        if self.reports_to_host() {
            return Err(OrbitError::Store(format!(
                "tool '{}' did not run: this process reports its calls to the host that owns \
                 its stores and holds no audit reservation",
                reservation.tool_name
            )));
        }
        if self.is_write_free() {
            Store::reserve_audit_at_path(&self.base().persistence().audit_db, reservation, call_key)
        } else {
            self.stores().host.write(|tx| {
                tx.audit_reservation().insert(reservation)?;
                match call_key {
                    Some(key) => tx.audit_call_key().claim(key, &reservation.execution_id),
                    None => Ok(()),
                }
            })
        }
    }

    /// Insert a reserved call's audit row and delete its reservation in one
    /// transaction. A failure leaves the reservation held.
    pub fn complete_reserved_audit_record(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        if let Some(host) = self.store_host() {
            return self.report_audit_row(host, params, ReportDelivery::fresh());
        }
        if self.is_write_free() {
            Store::complete_reserved_audit_at_path(
                &self.base().persistence().audit_db,
                params,
                invocation,
            )
        } else {
            self.stores().host.write(|tx| {
                tx.audit_event()
                    .insert_with_invocation(params, invocation)?;
                tx.audit_reservation().consume(&params.execution_id)
            })
        }
    }

    pub fn list_v2_audit_events(
        &self,
        mut filter: V2AuditEventFilter,
    ) -> Result<Vec<V2AuditEventRow>, OrbitError> {
        if filter.workspace_id.trim().is_empty() {
            filter.workspace_id = self.base().workspace_id()?;
        }
        self.stores().host.read()?.v2_audit().list(&filter)
    }

    pub fn list_v2_audit_events_for_body_kind_crew(
        &self,
        body_kind: &str,
        crew: &str,
        limit: Option<usize>,
    ) -> Result<Vec<V2AuditEventRow>, OrbitError> {
        let workspace_id = self.base().workspace_id()?;
        self.stores()
            .host
            .read()?
            .v2_audit()
            .list_for_body_kind_crew(&workspace_id, body_kind, crew, limit)
    }

    pub fn insert_v2_audit_event(
        &self,
        params: &orbit_store::contract::V2AuditEventInsertParams,
    ) -> Result<(), OrbitError> {
        self.stores().host.write(|tx| tx.v2_audit().insert(params))
    }

    /// Report `params` to `host`. Without a reporter the row is refused,
    /// never written here: that host owns the audit database.
    fn report_audit_row(
        &self,
        host: &crate::StoreHost,
        params: &AuditEventInsertParams,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        match self.audit_row_reporter {
            Some(report) => report(host, params, delivery),
            None => Err(OrbitError::Store(format!(
                "audit row for '{}' not recorded: this process reports its rows to the host \
                 that owns its stores and was opened without a way to reach it",
                params.command
            ))),
        }
    }
}
