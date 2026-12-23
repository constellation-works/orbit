//! [`Run`]: [`Host`] plus the run this process carries — the owner transport
//! it coordinates through and where automation executes.

pub mod cost;
pub mod engine;
mod owner_call;
pub mod record_actor;
pub mod recovery_decision;
pub mod run_input;
pub mod task_coupling;
pub mod transport;
pub mod upgrade_handover;
pub(crate) mod worker_coordination;

use std::sync::Arc;

use crate::base::Base;
use crate::host::Host;
use crate::stored::Stored;

/// One-shot callback for the next orphaned-leaf reconciliation on a runtime.
#[cfg(any(test, feature = "test-support"))]
type OrphanReconcileCallback = Box<dyn FnOnce() + Send>;

#[cfg(any(test, feature = "test-support"))]
type OrphanReconcileHook = Arc<std::sync::Mutex<Option<OrphanReconcileCallback>>>;

/// A local drain cannot issue a federated pull. Only the registry can
/// supply the destinations for a cross-machine route.
#[derive(Clone)]
enum DrainRoute {
    Local,
    Federated(Arc<dyn orbit_tools::DrainOwnerTransport>),
}

/// The layer code inside a drain or a worker runs against.
#[derive(Clone)]
pub struct Run {
    /// A follower drain's owner transport, supplied by the registry-owning
    /// composition layer that holds the federated destinations [ORB-13625].
    /// Absent on a standalone runtime, whose pull drain then refuses rather
    /// than reaching for a local store.
    drain_route: DrainRoute,
    /// One-shot hook run at the start of the next orphaned-leaf reconciliation.
    /// The pull-refill boundary test persists a graceful cancel there. Empty
    /// in production. Instance-scoped so concurrent tests cannot collide.
    #[cfg(any(test, feature = "test-support"))]
    orphan_reconcile_hook: OrphanReconcileHook,
    // Declared last so what the run holds is dropped before the host below.
    host: Arc<Host>,
}

impl Run {
    /// Build the same owner route for a command, a service or a catalog open.
    pub fn new(host: Host) -> Self {
        let stored = host.stored();
        let drain_route = stored
            .workspace_catalog()
            .zip(stored.automation_machine_identity())
            .and_then(|(catalog, machine)| catalog.drain_owner_transport(machine))
            .map_or(DrainRoute::Local, DrainRoute::Federated);
        Self {
            drain_route,
            #[cfg(any(test, feature = "test-support"))]
            orphan_reconcile_hook: Arc::new(std::sync::Mutex::new(None)),
            host: Arc::new(host),
        }
    }

    /// Open a run for a workspace a catalog resolved.
    pub fn open(stored: Stored) -> Result<Self, orbit_common::OrbitError> {
        Host::open(stored).map(Self::new)
    }

    /// The layer below.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The stores layer.
    pub fn stored(&self) -> &Stored {
        self.host.stored()
    }

    /// The lowest layer.
    pub fn base(&self) -> &Base {
        self.host.base()
    }

    /// Pin both policies for this pass so all decisions use one config version.
    pub fn admission_policy_snapshot(&self) -> Self {
        let mut run = self.clone();
        run.host_mut().admission_policy_snapshot = Some(self.host().current_admission_policy());
        run.host_mut().executor_host_os_snapshot = Some(Arc::new(std::sync::OnceLock::new()));
        run
    }

    /// Install a one-shot hook run at the start of the next orphaned-leaf
    /// reconciliation on this runtime, before that call reads admissions.
    ///
    /// The pull-refill boundary test uses it to persist a graceful cancel
    /// while reconciliation is in progress. Production never installs a hook.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_orphan_reconcile_hook(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .orphan_reconcile_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn run_orphan_reconcile_hook(&self) {
        let hook = self
            .orphan_reconcile_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn host_mut(&mut self) -> &mut Host {
        Arc::make_mut(&mut self.host)
    }

    /// Layer `defaults` under this run's child environment policy.
    pub fn apply_child_env_defaults(&mut self, defaults: &[(String, String)]) {
        self.host_mut()
            .stored_mut()
            .base_mut()
            .apply_child_env_defaults(defaults);
    }

    pub fn map_host(mut self, update: impl FnOnce(Host) -> Host) -> Self {
        self.host = Arc::new(update(Arc::unwrap_or_clone(self.host)));
        self
    }

    pub fn map_stored(self, update: impl FnOnce(Stored) -> Stored) -> Self {
        self.map_host(|host| host.map_stored(update))
    }

    pub fn map_base(self, update: impl FnOnce(Base) -> Base) -> Self {
        self.map_stored(|stored| stored.map_base(update))
    }
}

#[cfg(test)]
mod tests;
