//! The kernel's builders and derived runtimes, returning [`OrbitRuntime`].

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

use super::OrbitRuntime;

pub fn with_worker_invocation(
    rt: OrbitRuntime,
    invocation: WorkerInvocation,
    coordinator: Arc<dyn orbit_tools::OwnerCoordinator>,
) -> Result<OrbitRuntime, OrbitError> {
    rt.kernel
        .with_worker_invocation(invocation, coordinator)
        .map(crate::runtime::from_kernel)
}

pub fn with_owner_coordinator(
    rt: OrbitRuntime,
    coordinator: Arc<dyn orbit_tools::OwnerCoordinator>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_owner_coordinator(coordinator))
}

pub fn with_drain_owner_transport(
    rt: OrbitRuntime,
    transport: Arc<dyn orbit_tools::DrainOwnerTransport>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_drain_owner_transport(transport))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_os(rt: OrbitRuntime, os: Option<HostOs>) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_host_os(os))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_machine_labels(rt: OrbitRuntime, labels: Vec<String>) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_machine_labels(labels))
}

pub fn with_registered_host_oses(
    rt: OrbitRuntime,
    hosts: impl IntoIterator<Item = (String, HostOs)>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_registered_host_oses(hosts))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_browser_kit_home(rt: OrbitRuntime, home: &Path) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_browser_kit_home(home))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_signal_probe(
    rt: OrbitRuntime,
    probe: Arc<dyn host_signal::HostSignalProbe>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_host_signal_probe(probe))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_shutdown_hold_minutes(rt: OrbitRuntime, minutes: u32) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_host_shutdown_hold_minutes(minutes))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_worktree_parked_reclaim_after_hours(rt: OrbitRuntime, hours: u64) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_worktree_parked_reclaim_after_hours(hours))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_auto_concurrency_head_guard(
    rt: OrbitRuntime,
    max_wait_minutes: u32,
    stuck_passes: u32,
) -> OrbitRuntime {
    crate::runtime::from_kernel(
        rt.kernel
            .with_auto_concurrency_head_guard(max_wait_minutes, stuck_passes),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_task_pr_forge(
    rt: OrbitRuntime,
    forge: Arc<dyn task_pr_forge::TaskPrForge>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_task_pr_forge(forge))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_resource_probe(
    rt: OrbitRuntime,
    probe: Arc<dyn host_resource::HostResourceProbe>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_host_resource_probe(probe))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_host_load_proc_root(rt: OrbitRuntime, proc_root: PathBuf) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_host_load_proc_root(proc_root))
}

pub fn with_actor(rt: OrbitRuntime, actor: context::ActorIdentity) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_actor(actor))
}

pub fn with_automation_machine_identity(
    rt: OrbitRuntime,
    machine_id: Option<String>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_automation_machine_identity(machine_id))
}

pub fn with_automation_execution_location(
    rt: OrbitRuntime,
    location: Option<orbit_types::task::ExecutionLocation>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_automation_execution_location(location))
}

pub fn with_coordination_write_owner(
    rt: OrbitRuntime,
    owner_machine_id: Option<String>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_coordination_write_owner(owner_machine_id))
}

pub fn with_workspace_explicitly_selected(rt: OrbitRuntime, selected: bool) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_workspace_explicitly_selected(selected))
}

pub fn with_workspace_catalog(
    rt: OrbitRuntime,
    catalog: Arc<dyn workspace::catalog::WorkspaceCatalog>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_workspace_catalog(catalog))
}

pub fn with_composition_snapshot(
    rt: OrbitRuntime,
    snapshot: Arc<dyn std::any::Any + Send + Sync>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_composition_snapshot(snapshot))
}

pub fn with_opened_registered_workspace(
    rt: OrbitRuntime,
    identity: Option<(String, String)>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_opened_registered_workspace(identity))
}

pub(crate) fn with_native_record_session(
    rt: OrbitRuntime,
    session_id: String,
    metadata: orbit_types::tool::AgentSessionMetadata,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_native_record_session(session_id, metadata))
}

pub(crate) fn with_unregistered_write_owner(
    rt: OrbitRuntime,
    owner: Option<String>,
) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_unregistered_write_owner(owner))
}

pub fn with_workspace_forward_warning(rt: OrbitRuntime, warning: Option<String>) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_workspace_forward_warning(warning))
}

#[cfg(any(test, feature = "test-support"))]
pub fn with_ci_failure_time(rt: OrbitRuntime, now: DateTime<Utc>) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_ci_failure_time(now))
}

#[cfg(feature = "test-support")]
pub fn with_claim_known_red_budget(rt: OrbitRuntime, budget: std::time::Duration) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.with_claim_known_red_budget(budget))
}

pub fn without_worker_routing(rt: &OrbitRuntime) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.without_worker_routing())
}

pub fn admission_policy_snapshot(rt: &OrbitRuntime) -> OrbitRuntime {
    crate::runtime::from_kernel(rt.kernel.admission_policy_snapshot())
}
