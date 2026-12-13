//! Stored-layer accessors: opened stores, definition stores, and workspace catalog, as
//! [`Stored`] methods and the [`RuntimeKernel`] forwarders to them.

use orbit_common::OrbitError;
use std::sync::Arc;

use super::stores::OrbitStores;
use super::workspace::catalog;
use crate::RuntimeKernel;
use crate::stored::Stored;

impl RuntimeKernel {
    /// Attach the workspace catalog that resolves federated search scope. Like
    /// the replica owner, it is supplied by the registry-owning layer and
    /// never constructed by Core.
    pub fn with_workspace_catalog(mut self, catalog: Arc<dyn catalog::WorkspaceCatalog>) -> Self {
        self.stored_mut().workspace_catalog = Some(catalog);
        self
    }

    pub fn stores(&self) -> &OrbitStores {
        self.stored().stores()
    }

    pub fn workspace_catalog(&self) -> Option<&Arc<dyn catalog::WorkspaceCatalog>> {
        self.stored().workspace_catalog()
    }

    pub fn list_executor_defs(
        &self,
    ) -> Result<Vec<orbit_types::workflow::ExecutorDef>, OrbitError> {
        self.stored().list_executor_defs()
    }

    pub fn get_executor_def(
        &self,
        name: &str,
    ) -> Result<Option<orbit_types::workflow::ExecutorDef>, OrbitError> {
        self.stored().get_executor_def(name)
    }

    pub fn upsert_executor_def(
        &self,
        def: &orbit_types::workflow::ExecutorDef,
    ) -> Result<(), OrbitError> {
        self.stores()
            .executors()
            .write(|tx| tx.executor_def().put(def))
    }

    pub fn get_policy_def(
        &self,
        name: &str,
    ) -> Result<Option<orbit_types::policy::PolicyDef>, OrbitError> {
        self.stored().get_policy_def(name)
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
