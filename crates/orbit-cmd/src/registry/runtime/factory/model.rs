use orbit_core::app::plugin::host_plugin_rows;
use orbit_registry::workspace_registry;
use orbit_store::maintenance::task_registry::workspace_config_path;
use orbit_types::plugin::InstalledPlugin;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The layered runtime configuration file, read from both `global_root` and
/// the checkout's `.orbit` directory (`orbit_config::ConfigRoots`).
const CONFIG_TOML_FILE: &str = "config.toml";

/// One server-local workspace selected from the registry, before Core opens a
/// runtime for it.
#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceSelection {
    pub workspace: Workspace,
    pub checkout: WorkspaceCheckout,
    /// Definition/artifact root for the specifically selected checkout.
    ///
    /// A logical name or ID selects the registered primary checkout. An
    /// explicit linked-worktree path keeps shared stores on that registered
    /// checkout while using the linked checkout's `.orbit` for Git-versioned
    /// local definitions.
    pub local_root: PathBuf,
    /// Retired workspace name that forwarded to `workspace.name`, when the
    /// selector resolved through a retired forward rather than a live id/name.
    pub forwarded_from: Option<String>,
}

impl ResolvedWorkspaceSelection {
    /// Standard warning message when this selection resolved via a retired name.
    pub fn forward_warning(&self) -> Option<String> {
        self.forwarded_from
            .as_deref()
            .map(|retired| workspace_registry::workspace_forward_warning(retired, &self.workspace))
    }
}

/// Runtime selection and forwarding warning for one CLI tool invocation.
#[derive(Default)]
pub struct CliToolWorkspaceBinding {
    /// Runtime to use when the selected workspace differs from the current checkout.
    pub core: Option<orbit_core::Core>,
    /// Warning to print when the input selected a retired workspace name.
    pub forward_warning: Option<String>,
}

/// Stat-based fingerprint of the layered `config.toml` files a runtime's
/// settings are resolved from: the global `config.toml` and the workspace
/// `.orbit/config.toml`.
///
/// This is the config-only slice of [`RegisteredRuntimeStamp`], split out so
/// a long-lived host that keeps a built runtime (the dashboard) can notice a
/// config edit with only `stat` calls — no registry, plugin-store or audit
/// reads per request. Size and modification time, not content, so a
/// same-length edit inside one mtime tick is missed, as with the other
/// stamps here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLayerStamp {
    global_config: FileStamp,
    workspace_config: FileStamp,
}

impl ConfigLayerStamp {
    /// Stamp the config layers for a workspace rooted at `workspace_root`
    /// (its `.orbit` directory) under `global_root`. An absent or unreadable
    /// file stamps as nothing, so a file that later appears or disappears is
    /// itself a change.
    ///
    /// The paths mirror `ConfigRoots::new(global_root, workspace_root)` in
    /// Core's composition.
    pub fn read(global_root: &Path, workspace_root: &Path) -> Self {
        Self {
            global_config: FileStamp::read(&global_root.join(CONFIG_TOML_FILE)),
            workspace_config: FileStamp::read(&workspace_root.join(CONFIG_TOML_FILE)),
        }
    }
}

/// Freshness stamp for the inputs [`super::RegisteredRuntimeFactory`] reads while it
/// composes a runtime for one registered checkout.
///
/// Size and modification time, not content: the point is for a long-lived host
/// that keeps a built runtime to notice an edit without re-opening anything. A
/// caller that also compares the registry records it resolved (as the MCP
/// server does) covers same-size edits to those records; the stamp covers the
/// remaining composition inputs — the rest of the workspace registry file,
/// the host registry that supplies serving-host operating systems, the
/// checkout's own `config.yaml` task binding, and both `config.toml` layers
/// the runtime settings (crews, default crew, execution policy, this
/// machine's `[machine]` identity, and the workspace `[plugin_enablement]`
/// toggles) are resolved from at open — plus the host plugin rows, which
/// decide the plugin tool surface and live in the plugin store, not a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredRuntimeStamp {
    registry: FileStamp,
    host_registry: FileStamp,
    workspace_binding: FileStamp,
    pending_rebind: FileStamp,
    config: ConfigLayerStamp,
    /// The host plugin rows. A host `orbit plugin enable|disable` writes the
    /// plugin store, not a config file, so without this a cached runtime would
    /// keep serving the tool surface it was built with. A workspace toggle
    /// lives in `workspace_config` and is covered there. A store that cannot
    /// be read yet (a fresh host before its first open migrates it) serves no
    /// plugins, so it stamps as empty rather than forcing a reopen.
    host_plugins: Vec<InstalledPlugin>,
}

impl RegisteredRuntimeStamp {
    /// Stamp the composition inputs for `checkout`. An absent or unreadable
    /// file stamps as nothing, so a file that later appears or disappears is
    /// itself a change.
    ///
    /// The `config.toml` paths mirror `ConfigRoots::new(global_root,
    /// shared_root)` in Core's composition, where a registered checkout's
    /// shared root is its own `.orbit` directory.
    pub fn read(global_root: &Path, checkout: &WorkspaceCheckout) -> Self {
        let host_plugins =
            host_plugin_rows(orbit_core::app::workspace::store_opener(), global_root)
                .unwrap_or_default();
        Self::read_with_host_plugins(global_root, checkout, host_plugins)
    }

    /// Stamp composition inputs using host plugin rows already read by a
    /// long-lived host, avoiding a second config resolution and store open.
    pub fn read_with_host_plugins(
        global_root: &Path,
        checkout: &WorkspaceCheckout,
        host_plugins: Vec<InstalledPlugin>,
    ) -> Self {
        Self {
            registry: FileStamp::read(&workspace_registry::registry_path_for(global_root)),
            host_registry: FileStamp::read(&orbit_registry::hosts::hosts_path(global_root)),
            workspace_binding: FileStamp::read(&workspace_config_path(&checkout.orbit_dir)),
            pending_rebind: FileStamp::read(
                &global_root.join(crate::workspace_rebind::PENDING_REBIND),
            ),
            config: ConfigLayerStamp::read(global_root, &checkout.orbit_dir),
            host_plugins,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp(Option<(SystemTime, u64)>);

impl FileStamp {
    fn read(path: &Path) -> Self {
        Self(
            std::fs::metadata(path)
                .and_then(|metadata| Ok((metadata.modified()?, metadata.len())))
                .ok(),
        )
    }
}

/// How much state opening a runtime may write.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenAccess {
    /// An ordinary command.
    Write,
    /// An observation command: no stale-run reconciliation on open.
    ReadOnly,
    /// A [`Self::ReadOnly`] report that opens write-free while a migration is
    /// pending.
    Report,
    /// An inspection report: no store, registry or layout creation or
    /// migration on open.
    Observational,
}
