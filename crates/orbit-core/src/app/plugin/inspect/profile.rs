//! The rendered call-time profile and the requested-versus-granted rows.

use orbit_common::OrbitError;
use orbit_common::security::redaction::{is_sensitive_env_name, redact_all};
use orbit_tools::ToolContext;
use orbit_tools::plugin::{LoadedPlugin, PluginBackend};
use orbit_types::plugin::{parse_stored_grants, plugin_tool_name};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::summary::PluginPermissionSummary;
use crate::runtime::Base;

/// The sandbox and diagnostic environment projection for the selected
/// workspace on this host. Credential values are redacted for inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRenderedProfile {
    pub workspace: String,
    pub read: Vec<String>,
    pub read_denies: Vec<String>,
    pub write: Vec<String>,
    pub write_files: Vec<String>,
    pub network: String,
    pub unsandboxed: bool,
    pub environments: Vec<PluginRenderedEnvironment>,
}

/// One child environment. Exec backends have one per tool because
/// `ORBIT_TOOL_NAME` differs; an MCP backend has one shared environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRenderedEnvironment {
    pub tool: Option<String>,
    /// Child environment names and display values, with credentials redacted.
    pub variables: BTreeMap<String, String>,
}

pub(super) fn render_backend_profile(
    runtime: &Base,
    plugin: &LoadedPlugin,
    backend: &PluginBackend,
    workspace: &Path,
) -> Result<PluginRenderedProfile, OrbitError> {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let workspace_text = workspace.to_string_lossy().into_owned();
    let profile = backend
        .spec()
        .sandbox_profile(runtime.env(), Some(&workspace))?;
    let context = ToolContext {
        env: runtime.env().clone(),
        cwd: Some(workspace_text.clone()),
        workspace_root: Some(workspace.clone()),
        proc_allowed_programs: plugin.manifest.spec.requires.programs.clone(),
        proc_spawn_environment: Some(runtime.execution_env_policy().agent_subprocess_env(&[])),
        ..ToolContext::default()
    };
    let environment_tools: Vec<Option<String>> = match backend {
        PluginBackend::Exec(_) => plugin
            .tools
            .iter()
            .map(|tool| {
                Some(plugin_tool_name(
                    plugin.namespace(),
                    &tool.verb,
                    plugin.manifest.claims_first_party_namespace(),
                ))
            })
            .collect(),
        PluginBackend::Mcp(_) => vec![None],
    };
    let mut environments = Vec::new();
    for tool in environment_tools {
        // Project the launch environment without writing program links. A
        // same-namespace checkout must not change what an installed backend
        // already resolves through its `PATH`.
        let variables = backend
            .spec()
            .diagnostic_child_environment(&context, &workspace_text, tool.as_deref())?
            .into_iter()
            .map(|(name, value)| {
                // This is only the diagnostic projection: the backend's
                // launch environment retains its admitted values. Mask by
                // name even for short values that generic text scrubbing
                // leaves readable, and scrub aliases in other variables.
                let value = if is_sensitive_env_name(&name) {
                    "[REDACTED_ENV]".to_string()
                } else {
                    redact_all(&value)
                };
                (name, value)
            })
            .collect();
        environments.push(PluginRenderedEnvironment { tool, variables });
    }
    let paths = |items: Vec<PathBuf>| {
        items
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    };
    let network = match profile.network {
        orbit_types::plugin::PluginNetworkPermission::None => "none",
        orbit_types::plugin::PluginNetworkPermission::Loopback => "loopback",
        orbit_types::plugin::PluginNetworkPermission::Any => "any",
    }
    .to_string();
    let write = profile.write();
    Ok(PluginRenderedProfile {
        workspace: workspace_text,
        read: paths(profile.read),
        read_denies: paths(profile.read_denies),
        write: paths(write),
        write_files: paths(profile.write_files),
        network,
        unsandboxed: profile.unsandboxed,
        environments,
    })
}

/// Requested versus granted, one row per grant, for `orbit plugin show`.
///
/// A row this build cannot parse reports nothing as granted: the loader
/// refuses it for the same reason, and repeating an unreadable claim back as
/// authority is what [ORB-12778] closed.
pub(super) fn permission_rows(
    plugin: &LoadedPlugin,
    granted: &[String],
) -> Vec<PluginPermissionSummary> {
    let granted = parse_stored_grants(granted).unwrap_or_default();
    plugin
        .manifest
        .grant_requests()
        .into_iter()
        .map(|request| PluginPermissionSummary {
            grant: request.grant,
            requested: request.requested,
            granted: granted.contains(request.grant),
            granted_roots: granted
                .entry(request.grant)
                .and_then(|entry| entry.roots.clone()),
        })
        .collect()
}
