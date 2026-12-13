//! Roots, persistence readiness, and audit stores.

use orbit_common::OrbitError;
use orbit_store::contract::{
    AuditEventInsertParams, AuditInvocationFields, V2AuditEventFilter, V2AuditEventRow,
};
use orbit_store::{Store, workspace_id_for_orbit_dir};

use crate::RuntimeKernel;
use crate::base::Base;
use crate::base::binding::selected_explicit_root_workspace_id;
use crate::stored::Stored;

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

    /// Check write readiness at the configured path without recreating or
    /// migrating the database, independently of cached runtime connections.
    pub fn check_sqlite_store_writable(&self) -> Result<(), OrbitError> {
        Store::check_path_writable(&self.persistence().audit_db)
    }
}

impl RuntimeKernel {
    pub fn sqlite_store(&self) -> Result<Store, OrbitError> {
        self.stored().sqlite_store()
    }

    pub fn record_audit_event_with_invocation(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        self.stored()
            .record_audit_event_with_invocation(params, invocation)
    }

    pub fn check_sqlite_store_writable(&self) -> Result<(), OrbitError> {
        self.base().check_sqlite_store_writable()
    }

    pub fn ensure_persistence_ready(&self) -> Result<(), OrbitError> {
        self.base().ensure_persistence_ready()
    }

    pub fn workspace_id(&self) -> Result<String, OrbitError> {
        self.base().workspace_id()
    }

    pub fn list_v2_audit_events(
        &self,
        filter: V2AuditEventFilter,
    ) -> Result<Vec<V2AuditEventRow>, OrbitError> {
        self.stored().list_v2_audit_events(filter)
    }

    pub fn insert_v2_audit_event(
        &self,
        params: &orbit_store::contract::V2AuditEventInsertParams,
    ) -> Result<(), OrbitError> {
        self.stored().insert_v2_audit_event(params)
    }
}

impl Stored {
    pub fn sqlite_store(&self) -> Result<Store, OrbitError> {
        Ok(self.stores().host.clone())
    }

    /// Persist native CLI and tool-dispatch telemetry without widening a
    /// foreign-generation reader's state access or running database migrations.
    pub fn record_audit_event_with_invocation(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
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

    pub fn list_v2_audit_events(
        &self,
        mut filter: V2AuditEventFilter,
    ) -> Result<Vec<V2AuditEventRow>, OrbitError> {
        if filter.workspace_id.trim().is_empty() {
            filter.workspace_id = self.base().workspace_id()?;
        }
        self.stores().host.read()?.v2_audit().list(&filter)
    }

    pub fn insert_v2_audit_event(
        &self,
        params: &orbit_store::contract::V2AuditEventInsertParams,
    ) -> Result<(), OrbitError> {
        self.stores().host.write(|tx| tx.v2_audit().insert(params))
    }
}
