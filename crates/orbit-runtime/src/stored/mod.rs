//! [`Stored`]: [`Base`] plus the opened stores — what an operation that reads
//! or writes a record needs.

mod accessors;
pub mod audit;
mod authorization;
mod cwd;
pub mod friction;
mod identity;
pub mod job_runs;
pub mod locks;
mod open;
mod persistence;
pub mod recovery_authority;
mod report;
mod reservation_history;
pub mod stores;
pub mod task_access;
pub mod workspace;

use std::sync::Arc;

use self::stores::OrbitStores;
use self::task_access::{OwnerRoute, TaskAccess, TaskRoute};
use self::workspace::catalog;
use crate::base::Base;
use crate::base::role::Role;

pub use open::StateAccess;
pub use report::{AuditRowReporter, ReportConnect, ReportDelivery, ReportKey};

/// The layer an operation that reads or writes a record runs against.
#[derive(Clone)]
pub struct Stored {
    pub(crate) stores: OrbitStores,
    automation_execution_location: Option<Arc<orbit_types::task::ExecutionLocation>>,
    /// Task read routing, projection visibility and coordination write access.
    /// Chosen once from the base's role; see
    /// [`Self::set_role`] for the builders that re-resolve it.
    task_route: TaskRoute,
    /// This process joined a live executable generation other than its own
    /// without recording itself, so it opened Orbit's state without write
    /// access. Reads work; operational state mutations must be skipped. Tool
    /// dispatch may append an audit row through a separate migration-free path.
    pub(crate) write_free: bool,
    /// Supplied by the registry-owning composition layer, for reads that
    /// span more than one workspace. Absent on a standalone runtime, which
    /// then answers only for its own checkout [ORB-11027].
    pub(crate) workspace_catalog: Option<Arc<dyn catalog::WorkspaceCatalog>>,
    /// How this process reaches its run's broker to report an audit row.
    /// Supplied by composition; absent, a process beside a broker records
    /// no row and says so.
    pub(crate) audit_row_reporter: Option<AuditRowReporter>,
    /// Outcome of the [ORB-10012] workspace-layout pre-flight that ran when
    /// this runtime opened (empty `applied` when the layout was already
    /// current). Surfaced by `orbit migrate`.
    pub(crate) layout_report: Arc<orbit_store::migrate::layout::LayoutUpgradeReport>,
    /// Test-only seam for approve/start/reject: after the locked `get_task`,
    /// mutate the named task so compare-and-set can observe a lost race.
    /// Instance-scoped so concurrent `cargo test` threads cannot collide on
    /// the deterministic first task ID.
    #[cfg(any(test, feature = "test-support"))]
    transition_read_hook: Arc<std::sync::Mutex<Option<(String, orbit_types::task::TaskStatus)>>>,
    /// Test-only seam for the dashboard archive race: when set to a task id,
    /// the archive path inserts a non-terminal local run owning that task
    /// after the outer ownership pre-check, so the under-lock recheck can
    /// observe the lost race. Instance-scoped like the read hook above.
    #[cfg(any(test, feature = "test-support"))]
    transition_run_hook: Arc<std::sync::Mutex<Option<String>>>,
    friction_reads: friction::TaskReads,
    // Declared last so the stores close before the base's roots are dropped.
    base: Arc<Base>,
}

