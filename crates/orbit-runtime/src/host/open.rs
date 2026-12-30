//! Open execution assets only for an operation that needs a host.

use orbit_common::OrbitError;
use orbit_store::skill_store::SkillDirs;
use orbit_store::{FileStore, Store};
use orbit_tools::ToolRegistry;
use orbit_tools::external::ExternalTool;
use std::sync::Arc;

use super::{Host, OrbitExecutionAssets};
use crate::Stored;
use crate::host::plugin::config;
use crate::host::plugin::host::{
    load_workspace_plugins, load_workspace_plugins_without_refusal_audit,
};

impl Host {
    pub fn open(stored: Stored) -> Result<Self, OrbitError> {
        let base = stored.base();
        let env = base.env();
        let paths = base.paths();
        let global_root = &paths.global_dir;
        let persistence = base.persistence();
        let store = stored.stores().host_store();
        let write_free = stored.is_write_free();
        let skill_dirs =
            SkillDirs::layered(persistence.skill_dir.clone(), global_root.join("skills"));
        if !write_free && let Err(error) = skill_dirs.ensure_layout() {
            if error.is_readonly_or_access_failure() {
                tracing::warn!(
                    target: "orbit.core.bootstrap",
                    root = %global_root.display(),
                    error = %error,
                    "skipped incidental skill-catalog layout persistence"
                );
            } else {
                return Err(error);
            }
        }

        let skill_catalog = FileStore::new(skill_dirs);

        let mut registry = ToolRegistry::new();
        registry.register_builtins();
        load_external_tools(store, &mut registry)?;
        // Plugins register after the builtins so a namespace collision is caught
        // against the real surface, and each plugin fails closed on its own.
        // The workspace `[plugin_enablement]` toggles narrow the host state for
        // this runtime only; every surface below reads the narrowed load.
        // A write-free runtime cannot record a refused row, and need not:
        // the process that owns the stores records it in its own load.
        let plugin_load = if write_free {
            load_workspace_plugins_without_refusal_audit(
                global_root,
                &paths.orbit_dir,
                store,
                &mut registry,
                &base.plugins,
                &base.plugin_enablement,
            )
        } else {
            load_workspace_plugins(
                env,
                global_root,
                &paths.orbit_dir,
                store,
                &mut registry,
                &base.plugins,
                &base.plugin_enablement,
            )
        };
        for namespace in base.plugin_enablement.keys() {
            if !plugin_load
                .registered
                .iter()
                .any(|entry| &entry.name == namespace)
            {
                tracing::warn!(
                    target: "orbit.core.plugin",
                    plugin = %namespace,
                    "[plugin_enablement] names plugin '{namespace}', which is not installed on this \
                     host; the toggle is ignored"
                );
            }
        }
        // Config admission needs the installed plugins' schemas to tell a declared
        // `plugins.<ns>.<key>` from a typo, and a `[plugins.<ns>]` section with no
        // plugin behind it is a warning, never a failed build (§3). A plugin
        // switched off in this workspace still owns its section.
        config::publish_plugin_config_contracts(
            &plugin_load
                .registered
                .iter()
                .filter(|entry| {
                    entry.status == orbit_types::plugin::PluginStatus::Active
                        || entry.disabled_by
                            == Some(orbit_types::plugin::PluginDisabledLayer::Workspace)
                })
                .filter_map(|entry| entry.loaded.as_deref())
                .collect::<Vec<_>>(),
            &base.plugins,
        );
        for diagnostic in &plugin_load.diagnostics {
            tracing::warn!(
                target: "orbit.core.plugin",
                plugin = %diagnostic.plugin,
                status = diagnostic.status.as_str(),
                "{}",
                diagnostic.message
            );
        }

        let home = base.is_in_memory().then(|| global_root.clone());
        Ok(Self::new(
            stored,
            OrbitExecutionAssets::new(Arc::new(registry), skill_catalog, plugin_load),
            home,
        ))
    }
}

fn load_external_tools(store: &Store, registry: &mut ToolRegistry) -> Result<(), OrbitError> {
    let stored_tools = store.read().and_then(|snapshot| snapshot.tool().list())?;
    for tool in stored_tools {
        if !tool.builtin && tool.enabled && !registry.has(&tool.name) {
            registry.register_external(ExternalTool {
                name: tool.name,
                path: tool.path,
                description: tool.description,
                parameters: tool.parameters,
            });
        }
    }
    Ok(())
}
