//! Stored-layer accessors: opened stores, definition stores, and workspace catalog.

use orbit_common::OrbitError;
use std::sync::Arc;

use super::workspace::catalog;
use crate::stored::Stored;

impl crate::Stored {
    /// Attach the workspace catalog that resolves federated search scope. Like
    /// the replica owner, it is supplied by the registry-owning layer and
    /// never constructed by Core.
    pub fn with_workspace_catalog(mut self, catalog: Arc<dyn catalog::WorkspaceCatalog>) -> Self {
        self.workspace_catalog = Some(catalog);
        self
    }

    /// Attach how this process reports an audit row to its run's broker.
    /// Composition supplies it; the stores layer names no broker.
    pub fn with_audit_row_reporter(mut self, reporter: super::AuditRowReporter) -> Self {
        self.audit_row_reporter = Some(reporter);
        self
    }

    pub fn upsert_executor_def(
        &self,
        def: &orbit_types::workflow::ExecutorDef,
    ) -> Result<(), OrbitError> {
        self.stores()
            .executors()
            .write(|tx| tx.executor_def().put(def))
    }
}

impl Stored {
    pub fn workspace_catalog(&self) -> Option<&Arc<dyn catalog::WorkspaceCatalog>> {
        self.workspace_catalog.as_ref()
    }

    pub fn list_executor_defs(
        &self,
    ) -> Result<Vec<orbit_types::workflow::ExecutorDef>, OrbitError> {
        self.stores().executors().read().executor_def().list()
    }

    pub fn get_executor_def(
        &self,
        name: &str,
    ) -> Result<Option<orbit_types::workflow::ExecutorDef>, OrbitError> {
        self.stores().executors().read().executor_def().get(name)
    }

    pub fn get_policy_def(
        &self,
        name: &str,
    ) -> Result<Option<orbit_types::policy::PolicyDef>, OrbitError> {
        self.stores().policies().read().policy_def().get(name)
    }
}

impl Stored {
    /// Only the accepting transport's authenticated facts may label artifact bytes.
    pub fn artifact_origin(
        &self,
        session: &orbit_types::tool::ToolSessionContext,
    ) -> Option<orbit_types::task::ExecutionLocation> {
        if let Some(binding) = &session.worker_invocation {
            return Some(binding.execution.clone());
        }
        // Remote caller labels do not identify artifact authorship. Until trusted
        // claim propagation supplies execution provenance, keep remote origin unknown.
        if session
            .transport
            .is_some_and(|transport| transport != orbit_types::tool::McpTransport::Local)
        {
            return None;
        }
        session
            .process_machine_id
            .as_deref()
            .or_else(|| self.automation_machine_identity())
            .map(|machine_id| orbit_types::task::ExecutionLocation {
                machine_id: machine_id.into(),
                machine_name: session.process_machine_name.clone(),
            })
    }

    /// Outcome of the workspace-layout pre-flight that ran when this runtime
    /// opened: which layout migrations (if any) were auto-applied.
    pub fn layout_upgrade_report(&self) -> &orbit_store::migrate::layout::LayoutUpgradeReport {
        &self.layout_report
    }
}
