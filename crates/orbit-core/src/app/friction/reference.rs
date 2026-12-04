//! The caller's reach over friction references, and the write authority a
//! resolved report requires. Every flow that takes an `id` resolves it here,
//! so CLI, MCP, search detail and HTTP share one rule set.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::StoredFrictionRecord;
use serde_json::{Value, json};

use crate::runtime::RuntimeKernel;
use crate::runtime::stored::friction::{FrictionPartition, FrictionReach, ResolvedFriction};

/// A resolved report and the store of its partition.
pub(super) struct Target {
    pub(super) resolved: ResolvedFriction,
    pub(super) partition: FrictionPartition,
}

impl Target {
    /// Resolve `reference` within the caller's reach and bind its partition.
    pub(super) fn resolve(runtime: &RuntimeKernel, reference: &str) -> Result<Self, OrbitError> {
        let resolved = runtime.resolve_friction_reference(reference, reach(runtime))?;
        let partition = runtime.friction_partition(&resolved)?;
        Ok(Self {
            resolved,
            partition,
        })
    }

    /// The stored record, which resolution has just seen.
    pub(super) fn record(&self) -> Result<StoredFrictionRecord, OrbitError> {
        self.partition
            .frictions
            .show(&self.resolved.friction_id)?
            .ok_or_else(|| {
                OrbitError::not_found(NotFoundKind::Friction, self.resolved.friction_id.clone())
            })
    }

    /// Refuse `write` unless the report's owning workspace accepts it here:
    /// the caller's own workspace under its existing rules, or another
    /// registered workspace that accepts coordination writes on this host.
    pub(super) fn authorize(
        &self,
        runtime: &RuntimeKernel,
        write: Write,
    ) -> Result<(), OrbitError> {
        if self.resolved.local {
            return match write {
                Write::Resolve => {
                    runtime.ensure_local_friction_resolution_permitted(&self.resolved.friction_id)
                }
                Write::Edit => runtime.ensure_coordination_task_write_permitted(),
            };
        }
        match &self.partition.owner {
            Some(owner) => owner.ensure_coordination_task_write_permitted(),
            None => Err(OrbitError::InvalidInput(format!(
                "friction {} belongs to workspace '{}', which is no longer registered here; it stays readable but cannot be changed",
                self.label(),
                self.resolved.workspace_id
            ))),
        }
    }

    /// Refuse an operation that only the caller's own workspace may run.
    pub(super) fn require_local(&self, operation: &str) -> Result<(), OrbitError> {
        if self.resolved.local {
            return Ok(());
        }
        Err(OrbitError::InvalidInput(format!(
            "{operation} runs only on a report in the current workspace; friction {} belongs to workspace '{}', so select that workspace first",
            self.label(),
            self.resolved.workspace_id
        )))
    }

    /// `value` with this report's canonical identity and origin.
    pub(super) fn identify(&self, value: Value) -> Value {
        identify(
            value,
            &self.resolved.workspace_id,
            self.resolved.canonical_id.as_deref(),
        )
    }

    fn label(&self) -> &str {
        self.resolved
            .canonical_id
            .as_deref()
            .unwrap_or(&self.resolved.friction_id)
    }
}

/// Which write a flow is about to make.
#[derive(Clone, Copy)]
pub(super) enum Write {
    /// Close an existing record, which a replica may do to its local corpus.
    Resolve,
    /// Any other edit.
    Edit,
}

/// Add `canonical_id` and the origin `workspace_id` to one record's JSON.
/// The legacy `id` field keeps the monthly ID scoped clients address.
pub(super) fn identify(mut value: Value, workspace_id: &str, canonical_id: Option<&str>) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("canonical_id".to_string(), json!(canonical_id));
        object.insert("workspace_id".to_string(), json!(workspace_id));
    }
    value
}

/// How far a caller's references reach. A managed run and a claimed worker
/// keep to their own workspace, as multi-workspace search does; every other
/// caller reaches every partition of this hub's store.
fn reach(runtime: &RuntimeKernel) -> FrictionReach {
    if crate::runtime::run_input::managed_run_context_from_env(runtime.env())
        || runtime.run().claim_owner().is_some()
    {
        FrictionReach::Workspace
    } else {
        FrictionReach::Hub
    }
}
