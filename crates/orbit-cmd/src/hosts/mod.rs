//! The host app's reads that need `orbit-mcp` or a workspace runtime, and
//! host routing [ORB-14448].
//!
//! `orbit_core::app::host` owns the host commands and their two ports. This
//! module implements them: [`Probe`] over the federated MCP probe session,
//! and [`PullDrains`] by opening each replica checkout read-only.
//! Routing a task id or a `--host` selector to a registered host stays here
//! too, because it opens the federated client.

mod attention;
mod probe;
mod remote;
mod route;

use orbit_common::OrbitError;
use orbit_core::app::host::{HostRow, Ports, Probe, ProbedHost, PullDrains};
use orbit_registry::hosts::HostEntry;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::path::Path;

use crate::registry_runtime::RegisteredRuntimeFactory;

pub use attention::{LocalAttentionHost, LocalAttentionRead, attention_read, read_local_attention};
pub use probe::local_host_facts;
pub use route::{
    HostWorkspaceRoute, TaskIdRoute, checkout_owned_by_local_host, host_ssh_target,
    local_mirror_workspace, pull_selector, remote_task_holder, resolve_acts_host_workspace,
    resolve_host_workspace, route_task_id, routed_client, selector_remote_host, task_prefix_remote,
};

static PROBE: FederatedProbe = FederatedProbe;

static PULL_DRAINS: RegisteredPullDrains = RegisteredPullDrains;

/// The live probe, over the federated MCP probe session.
struct FederatedProbe;

impl Probe for FederatedProbe {
    fn remote_row(&self, target: &HostEntry, caller_machine_id: &str, probe: bool) -> HostRow {
        remote::remote_row(target, caller_machine_id, probe)
    }

    fn doctor_row(&self, target: &HostEntry, caller_machine_id: &str) -> HostRow {
        remote::doctor_row(target, caller_machine_id)
    }

    fn probe_ssh(&self, ssh: &str, caller_machine_id: &str) -> Result<ProbedHost, OrbitError> {
        let live = probe::probe_ssh(ssh, caller_machine_id)?;
        let facts = live.facts;
        Ok(ProbedHost {
            skew_fields: remote::skew_fields(&facts),
            workspaces: live
                .workspaces
                .iter()
                .map(|workspace| remote::remote_workspace(workspace, &facts.machine_id))
                .collect(),
            machine_id: facts.machine_id,
            machine_name: facts.machine_name,
            task_prefix: facts.task_prefix,
            binary_version: facts.binary_version,
            source_commit: facts.source_commit,
            build_dirty: facts.build_dirty,
            protocol_fingerprint: facts.protocol_fingerprint,
            host_os: facts.host_os,
        })
    }
}

/// Opens each replica checkout whose pull drains a host command reads.
struct RegisteredPullDrains;

impl PullDrains for RegisteredPullDrains {
    fn open_read_only(
        &self,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        RegisteredRuntimeFactory::open_registered_checkout_observational(
            global_root,
            workspace,
            checkout,
        )
        .map(orbit_core::app::workspace::Opening::into_command_core)
    }
}

/// The host app's ports, as a surface passes them to `orbit_core::app::host`.
pub fn ports() -> Ports<'static> {
    Ports {
        probe: &PROBE,
        pull_drains: &PULL_DRAINS,
    }
}

/// The environment SSH host routes read: socket directory and agent markers.
///
/// One seam for the host app's SSH transports, whose entry points (the
/// `Probe` port and `routed_client`) carry no `Env` yet.
pub(crate) fn host_route_env() -> orbit_common::Env {
    orbit_core::app::host::composition_env()
}
