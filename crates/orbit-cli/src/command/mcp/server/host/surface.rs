use orbit_common::OrbitError;
use orbit_core::app::plugin;
use orbit_core::app::plugin::HostPluginMcpSurface;
use orbit_core::app::tool::ToolEntryPoint;
use orbit_types::tool::{McpToolDefinition, ToolSessionContext};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, PoisonError};

use super::ServerMcpHost;

/// The combined tool surface and the plugin snapshot it was built from.
pub(in crate::command::mcp::server) struct CachedMcpDefinitions {
    plugins: Arc<HostPluginMcpSurface>,
    value: Arc<Vec<McpToolDefinition>>,
}

/// One advertised-definitions resolution: the combined definitions and
/// the plugin snapshot they were built from (`None` when the plugin read
/// failed and plugin tools were omitted).
pub(in crate::command::mcp::server) struct AdvertisedMcpSurface {
    pub(in crate::command::mcp::server) definitions: Arc<Vec<McpToolDefinition>>,
    pub(in crate::command::mcp::server) plugins: Option<Arc<HostPluginMcpSurface>>,
}

impl ServerMcpHost {
    pub(in crate::command::mcp::server) fn definition(
        &self,
        name: &str,
        context: &ToolSessionContext,
    ) -> Result<McpToolDefinition, OrbitError> {
        let surface = self.advertised_surface()?;
        self.definition_from_advertised(&surface, name, context)
    }

    /// Find `name` in one already-resolved advertised surface, building the
    /// unknown-tool error (with suggestions) from that same snapshot.
    pub(in crate::command::mcp::server) fn definition_from_advertised(
        &self,
        surface: &AdvertisedMcpSurface,
        name: &str,
        context: &ToolSessionContext,
    ) -> Result<McpToolDefinition, OrbitError> {
        surface
            .definitions
            .iter()
            .find(|definition| definition.schema.name == name)
            .cloned()
            .ok_or_else(|| {
                let hidden = self.hidden_tool_names_from_surface(
                    context,
                    Some(surface.plugins.as_ref()),
                    Some(&surface.definitions),
                );
                orbit_core::app::tool::unknown_tool_error(
                    name,
                    surface
                        .definitions
                        .iter()
                        .filter(|definition| {
                            definition.schema.builtin && !hidden.contains(&definition.schema.name)
                        })
                        .map(|definition| definition.schema.name.as_str()),
                    &orbit_core::app::tool::tool_suggestion_context(
                        &self.env,
                        ToolEntryPoint::Mcp,
                        context.clone(),
                    ),
                )
            })
    }

    /// Hidden tool names, reusing a resolved plugin snapshot when the
    /// caller already has one. `plugins` is `None` to resolve the snapshot
    /// here, or `Some(snapshot)` to reuse it (`Some(None)` when that
    /// resolution omitted plugin tools, which hides nothing).
    pub(in crate::command::mcp::server) fn hidden_tool_names_from_surface(
        &self,
        context: &ToolSessionContext,
        plugins: Option<Option<&Arc<HostPluginMcpSurface>>>,
        definitions: Option<&[McpToolDefinition]>,
    ) -> BTreeSet<String> {
        let owners = match plugins {
            Some(Some(surface)) if !surface.workspace_tool_owners.is_empty() => {
                surface.workspace_tool_owners.clone()
            }
            Some(_) => return BTreeSet::new(),
            None => match self.plugin_surface.resolve(&self.global_root) {
                Ok(surface) if !surface.workspace_tool_owners.is_empty() => {
                    surface.workspace_tool_owners.clone()
                }
                _ => return BTreeSet::new(),
            },
        };
        let switched_off: BTreeSet<String> = if context.workspace.is_some() {
            let Some(probe) = owners.keys().next() else {
                return BTreeSet::new();
            };
            let input = Value::Object(Default::default());
            let probe_definition = definitions.and_then(|definitions| {
                definitions
                    .iter()
                    .find(|definition| &definition.schema.name == probe)
            });
            let Ok((core, _)) =
                self.resolve_workspace_runtime(probe, &input, context, probe_definition)
            else {
                return BTreeSet::new();
            };
            owners
                .values()
                .filter(|plugin_name| {
                    !matches!(
                        plugin::exec(
                            &core,
                            plugin::Command::WorkspaceEnabled((*plugin_name).clone())
                        ),
                        Ok(plugin::Outcome::WorkspaceEnabled(true))
                    )
                })
                .cloned()
                .collect()
        } else {
            self.plugins_off_in_every_workspace(owners.values())
        };
        owners
            .into_iter()
            .filter(|(_, plugin)| switched_off.contains(plugin))
            .map(|(tool, _)| tool)
            .collect()
    }

