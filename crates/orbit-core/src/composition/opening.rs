//! [`Opening`]: one workspace while composition assembles it, before it
//! becomes the [`Core`] a surface holds.

use orbit_common::{Env, OrbitError};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::task::{ExecutionLocation, HostOs};
use orbit_types::tool::{ToolSessionContext, WorkerInvocation};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::core::Core;
use super::runtime::LayoutScope;
use crate::ActorIdentity;
use crate::adapter::tool_execution::execute_owner_coordination;
use crate::app::exec::{Caller, Session};
use crate::app::routine::DiscoveredWorkspaces;
#[cfg(unix)]
use crate::runtime::plugin::report_audit_row;
use crate::runtime::run_input::managed_run_context_from_env;
use crate::runtime::workspace::catalog::WorkspaceCatalog;
use crate::runtime::{
    Base, OrbitRuntimeRoots, Run, StateAccess, Stored, WorkspaceRootHint, WorkspaceRuntimeBinding,
};

/// Registry facts and an admitted Base. The command has not opened its state yet.
#[derive(Clone)]
pub struct Opening {
    pub(super) base: Base,
    access: StateAccess,
    layout: orbit_store::migrate::layout::LayoutUpgradeReport,
    task_prefix: Option<String>,
    id_start: Option<u32>,
    location: Option<ExecutionLocation>,
    catalog: Option<Arc<dyn WorkspaceCatalog>>,
    coordinator: Option<Arc<dyn orbit_tools::OwnerCoordinator>>,
    service: bool,
}

impl Opening {
    pub(super) fn new(
        base: Base,
        access: StateAccess,
        layout: orbit_store::migrate::layout::LayoutUpgradeReport,
        task_prefix: Option<&str>,
        id_start: Option<u32>,
    ) -> Self {
        Self {
            base,
            access,
            layout,
            task_prefix: task_prefix.map(str::to_owned),
            id_start,
            location: None,
            catalog: None,
            coordinator: None,
            service: false,
        }
    }

    pub fn initialize(
        env: &Env,
        roots: OrbitRuntimeRoots,
        binding: Option<WorkspaceRuntimeBinding>,
        task_prefix: Option<&str>,
    ) -> Result<Self, OrbitError> {
        super::runtime::bootstrap(env, &roots)?;
        super::runtime::prepare(
            env,
            &roots,
            binding,
            StateAccess::Write,
            task_prefix,
            LayoutScope::Workspace,
        )
    }

    pub fn initialize_read_only(
        env: &Env,
        roots: OrbitRuntimeRoots,
        binding: Option<WorkspaceRuntimeBinding>,
    ) -> Result<Self, OrbitError> {
        super::runtime::prepare(
            env,
            &roots,
            binding,
            StateAccess::ReadOnly,
            None,
            LayoutScope::Workspace,
        )
    }

    /// [`Self::initialize_read_only`] for a host read that selected no
    /// checkout. Every runtime path stays at `global_root`, and no workspace
    /// layout is admitted or upgraded there.
    pub fn initialize_host_read_only(env: &Env, global_root: &Path) -> Result<Self, OrbitError> {
        let roots = OrbitRuntimeRoots {
            global_root: global_root.into(),
            shared_root: global_root.into(),
            local_root: global_root.into(),
        };
        super::runtime::prepare(
            env,
            &roots,
            None,
            StateAccess::ReadOnly,
            None,
            LayoutScope::Host,
        )
    }

    /// [`Self::initialize_read_only`] for a report: a pending layout,
    /// task-registry or host-store migration stays pending, the open is
    /// write-free, and the core carries the warning that names it.
    pub fn initialize_report(
        env: &Env,
        roots: OrbitRuntimeRoots,
        binding: Option<WorkspaceRuntimeBinding>,
    ) -> Result<Self, OrbitError> {
        let pending = super::runtime::pending_migration(&roots);
        let access = if pending.is_some() {
            StateAccess::WriteFree
        } else {
            StateAccess::ReadOnly
        };
        let opening =
            super::runtime::prepare(env, &roots, binding, access, None, LayoutScope::Workspace)?;
        Ok(opening.map(|base| base.with_pending_migration_warning(pending)))
    }

    /// A write-free open for an inspection report, whose core carries the
    /// warning that names a pending migration.
    pub fn initialize_observational(
        env: &Env,
        roots: OrbitRuntimeRoots,
        binding: Option<WorkspaceRuntimeBinding>,
    ) -> Result<Self, OrbitError> {
        let pending = super::runtime::pending_migration(&roots);
        let opening = super::runtime::prepare(
            env,
            &roots,
            binding,
            StateAccess::WriteFree,
            None,
            LayoutScope::Workspace,
        )?;
        Ok(opening.map(|base| base.with_pending_migration_warning(pending)))
    }

    pub fn unbound(
        env: &Env,
        roots: &OrbitRuntimeRoots,
        task_prefix: Option<&str>,
    ) -> Result<Self, OrbitError> {
        super::runtime::prepare(
            env,
            roots,
            None,
            StateAccess::Write,
            task_prefix,
            LayoutScope::Workspace,
        )
    }

