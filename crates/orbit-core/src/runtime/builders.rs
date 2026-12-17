//! Derived runs for composition and fixtures.

#[cfg(any(test, feature = "test-support"))]
use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_runtime::{context, workspace};
#[cfg(any(test, feature = "test-support"))]
use orbit_runtime::{host_resource, host_signal, task_pr_forge};
use orbit_types::task::HostOs;
use orbit_types::tool::WorkerInvocation;
#[cfg(any(test, feature = "test-support"))]
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::runtime::Run;

pub fn with_worker_invocation(
    rt: Run,
    invocation: WorkerInvocation,
    coordinator: Arc<dyn orbit_tools::OwnerCoordinator>,
) -> Result<Run, OrbitError> {
    rt.with_worker_invocation(invocation, coordinator)
}

pub fn with_owner_coordinator(rt: Run, coordinator: Arc<dyn orbit_tools::OwnerCoordinator>) -> Run {
    rt.map_stored(|stored| stored.with_owner_coordinator(coordinator))
}

pub fn with_drain_owner_transport(
    rt: Run,
    transport: Arc<dyn orbit_tools::DrainOwnerTransport>,
) -> Run {
    rt.with_drain_owner_transport(transport)
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_os(rt: Run, os: Option<HostOs>) -> Run {
    rt.map_base(|base| base.with_host_os(os))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_machine_labels(rt: Run, labels: Vec<String>) -> Run {
    rt.map_base(|base| base.with_machine_labels(labels))
}

pub fn with_registered_host_oses(
    rt: Run,
    hosts: impl IntoIterator<Item = (String, HostOs)>,
) -> Run {
    rt.map_base(|base| base.with_registered_host_oses(hosts))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_browser_kit_home(rt: Run, home: &Path) -> Run {
    rt.map_host(|host| host.with_browser_kit_home(home))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_signal_probe(rt: Run, probe: Arc<dyn host_signal::HostSignalProbe>) -> Run {
    rt.map_host(|host| host.with_host_signal_probe(probe))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_shutdown_hold_minutes(rt: Run, minutes: u32) -> Run {
    rt.map_base(|base| base.with_host_shutdown_hold_minutes(minutes))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_worktree_parked_reclaim_after_hours(rt: Run, hours: u64) -> Run {
    rt.map_base(|base| base.with_worktree_parked_reclaim_after_hours(hours))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_auto_concurrency_head_guard(rt: Run, max_wait_minutes: u32, stuck_passes: u32) -> Run {
    rt.map_base(|base| base.with_auto_concurrency_head_guard(max_wait_minutes, stuck_passes))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_task_pr_forge(rt: Run, forge: Arc<dyn task_pr_forge::TaskPrForge>) -> Run {
    rt.map_host(|host| host.with_task_pr_forge(forge))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_resource_probe(rt: Run, probe: Arc<dyn host_resource::HostResourceProbe>) -> Run {
    rt.map_host(|host| host.with_host_resource_probe(probe))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_load_proc_root(rt: Run, proc_root: PathBuf) -> Run {
    rt.map_host(|host| host.with_host_load_proc_root(proc_root))
}

pub fn with_actor(rt: Run, actor: context::ActorIdentity) -> Run {
    rt.map_base(|base| base.with_actor(actor))
}

pub fn with_automation_machine_identity(rt: Run, machine_id: Option<String>) -> Run {
    rt.map_stored(|stored| stored.with_automation_machine_identity(machine_id))
}

pub fn with_automation_execution_location(
    rt: Run,
    location: Option<orbit_types::task::ExecutionLocation>,
) -> Run {
    rt.map_stored(|stored| stored.with_automation_execution_location(location))
}

pub fn with_coordination_write_owner(rt: Run, owner_machine_id: Option<String>) -> Run {
    rt.map_stored(|stored| stored.with_coordination_write_owner(owner_machine_id))
}

pub fn with_workspace_explicitly_selected(rt: Run, selected: bool) -> Run {
    rt.map_base(|base| base.with_workspace_explicitly_selected(selected))
}

pub fn with_workspace_catalog(
    rt: Run,
    catalog: Arc<dyn workspace::catalog::WorkspaceCatalog>,
) -> Run {
    rt.map_stored(|stored| stored.with_workspace_catalog(catalog))
}

pub fn with_composition_snapshot(rt: Run, snapshot: Arc<dyn std::any::Any + Send + Sync>) -> Run {
    rt.map_base(|base| base.with_composition_snapshot(snapshot))
}

pub fn with_opened_registered_workspace(rt: Run, identity: Option<(String, String)>) -> Run {
    rt.map_base(|base| base.with_opened_registered_workspace(identity))
}

pub fn with_workspace_forward_warning(rt: Run, warning: Option<String>) -> Run {
    rt.map_base(|base| base.with_workspace_forward_warning(warning))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_ci_failure_time(rt: Run, now: DateTime<Utc>) -> Run {
    rt.map_base(|base| base.with_ci_failure_time(now))
}

#[cfg(feature = "test-support")]
pub fn with_claim_known_red_budget(rt: Run, budget: std::time::Duration) -> Run {
    rt.map_host(|host| host.with_claim_known_red_budget(budget))
}

pub fn without_worker_routing(rt: &Run) -> Run {
    rt.without_worker_routing()
}