    /// Reuse the validated combined surface while the plugin snapshot is unchanged.
    /// The plugin cache retains config and its store handle; row and file stamps
    /// pick up lifecycle changes and admission-file edits on the next request.
    pub(in crate::command::mcp::server) fn advertised_definitions(
        &self,
    ) -> Result<Arc<Vec<McpToolDefinition>>, OrbitError> {
        Ok(self.advertised_surface()?.definitions)
    }

    /// Resolve the combined surface once: canonical definitions plus the
    /// plugin snapshot they were built from.
    pub(in crate::command::mcp::server) fn advertised_surface(
        &self,
    ) -> Result<AdvertisedMcpSurface, OrbitError> {
        let plugins = match self.plugin_surface.resolve(&self.global_root) {
            Ok(plugins) => Some(plugins),
            Err(error) => {
                tracing::warn!(target: "orbit.mcp.plugin", error = %error,
                    "omitting plugin tools from tools/list");
                None
            }
        };
        let mut cached = self
            .definitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(plugins) = &plugins
            && let Some(previous) = cached.as_ref()
            && Arc::ptr_eq(&previous.plugins, plugins)
        {
            return Ok(AdvertisedMcpSurface {
                definitions: Arc::clone(&previous.value),
                plugins: Some(Arc::clone(plugins)),
            });
        }
        let mut definitions = orbit_mcp::canonical_mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        if let Some(plugins) = &plugins {
            definitions.extend(plugins.definitions.iter().cloned());
        }
        definitions.sort_by(|left, right| left.schema.name.cmp(&right.schema.name));
        orbit_types::tool::validate_mcp_tool_definitions(&definitions)
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let definitions = Arc::new(definitions);
        *cached = plugins.clone().map(|plugins| CachedMcpDefinitions {
            plugins,
            value: Arc::clone(&definitions),
        });
        Ok(AdvertisedMcpSurface {
            definitions,
            plugins,
        })
    }

    /// The plugins every registered checkout on this host has switched off.
    ///
    /// Reads each checkout's `[plugin_enablement]` table only, not a whole
    /// runtime: an unbound `tools/list` should not open every workspace. No
    /// registered checkout means no workspace to be off in, so nothing is.
    pub(in crate::command::mcp::server) fn plugins_off_in_every_workspace<'a>(
        &self,
        plugins: impl Iterator<Item = &'a String>,
    ) -> BTreeSet<String> {
        let registry_path =
            orbit_registry::workspace_registry::registry_path_for(&self.global_root);
        let Ok(registry) = orbit_registry::workspace_registry::load_registry_from(&registry_path)
        else {
            return BTreeSet::new();
        };
        if registry.checkouts.is_empty() {
            return BTreeSet::new();
        }
        let mut toggles = Vec::with_capacity(registry.checkouts.len());
        for checkout in &registry.checkouts {
            let roots = orbit_config::ConfigRoots::new(&self.global_root, &checkout.orbit_dir);
            match orbit_config::load_workspace_plugin_enablement(&roots) {
                Ok(checkout_toggles) => toggles.push(checkout_toggles),
                // An unreadable checkout may still serve the plugin.
                Err(_) => return BTreeSet::new(),
            }
        }
        plugins
            .filter(|plugin| {
                toggles
                    .iter()
                    .all(|checkout| checkout.get(plugin.as_str()) == Some(&false))
            })
            .cloned()
            .collect()
    }
}
