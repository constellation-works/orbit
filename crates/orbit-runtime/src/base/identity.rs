//! Actor, workspace ownership, and composition identity on [`Base`] and [`RuntimeKernel`].

use orbit_types::tool::AgentSessionMetadata;
use std::any::Any;
use std::sync::Arc;

use super::actor::ActorIdentity;
use crate::RuntimeKernel;
use crate::base::Base;

impl Base {
    /// Registered owner of the bound workspace, when composition supplied a
    /// binding that names one. Delivery automation resolves its default owner
    /// from this rather than from cwd or the running executor.
    pub fn workspace_owner_machine_id(&self) -> Option<&str> {
        self.workspace_binding
            .as_ref()
            .and_then(|binding| binding.owner_machine_id.as_deref())
    }

    /// The `(id, name)` [`RuntimeKernel::with_opened_registered_workspace`] recorded.
    /// The outer `None` means this open carried no registry binding; the inner
    /// `None` is a recorded miss.
    pub fn opened_registered_workspace(&self) -> Option<Option<(&str, &str)>> {
        self.opened_registered_workspace.as_ref().map(|identity| {
            identity
                .as_ref()
                .map(|(id, name)| (id.as_str(), name.as_str()))
        })
    }

    /// The shared snapshot [`crate::RuntimeKernel::with_composition_snapshot`] stored, if any.
    pub fn composition_snapshot_arc(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self.composition_snapshot.clone()
    }

    /// The forwarding warning when this runtime was opened from a retired
    /// workspace name, if any.
    pub fn workspace_forward_warning(&self) -> Option<&str> {
        self.workspace_forward_warning.as_deref()
    }
}

impl RuntimeKernel {
    pub fn with_actor(mut self, actor: ActorIdentity) -> Self {
        self.base_mut().set_actor(actor);
        self
    }

    /// Attach the native CLI's session identifier and record attribution.
    pub fn with_native_record_session(
        mut self,
        session_id: String,
        metadata: AgentSessionMetadata,
    ) -> Self {
        self.base_mut().native_record_session = Some(Arc::new((session_id, metadata)));
        self
    }

    /// Attach data composition already loaded for this open.
    ///
    /// The kernel stores the snapshot and never reads it. Callers downcast to
    /// the concrete type they put in.
    pub fn with_composition_snapshot(mut self, snapshot: Arc<dyn Any + Send + Sync>) -> Self {
        self.base_mut().composition_snapshot = Some(snapshot);
        self
    }

    /// Capture the registry's owner hint for a checkout that has no binding.
    pub fn with_unregistered_write_owner(mut self, owner: Option<String>) -> Self {
        self.base_mut().unregistered_write_owner = owner;
        self
    }

    /// Record the registry identity of this runtime's checkout as the open
    /// resolved it, `None` being a recorded miss. Supplied by the
    /// registry-owning composition layer; Core never loads the registry to
    /// refill it.
    pub fn with_opened_registered_workspace(mut self, identity: Option<(String, String)>) -> Self {
        self.base_mut().opened_registered_workspace = Some(identity);
        self
    }

    /// Record the forwarding warning when this runtime was opened from a
    /// retired workspace name.
    pub fn with_workspace_forward_warning(mut self, warning: Option<String>) -> Self {
        self.base_mut().workspace_forward_warning = warning;
        self
    }

    pub fn workspace_owner_machine_id(&self) -> Option<&str> {
        self.base().workspace_owner_machine_id()
    }

    /// The snapshot [`Self::with_composition_snapshot`] stored, if any.
    pub fn composition_snapshot(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.base().composition_snapshot.as_deref()
    }

    pub fn composition_snapshot_arc(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        self.base().composition_snapshot_arc()
    }

    pub fn opened_registered_workspace(&self) -> Option<Option<(&str, &str)>> {
        self.base().opened_registered_workspace()
    }

    pub fn ensure_registered_record_workspace(&self) -> Result<(), orbit_common::OrbitError> {
        self.base().ensure_registered_record_workspace()
    }

    pub fn workspace_forward_warning(&self) -> Option<&str> {
        self.base().workspace_forward_warning()
    }
}

impl Base {
    /// Ensure a record write in a registry-aware process uses a bound workspace.
    pub fn ensure_registered_record_workspace(&self) -> Result<(), orbit_common::OrbitError> {
        if self.workspace_runtime_binding().is_some()
            || self.opened_registered_workspace() != Some(None)
        {
            return Ok(());
        }

        let route = self.unregistered_write_owner.as_deref().unwrap_or(
            "select its registered owner with --workspace, or run orbit workspace init in the owning checkout",
        );
        Err(orbit_common::OrbitError::WorkspaceError(format!(
            "record writes require a registered workspace; {} is unregistered; {route}",
            self.paths().repo_root.display()
        )))
    }
}
