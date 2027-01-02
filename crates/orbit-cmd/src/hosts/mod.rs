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

use orbit_common::{Env, OrbitError};
use orbit_core::app::host::{HostRow, Ports, Probe, ProbedHost, PullDrains};
use orbit_registry::hosts::HostEntry;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::path::Path;

use crate::registry_runtime::RegisteredRuntimeFactory;

pub use attention::{
    LocalAttentionHost, LocalAttentionRead, attention_read, federated_attention_client,
    read_local_attention,
};
pub use probe::local_host_facts;
pub use route::{
    HostWorkspaceRoute, TaskIdRoute, checkout_owned_by_local_host,
    configured_decision_host_workspace, decision_raise_route, host_ssh_target,
    local_mirror_workspace, pull_selector, remote_task_holder, resolve_decision_host_workspace,
    resolve_host_workspace, route_task_id, routed_client, selector_remote_host, task_prefix_remote,
};

/// Host adapters bound to the invoking command or service.
pub struct HostServices<'a>(pub &'a Env);

impl HostServices<'_> {
    /// The host app's ports for this invocation.
    pub fn ports(&self) -> Ports<'_> {
        Ports {
            probe: self,
            pull_drains: self,
        }
    }
}

impl Probe for HostServices<'_> {
    fn remote_row(&self, target: &HostEntry, caller_machine_id: &str) -> HostRow {
        remote::remote_row(self.0, target, caller_machine_id)
    }

    fn doctor_row(&self, target: &HostEntry, caller_machine_id: &str) -> HostRow {
        remote::doctor_row(self.0, target, caller_machine_id)
    }

    fn probe_ssh(&self, ssh: &str, caller_machine_id: &str) -> Result<ProbedHost, OrbitError> {
        let live = probe::probe_ssh(self.0, ssh, caller_machine_id)?;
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

impl PullDrains for HostServices<'_> {
    fn open_read_only(
        &self,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        RegisteredRuntimeFactory::open_registered_checkout_observational(
            self.0,
            global_root,
            workspace,
            checkout,
        )
        .map(orbit_core::app::workspace::Opening::into_command_core)
    }
}