    pub fn bound(
        env: &Env,
        roots: &OrbitRuntimeRoots,
        binding: WorkspaceRuntimeBinding,
        task_prefix: Option<&str>,
    ) -> Result<Self, OrbitError> {
        super::runtime::prepare(
            env,
            roots,
            Some(binding),
            StateAccess::Write,
            task_prefix,
            LayoutScope::Workspace,
        )
    }

    pub fn bound_read_only(
        env: &Env,
        roots: &OrbitRuntimeRoots,
        binding: WorkspaceRuntimeBinding,
    ) -> Result<Self, OrbitError> {
        super::runtime::prepare(
            env,
            roots,
            Some(binding),
            StateAccess::ReadOnly,
            None,
            LayoutScope::Workspace,
        )
    }

    pub fn bound_observational(
        env: &Env,
        global_root: &Path,
        shared_root: &Path,
        binding: WorkspaceRuntimeBinding,
    ) -> Result<Self, OrbitError> {
        let roots = OrbitRuntimeRoots {
            global_root: global_root.into(),
            shared_root: shared_root.into(),
            local_root: shared_root.into(),
        };
        Self::initialize_observational(env, roots, Some(binding))
    }

    /// The roots a command opens from `cwd`, with the catalog `hint`.
    pub fn resolve_roots_for_cwd(
        env: &Env,
        cwd: &Path,
        root_override: Option<&Path>,
        hint: Option<&WorkspaceRootHint>,
    ) -> Result<OrbitRuntimeRoots, OrbitError> {
        crate::composition::resolve_roots_for_cwd_with_hint(env, cwd, root_override, hint)
    }

    /// The roots a bootstrap command (`init`, `migrate`) opens from `cwd`,
    /// with the catalog `hint`.
    pub fn resolve_bootstrap_roots_for_cwd(
        env: &Env,
        cwd: &Path,
        root_override: Option<&Path>,
        hint: Option<&WorkspaceRootHint>,
    ) -> Result<OrbitRuntimeRoots, OrbitError> {
        crate::composition::resolve_bootstrap_roots_for_cwd_with_hint(env, cwd, root_override, hint)
    }

    /// The worker binding recorded under `global_root`, read before any
    /// workspace opens.
    pub fn current_worker_invocation(
        env: &Env,
        global_root: &Path,
    ) -> Result<Option<WorkerInvocation>, OrbitError> {
        Run::current_worker_invocation(env, global_root)
    }

    /// Execute an owner call using a previously opened run.
    pub fn execute_owner_coordination_with_run(
        run: &Run,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        execute_owner_coordination(run, name, input, session)
    }

    pub fn with_actor(self, actor: ActorIdentity) -> Self {
        self.map(|base| base.with_actor(actor))
    }

    pub fn with_coordination_write_owner(self, owner_machine_id: Option<String>) -> Self {
        self.map(|base| base.with_coordination_write_owner(owner_machine_id))
    }

    pub fn with_workspace_explicitly_selected(self, selected: bool) -> Self {
        self.map(|base| base.with_workspace_explicitly_selected(selected))
    }

    pub fn with_automation_execution_location(self, location: Option<ExecutionLocation>) -> Self {
        Self { location, ..self }
    }

    pub fn with_opened_registered_workspace(self, identity: Option<(String, String)>) -> Self {
        self.map(|base| base.with_opened_registered_workspace(identity))
    }

    pub fn with_unregistered_write_owner(self, owner: Option<String>) -> Self {
        self.map(|base| base.with_unregistered_write_owner(owner))
    }

    pub fn with_workspace_forward_warning(self, warning: Option<String>) -> Self {
        self.map(|base| base.with_workspace_forward_warning(warning))
    }

    pub fn with_composition_snapshot(self, snapshot: Arc<dyn std::any::Any + Send + Sync>) -> Self {
        self.map(|base| base.with_composition_snapshot(snapshot))
    }

    pub fn with_workspace_catalog(self, catalog: Arc<dyn WorkspaceCatalog>) -> Self {
        Self {
            catalog: Some(catalog),
            ..self
        }
    }

    pub fn with_registered_host_oses(
        self,
        hosts: impl IntoIterator<Item = (String, HostOs)>,
    ) -> Self {
        self.map(|base| base.with_registered_host_oses(hosts))
    }

    pub fn with_owner_coordinator(
        self,
        coordinator: Arc<dyn orbit_tools::OwnerCoordinator>,
    ) -> Self {
        Self {
            coordinator: Some(coordinator),
            ..self
        }
    }

