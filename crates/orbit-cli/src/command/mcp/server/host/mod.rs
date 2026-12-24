//! Machine-bound MCP host state, definitions and workspace calls.

mod dispatch;
mod surface;
mod workspace;

use orbit_cmd::task_owner::TaskOwnerLookup;
use orbit_common::EnvSnapshot;
use orbit_core::app::plugin::HostPluginMcpCache;
use orbit_core::app::tool::GlobalAuditStoreCache;
use orbit_mcp::federated;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::command::mcp::server::runtime_cache::WorkspaceRuntimeCache;
use surface::CachedMcpDefinitions;

/// One MCP server bound to the executing machine.
pub(super) struct ServerMcpHost {
    pub(super) global_root: PathBuf,
    process_machine_id: String,
    process_machine_name: String,
    /// What every discovery envelope says about this host [ORB-14448].
    host_facts: orbit_mcp::HostFacts,
    /// Runtimes this long-lived host has already opened.
    workspace_runtimes: WorkspaceRuntimeCache,
    pub(super) plugin_surface: HostPluginMcpCache,
    definitions: Mutex<Option<CachedMcpDefinitions>>,
    /// Owner-route SSH sessions parked between a claimed worker's calls. The
    /// probe is rebuilt per call, so the pool lives here to outlast it.
    owner_route_sessions: federated::RoutedSessionPool,
    /// One task-registry handle for id-routed owner lookups, so a warm server
    /// does not reopen the registry on every `orbit.task.show`.
    task_owners: TaskOwnerLookup,
    /// One writable audit store for global dispatches, reopened when the
    /// `config.toml` stamp or the database file identity changes.
    audit_store: GlobalAuditStoreCache,
    /// The startup environment this server was composed with. Dispatch reads
    /// it instead of capturing the process environment on each call.
    env: orbit_common::EnvSnapshot,
}

impl ServerMcpHost {
    pub(super) fn new(
        global_root: PathBuf,
        process_machine_id: String,
        process_machine_name: String,
        env: &EnvSnapshot,
    ) -> Self {
        let host_facts = orbit_cmd::hosts::local_host_facts(&global_root, &process_machine_id);
        let workspace_runtimes = WorkspaceRuntimeCache::for_host(env, &global_root);
        Self {
            global_root,
            process_machine_id,
            process_machine_name,
            host_facts,
            workspace_runtimes,
            plugin_surface: HostPluginMcpCache::new(orbit_core::app::workspace::store_opener()),
            definitions: Mutex::new(None),
            owner_route_sessions: federated::RoutedSessionPool::default(),
            task_owners: TaskOwnerLookup::default(),
            audit_store: GlobalAuditStoreCache::new(orbit_core::app::workspace::store_opener()),
            env: env.clone(),
        }
    }
}

/// Attach a retired-name forwarding warning to an MCP tool payload without
/// dropping existing fields. Non-object payloads are wrapped using the same
/// `items`/`value` shape `mcp_structured_content` already applies.
fn attach_workspace_forward_warning(output: &mut Value, warning: String) {
    if !output.is_object() {
        let wrapped = match std::mem::replace(output, Value::Null) {
            Value::Array(items) => serde_json::json!({ "items": items }),
            other => serde_json::json!({ "value": other }),
        };
        *output = wrapped;
    }
    if let Some(object) = output.as_object_mut() {
        match object.get_mut("warnings") {
            Some(Value::Array(warnings)) => {
                if !warnings.iter().any(|item| item.as_str() == Some(&warning)) {
                    warnings.push(Value::String(warning));
                }
            }
            _ => {
                object.insert(
                    "warnings".to_string(),
                    Value::Array(vec![Value::String(warning)]),
                );
            }
        }
    }
}
