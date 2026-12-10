//! Per-workspace `[plugin_enablement]` toggles.

use orbit_common::OrbitError;
use orbit_config::{ConfigScope, ConfigStore};
use orbit_tools::plugin::load_plugin_dir;
use orbit_types::plugin::{PluginDisabledLayer, PluginStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::enable::{PluginEnableResult, apply_enabled_contributions};
use super::record::{installed_plugin, verified_install_path};
use crate::app::plugin::inspect::{PluginSummary, summary_for_installed};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::plugin::host::projected_status;

/// Switch a host-enabled plugin back on in this workspace only: seed this
/// workspace's routines and auto-tasks, then write its `[plugin_enablement]`
/// toggle.
///
/// A toggle only narrows the host state and never grants anything, so a
/// plugin the host has disabled is refused with a typed error naming the
/// host enable, and nothing is written.
pub fn enable_plugin_in_workspace(
    runtime: &Host,
    name: &str,
    force: bool,
) -> Result<PluginEnableResult, OrbitError> {
    let workspace_config = workspace_config_path(runtime.base())?;
    let installed = installed_plugin(runtime.stored(), name)?;
    if !installed.enabled {
        return Err(OrbitError::PluginDisabledOnHost {
            plugin: name.to_string(),
        });
    }
    let install_path = verified_install_path(runtime.base(), &installed)?;
    // Load before any write, so a manifest that no longer loads fails closed
    // with the toggle untouched.
    let plugin = load_plugin_dir(&install_path)?;
    let contributions = apply_enabled_contributions(runtime, &install_path, force)?;
    write_workspace_toggle(&workspace_config, &runtime.base().global_root(), name, true)?;
    let config = orbit_config::ResolvedConfig::load(
        runtime.base().execution_env_policy().process_env(),
        &orbit_config::ConfigRoots::global_only(runtime.base().global_root()),
    )?;
    let projection = projected_status(
        &installed,
        &plugin,
        &runtime.base().global_root(),
        &config.plugins,
    );
    let mut summary = summary_for_installed(
        &installed,
        Some(&plugin),
        projection.status,
        &runtime.base().global_root(),
        runtime.base().execution_env_policy().process_env(),
        &runtime.base().paths().repo_root,
        &runtime.base().shared_root(),
    );
    summary.diagnostic = projection.diagnostic;
    summary.workspace_toggle = Some(true);
    Ok(PluginEnableResult {
        summary,
        seeded: contributions.seeded,
        skills: contributions.skills,
        warnings: contributions.warnings,
    })
}

/// Switch a plugin off in this workspace only, by writing `false` to its
/// `[plugin_enablement]` toggle. The host row, other workspaces, skill links
/// (host-level provider discovery) and seeded files are untouched; the clock
/// tick skips this workspace's seeded definitions while the toggle is off.
pub fn disable_plugin_in_workspace(
    runtime: &Stored,
    name: &str,
) -> Result<PluginSummary, OrbitError> {
    let workspace_config = workspace_config_path(runtime.base())?;
    let installed = installed_plugin(runtime, name)?;
    write_workspace_toggle(
        &workspace_config,
        &runtime.base().global_root(),
        name,
        false,
    )?;
    let plugin = verified_install_path(runtime.base(), &installed)
        .ok()
        .and_then(|path| load_plugin_dir(&path).ok());
    let mut summary = summary_for_installed(
        &installed,
        plugin.as_ref(),
        PluginStatus::Disabled,
        &runtime.base().global_root(),
        runtime.base().execution_env_policy().process_env(),
        &runtime.base().paths().repo_root,
        &runtime.base().shared_root(),
    );
    summary.workspace_toggle = Some(false);
    summary.disabled_by = Some(if installed.enabled {
        PluginDisabledLayer::Workspace
    } else {
        PluginDisabledLayer::Host
    });
    Ok(summary)
}

/// The workspace `config.toml` a toggle is written to. A runtime with no
/// workspace layer (its workspace root is the global root) has no workspace
/// to scope to.
fn workspace_config_path(runtime: &Base) -> Result<PathBuf, OrbitError> {
    if runtime.shared_root() == runtime.global_root() {
        return Err(OrbitError::InvalidInput(
            "`--scope workspace` needs a workspace: run it inside one, or select one with \
             `--workspace`"
                .to_string(),
        ));
    }
    Ok(runtime.shared_root().join("config.toml"))
}

/// Write one `[plugin_enablement]` entry, preserving the rest of the file.
///
/// Creating the file for a toggle is safe: a file holding only the toggle
/// table is not a policy layer, so the replace-only security settings keep
/// inheriting from global.
///
/// The read, edit, validation and save run under the config write lock every
/// `config.toml` writer takes, so a concurrent config or toggle write is
/// neither erased nor validated against a version this one replaces.
pub(super) fn write_workspace_toggle(
    path: &Path,
    global_root: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), OrbitError> {
    ConfigStore::with_write_lock(path, || {
        let mut store =
            ConfigStore::open(&orbit_common::Env::capture(), ConfigScope::Workspace, path)?;
        store.set_document_value(
            &orbit_config::plugin_enablement_key(name),
            if enabled { "true" } else { "false" },
        )?;
        store.validate_workspace_with_global(global_root)?;
        store.save()
    })
}

/// This workspace's toggles as they are on disk now, for the long-lived
/// hosts that compare them against a cached runtime's.
pub(crate) fn workspace_plugin_toggles(
    runtime: &Base,
) -> Result<BTreeMap<String, bool>, OrbitError> {
    orbit_config::load_workspace_plugin_enablement(&orbit_config::ConfigRoots::new(
        runtime.global_root(),
        runtime.shared_root(),
    ))
}
