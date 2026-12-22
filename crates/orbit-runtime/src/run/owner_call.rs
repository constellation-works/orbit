//! Tool calls this process delivers to a remote owner, recorded as effects of
//! the reserved call delivering them (see
//! [`orbit_store::Store::run_audit_effect`]). The owner's answer is the
//! receipt, an error answer included: what the owner did is then its own
//! record's. A call that never left is not made. Only a call whose answer was
//! lost after it was sent, [`OrbitError::OutcomeUnknown`], leaves the step
//! unknown, for the operator to check on the owning host. Nothing is sent
//! again. A call to a tool registered as read-only is not an effect and passes
//! straight through.

use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_tools::{DrainOwnerTransport, OwnerCoordinator, ToolExecutionKind, ToolRegistry};
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;

/// A follower drain's owner transport whose deliveries are recorded.
pub(super) struct AuditedOwnerTransport {
    pub(super) inner: Arc<dyn DrainOwnerTransport>,
    pub(super) store: Store,
    pub(super) registry: Arc<ToolRegistry>,
}

// A method left to its default would never reach the owner.
#[deny(clippy::missing_trait_methods)]
impl DrainOwnerTransport for AuditedOwnerTransport {
    fn call(&self, selector: &str, name: &str, input: Value) -> Result<Value, OrbitError> {
        deliver_to_owner(&self.store, &self.registry, selector, name, || {
            self.inner.call(selector, name, input)
        })
    }

    fn probe_before(
        &self,
        selector: &str,
        input: Value,
        deadline: Instant,
    ) -> Result<Value, OrbitError> {
        self.inner.probe_before(selector, input, deadline)
    }

    fn show_task(&self, selector: &str, input: Value) -> Result<Value, OrbitError> {
        self.inner.show_task(selector, input)
    }

    fn task_prefix_host(&self, prefix: &str) -> Result<Option<String>, OrbitError> {
        self.inner.task_prefix_host(prefix)
    }

    fn show_task_by_id(&self, input: Value) -> Result<Value, OrbitError> {
        self.inner.show_task_by_id(input)
    }

    /// The coordinator a leaf launched from this drain routes through. Its
    /// calls are recorded where the leaf's runtime routes them
    /// ([`crate::Run::route_worker_tool`]), so it is handed out as it is.
    fn worker_coordinator(&self) -> Arc<dyn OwnerCoordinator> {
        self.inner.worker_coordinator()
    }
}

/// Deliver `name` to `owner` through `call`, recording it as an effect when
/// `name` may change something.
pub(super) fn deliver_to_owner(
    store: &Store,
    registry: &ToolRegistry,
    owner: &str,
    name: &str,
    call: impl FnOnce() -> Result<Value, OrbitError>,
) -> Result<Value, OrbitError> {
    if registry.execution_kind(name) == Some(ToolExecutionKind::ReadOnly) {
        return call();
    }
    store.run_audit_effect(
        AuditEffect::RemoteOwnerCall,
        &format!("{name} on {owner}"),
        call,
        owner_receipt,
    )?
}

/// What an owner call's result proves. The routed client reports a call
/// lost after it was sent as `OutcomeUnknown`; any other failure is either the
/// owner's answer or a delivery that never left. An in-process owner answers
/// with its own error, so the last arm names neither.
fn owner_receipt(result: &Result<Value, OrbitError>) -> AuditEffectReceipt {
    match result {
        Ok(_) => AuditEffectReceipt::Made("the owner replied".to_owned()),
        Err(OrbitError::OutcomeUnknown { .. }) => AuditEffectReceipt::Unknown,
        Err(OrbitError::RemoteTool { code, .. }) => {
            AuditEffectReceipt::NotMade(format!("the owner answered with an error: {code}"))
        }
        Err(
            error @ (OrbitError::OwnerUnavailable(_)
            | OrbitError::OwnerNegotiation(_)
            | OrbitError::UnknownSelector(_)),
        ) => AuditEffectReceipt::NotMade(format!("not delivered: {error}")),
        Err(error) if error.is_lock_busy() => {
            AuditEffectReceipt::NotMade(format!("not delivered: {error}"))
        }
        Err(error) => AuditEffectReceipt::NotMade(format!("failed: {error}")),
    }
}