impl Stored {
    /// The stores as a runtime opens them: with write access and no
    /// cross-workspace catalog.
    pub(crate) fn new(
        base: Base,
        stores: OrbitStores,
        layout_report: orbit_store::migrate::layout::LayoutUpgradeReport,
    ) -> Self {
        Self {
            stores,
            automation_execution_location: None,
            task_route: TaskRoute::for_role(base.role(), None),
            write_free: false,
            workspace_catalog: None,
            audit_row_reporter: None,
            layout_report: Arc::new(layout_report),
            #[cfg(any(test, feature = "test-support"))]
            transition_read_hook: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(any(test, feature = "test-support"))]
            transition_run_hook: Arc::new(std::sync::Mutex::new(None)),
            friction_reads: friction::TaskReads::Fresh,
            base: Arc::new(base),
        }
    }

    /// The layer below.
    pub fn base(&self) -> &Base {
        &self.base
    }

    /// Whether this runtime opened Orbit's state without write access, for
    /// observational routine status or a live generation it cannot record into.
    /// Reads work; operations that would repair or finalize stored state must
    /// be skipped rather than attempted. Tool audit appends use a separate
    /// connection without granting writes to these runtime state handles.
    pub fn is_write_free(&self) -> bool {
        self.write_free
    }

    /// Arm the transition read seam for `id` with the status a competing
    /// writer commits (`None` disarms it). Production never arms it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_transition_read_hook_status(
        &self,
        id: Option<&str>,
        status: Option<orbit_types::task::TaskStatus>,
    ) {
        *self
            .transition_read_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            id.zip(status).map(|(id, status)| (id.to_string(), status));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn transition_read_hook_status(&self) -> Option<(String, orbit_types::task::TaskStatus)> {
        self.transition_read_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Arm the dashboard-archive race seam for `id` (`None` disarms it).
    /// While armed, the archive path inserts a non-terminal local run owning
    /// `id` after its outer ownership pre-check, so the under-lock recheck
    /// observes the lost race. Production never arms it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_transition_run_hook_task(&self, id: Option<&str>) {
        *self
            .transition_run_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = id.map(str::to_string);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn transition_run_hook_task(&self) -> Option<String> {
        self.transition_run_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The snapshot a long-lived server keeps between friction-rate reads,
    /// or `None` when this process keeps none.
    pub fn friction_task_cache(&self) -> Option<&friction::TaskSnapshotCache> {
        match &self.friction_reads {
            friction::TaskReads::Fresh => None,
            friction::TaskReads::Cached(cache) => Some(cache),
        }
    }

    /// The opened stores.
    pub fn stores(&self) -> &OrbitStores {
        &self.stores
    }

    /// This process's task reads and coordination writes, chosen for its role.
    pub fn task(&self) -> TaskAccess<'_> {
        TaskAccess::new(self)
    }

    /// The route to the drain owner, when this process is a claimed worker.
    pub(crate) fn owner_route(&self) -> Option<&OwnerRoute> {
        self.task_route.owner()
    }

    pub(crate) fn keep_friction_task_cache(&mut self) {
        if matches!(self.friction_reads, friction::TaskReads::Fresh) {
            self.friction_reads = friction::TaskReads::Cached(Default::default());
        }
    }

    pub(crate) fn base_mut(&mut self) -> &mut Base {
        Arc::make_mut(&mut self.base)
    }

    /// Replace the role a builder re-resolved, and choose the task
    /// route again for it. A worker keeps the coordinator it already has.
    pub(crate) fn set_role(&mut self, role: Role) {
        let coordinator = self.owner_route().and_then(OwnerRoute::coordinator);
        self.task_route = TaskRoute::for_role(&role, coordinator);
        self.base_mut().set_role(role);
    }

    /// Attach the coordinator a worker's owner route calls. A process that is
    /// not a claimed worker has no owner route and keeps none.
    pub(crate) fn set_owner_coordinator(
        &mut self,
        coordinator: Arc<dyn orbit_tools::OwnerCoordinator>,
    ) {
        if let Some(route) = self.task_route.owner_mut() {
            route.set_coordinator(coordinator);
        }
    }

    pub(crate) fn set_execution_location(
        &mut self,
        location: Option<orbit_types::task::ExecutionLocation>,
    ) {
        self.stores.job_run = self
            .stores
            .job_run
            .with_execution_location(location.clone());
        self.automation_execution_location = location.map(Arc::new);
    }

    pub fn map_base(mut self, update: impl FnOnce(Base) -> Base) -> Self {
        let coordinator = self.owner_route().and_then(OwnerRoute::coordinator);
        self.base = Arc::new(update(Arc::unwrap_or_clone(self.base)));
        self.task_route = TaskRoute::for_role(self.base.role(), coordinator);
        self
    }
}

impl Stored {
    /// Attach or clear the declared remote owner for a replica checkout.
    /// Supplied by the registry-owning composition layer or fixtures; never
    /// inferred by Core.
    pub fn with_coordination_write_owner(mut self, owner_machine_id: Option<String>) -> Self {
        let role = self.base().role().with_replica_owner_override(
            self.base().workspace_binding.as_deref(),
            owner_machine_id,
        );
        self.set_role(role);
        self
    }
}