    /// Give this writable core the `clock.env` child defaults an
    /// owner job needs.
    ///
    /// A missing file changes nothing. A refused file is logged (path and
    /// repair only) and the open keeps the process snapshot. The process
    /// environment is never mutated, and no credential value is logged.
    /// Observation and detached worker opens do not call this.
    pub fn with_clock_env(self, origin: orbit_config::OwnerJobOrigin) -> Self {
        self.map(|mut runtime| {
            let global_root = runtime.global_root();
            let current = runtime.execution_env_policy().clone();
            let before = current.pass_through_names();
            match current.for_owner_job(origin, &global_root) {
                Ok(policy) => {
                    let filled: Vec<String> = policy
                        .pass_through_names()
                        .difference(&before)
                        .cloned()
                        .collect();
                    runtime.install_execution_env_policy(policy);
                    if !filled.is_empty() {
                        tracing::debug!(
                            target: "orbit.core.clock_env",
                            origin = origin.as_str(),
                            names = %filled.join(","),
                            "owner job child environment filled from clock.env"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.clock_env",
                        origin = origin.as_str(),
                        error = %error,
                        "clock.env was not applied; owner jobs keep the process environment"
                    );
                }
            }
            runtime
        })
    }

    /// The process environment used to open this workspace.
    pub fn env(&self) -> &Env {
        self.base.env()
    }

    /// The opened checkout's repository root.
    pub fn repo_root(&self) -> &Path {
        &self.base.paths().repo_root
    }

    pub fn global_root(&self) -> PathBuf {
        self.base.global_root()
    }

    /// Whether this process runs as an admitted worker.
    pub fn is_worker(&self) -> bool {
        self.base.role().is_worker()
    }

    /// The machine id automation records for this process, once attached.
    pub fn automation_machine_identity(&self) -> Option<&str> {
        self.location
            .as_ref()
            .map(|location| location.machine_id.as_str())
    }

    /// Run a worker's coordination call in this process, which owns it: the
    /// in-process owner route composition attaches to a worker.
    pub fn execute_owner_coordination(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        Self::execute_owner_coordination_with_run(&self.clone().into_run()?, name, input, session)
    }

    pub(super) fn open_stored(&self) -> Result<Stored, OrbitError> {
        let db = &self.base.persistence().audit_db;
        let store = if self.access == StateAccess::WriteFree {
            // Before the host store: a missing one names `orbit task list`,
            // which would recreate a lost task registry empty.
            TaskRegistryStore::refuse_lost(&task_registry_path(&self.base.global_root()))?;
            super::open_store_read_only(db)?
        } else {
            super::open_store(db)?
        };
        let mut stored = Stored::open(
            self.base.clone(),
            store,
            self.access,
            self.task_prefix.as_deref(),
            self.layout.clone(),
        )?
        .with_automation_execution_location(self.location.clone());
        // Only a writable open issues ids. The one above adopted the machine's
        // prefix, which a raised counter would fix.
        if self.access == StateAccess::Write {
            super::runtime::apply_id_start(
                &self.base.global_root(),
                self.task_prefix.is_some(),
                self.id_start,
            )?;
        }
        // Where another process owns the stores, this one reports its audit
        // rows to it.
        #[cfg(unix)]
        {
            stored = stored.with_audit_row_reporter(report_audit_row);
        }
        if let Some(catalog) = &self.catalog {
            stored = stored.with_workspace_catalog(catalog.clone());
        }
        if let Some(coordinator) = &self.coordinator {
            stored = stored.with_owner_coordinator(coordinator.clone());
        }
        if self.service {
            stored = stored.with_friction_task_cache();
        }
        Ok(stored)
    }

    pub(super) fn maintenance(&self) -> bool {
        self.access == StateAccess::Write && !managed_run_context_from_env(self.env())
    }

    /// Clear any worker-process binding when opening an in-process owner route.
    pub fn without_worker_routing(self) -> Self {
        Self {
            coordinator: None,
            ..self.map(Base::without_worker_routing)
        }
    }

    pub fn into_command_core(mut self) -> Core {
        if let Some((id, metadata)) = super::record_session::native_record_session(self.base.env())
        {
            self.base = self.base.with_native_record_session(id, metadata);
        }
        Core::open(self, Caller::CommandLine)
    }

    pub fn into_service_core(mut self) -> Core {
        self.service = true;
        Core::open(self, Caller::Session(Session::new(false)))
    }

    /// A catalog read needs only this checkout's records.
    pub fn into_stored(self) -> Result<Stored, OrbitError> {
        Core::open(self, Caller::Tool).stored().cloned()
    }

    /// Routines and workers need the complete run.
    pub fn into_run(self) -> Result<Run, OrbitError> {
        Core::open(self, Caller::Tool).run().cloned()
    }

    fn map(self, attach: impl FnOnce(Base) -> Base) -> Self {
        Self {
            base: attach(self.base),
            ..self
        }
    }
}

impl DiscoveredWorkspaces {
    pub fn push_entry(&mut self, workspace: orbit_types::workspace::Workspace, run: Run) {
        self.entries.push((workspace, run));
    }

    pub fn push_replica(&mut self, workspace: orbit_types::workspace::Workspace, run: Run) {
        self.replicas.push((workspace, run));
    }
}
