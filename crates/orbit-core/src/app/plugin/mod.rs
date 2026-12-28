//! The plugin lifecycle, inspection and tool dispatch entry: install,
//! enable, disable, remove, inspect, validate, migrate and sync (design
//! `docs/design/plugins/2_design.md` §3).
//!
//! Install is global only: a plugin lives once per host under
//! `~/.orbit/plugins/<ns>/<version>/` and every workspace on that host shares
//! it. A checkout keeps only its `.orbit/plugins.yaml` pins, which git ignores
//! with the rest of `.orbit/`.
//!
//! Beyond tools, a plugin contributes definitions, seeded schedules
//! (`seed`), skills (`skill`), a `[plugins.<ns>]` config section,
//! dashboard panels (`panel`), conformance goldens (`conformance`) and
//! the names of the secrets an operator sets for it (`secret`).
//! Everything a plugin contributes is refused as a unit: a manifest whose
//! definitions break the §4.5 rules registers no tools either, because half a
//! plugin is not a state an operator can reason about.
//!
//! Tier: composing. Names: skill, task.

mod build;
mod conformance;
mod dashboard;
mod decision_apply;
mod dispatch;
mod inspect;
mod install;
mod lifecycle;
mod mcp_surface;
mod page;
mod panel;
mod runtime;
mod scaffold;
mod secret;
mod seed;
mod skill;
mod visibility;

use orbit_common::OrbitError;
use orbit_common::governance::authorization::DASHBOARD_PLUGIN_PAGE_ACTION;
use orbit_tools::ToolContext;
use orbit_tools::plugin::{LoadedPlugin, resolve_declared_programs};
use orbit_types::plugin::{PluginGrantSet, PluginProvenance};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;

use super::exec::{self, App, DashboardRow, Operation};
use crate::Core;
use crate::app::exec::Caller;
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::tool_exec::CapabilityEnforcement;
use dispatch::{PluginApp, manifest_preview_backend_inputs};

pub(crate) use crate::runtime::plugin::definitions::{
    load_plugin_definitions, read_definition_provenance, shipped_job_names,
};
pub(crate) use decision_apply::TaskPort;
pub(crate) use inspect::{
    PluginDoctorResult, PluginValidationReport, plugin_file_doctor, validate_plugin_dir,
    validate_plugin_dir_for_workspace,
};
pub(crate) use install::install_plugin_reporting_enable;
pub(crate) use lifecycle::{
    PluginEnableResult, PluginSyncOutcome, enable_plugin_from_dashboard, migrate_plugin_sidecars,
    workspace_plugin_toggles,
};
pub(crate) use mcp_surface::{
    FileIdentity, FileStamp, global_only_config, global_only_config_with_env,
};
pub(crate) use panel::{plugin_panel_refresh_ms, read_plugin_panel};
pub(crate) use runtime::{ensure_plugin_state_visible, stale_plugin_callback_session_count};
pub(crate) use seed::{DEFAULT_AUTO_TASK_FILES, plugin_seeded_definitions};
pub(crate) use visibility::{InactivePlugin, PluginActivity, inactive_plugin, is_listed};
// The operations integration fixtures drive directly, public only under the
// dev-only `test-support` feature.
#[cfg(not(feature = "test-support"))]
pub(crate) use conformance::test_plugin_dir;
pub use dashboard::{DashboardScope, DashboardToggle, PanelRead};
#[cfg(not(feature = "test-support"))]
pub(crate) use inspect::{list_plugins, plugin_build_doctor, plugin_doctor, show_plugin};
#[cfg(not(feature = "test-support"))]
pub(crate) use install::upgrade_plugin;
#[cfg(not(feature = "test-support"))]
pub(crate) use lifecycle::{
    disable_plugin, disable_plugin_in_workspace, enable_plugin, enable_plugin_in_workspace,
    remove_plugin, sync_plugins,
};
pub use page::{PageAction, PageActionRun, PageCall, PageSource};
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime::add_plugin;
#[cfg(not(feature = "test-support"))]
pub(crate) use secret::{list_plugin_secrets, remove_plugin_secret, set_plugin_secret};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::adapter::command::{
    MAX_PLUGIN_SECRET_BYTES, PluginCliGroup, PluginCliVerb, PluginSecretValue,
    execute_global_plugin_tool, host_plugin_cli_groups, host_plugin_rows,
    refuse_plugin_child_cli_command, refuse_plugin_child_remote_callback,
};
pub use conformance::{PluginTestOptions, PluginTestReport, PluginTestValidationGate};
pub use inspect::{PluginSummary, PluginSummaryJsonProfile, plugin_summary_json};
pub use install::{
    PluginAddOptions, PluginCodeChange, PluginPermissionChange, PluginUpgradeOptions,
    PluginUpgradeResult,
};
pub use lifecycle::{
    PluginEnableOptions, PluginMigrateRequest, PluginRemoveOptions, load_sidecar_manifest,
};
pub use mcp_surface::{HostPluginMcpCache, HostPluginMcpSurface};
pub use secret::PluginSecretStatus;
pub use seed::PluginSeedOutcome;
pub use skill::PluginSkillLink;

#[cfg(feature = "test-support")]
pub use conformance::test_plugin_dir;
#[cfg(feature = "test-support")]
pub use inspect::{list_plugins, plugin_build_doctor, plugin_doctor, show_plugin};
#[cfg(feature = "test-support")]
pub use install::{install_plugin, upgrade_plugin};
#[cfg(feature = "test-support")]
pub use lifecycle::{
    disable_plugin, disable_plugin_in_workspace, enable_plugin, enable_plugin_in_workspace,
    remove_plugin, sync_plugins,
};
#[cfg(feature = "test-support")]
pub use runtime::add_plugin;
#[cfg(feature = "test-support")]
pub use secret::{list_plugin_secrets, remove_plugin_secret, set_plugin_secret};

/// What `orbit plugin add --enable` produced, kept alongside the install
/// summary rather than collapsed into it, so the CLI can render seeded
/// schedules, linked skills and warnings the same way `orbit plugin enable`
/// does. `code_change` is set when it replaced different files. `seeded`,
/// `skills` and `warnings` are empty when `--enable` was not set.
#[derive(Debug, Clone)]
pub struct PluginAddResult {
    pub summary: PluginSummary,
    pub code_change: Option<PluginCodeChange>,
    pub seeded: Vec<PluginSeedOutcome>,
    pub skills: Vec<PluginSkillLink>,
    pub warnings: Vec<String>,
}

/// One plugin command, shared by the surfaces that invoke it.
pub enum Command<'a> {
    Add {
        source: String,
        options: PluginAddOptions,
    },
    Upgrade {
        name: String,
        source: Option<String>,
        options: PluginUpgradeOptions,
    },
    Enable {
        name: String,
        options: PluginEnableOptions,
        workspace: bool,
    },
    Disable {
        name: String,
        workspace: bool,
    },
    Remove {
        name: String,
        options: PluginRemoveOptions,
        confirmed: bool,
    },
    List,
    Show(String),
    Doctor,
    SetSecret {
        plugin: String,
        name: String,
        /// Reads the value after the app has checked state visibility.
        read: &'a dyn Fn() -> Result<PluginSecretValue, OrbitError>,
        trailing_args: bool,
    },
    ListSecrets(String),
    RemoveSecret {
        plugin: String,
        name: String,
    },
    Validate {
        dir: PathBuf,
        first_party: bool,
        render: bool,
    },
    Test {
        dir: PathBuf,
        options: PluginTestOptions,
    },
    Scaffold {
        namespace: String,
        dir: Option<PathBuf>,
        force: bool,
    },
    Sync {
        dry_run: bool,
        grants: Vec<String>,
    },
    Migrate(PluginMigrateRequest),
    DashboardToggle(DashboardToggle),
    ReadPanel {
        namespace: String,
        panel: String,
    },
    /// An active page's files, for the dashboard to write into one document.
    ReadPage {
        namespace: String,
        page: String,
    },
    /// Check one call a page makes; the dashboard runs the checked call.
    CallPage {
        namespace: String,
        page: String,
        tool: String,
        input: Value,
    },
    /// Check one action a page asks to run, for the dashboard's
    /// confirmation. Requires the operator session; nothing runs.
    CheckPageAction {
        namespace: String,
        page: String,
        tool: String,
        input: Value,
    },
    /// Run one action the operator confirmed. Audited whether refused or run.
    RunPageAction(Box<PageActionRun>),
    /// A manifest-defined tool reached through the existing tool entry.
    InvokeTool(Box<ToolCall<'a>>),
    /// Check whether a plugin namespace is enabled in the bound workspace.
    WorkspaceEnabled(String),
    /// Whether the host's installed plugin rows changed since the workspace opened.
    InstalledChanged,
}

/// Tool arguments and a context assembled by the audited tool entry.
pub struct ToolCall<'a> {
    pub(crate) name: &'a str,
    pub(crate) input: Value,
    pub(crate) context: ToolContext,
    pub(crate) enforcement: CapabilityEnforcement,
}

/// A scaffold's generated source tree.
pub struct Scaffold {
    pub namespace: String,
    pub source: String,
    pub root: String,
    pub files: Vec<String>,
}

/// What the command produced, before the caller renders it.
pub enum Outcome {
    Added(PluginAddResult),
    Upgraded(PluginUpgradeResult),
    Enabled(PluginEnableResult),
    Disabled(PluginSummary),
    Removed(PathBuf),
    Listed(Vec<PluginSummary>),
    Shown {
        plugin: PluginSummary,
        state_visible: bool,
    },
    Diagnosed {
        results: Vec<PluginDoctorResult>,
        stale_callbacks: usize,
        issues: usize,
    },
    SecretSet(PluginSecretStatus),
    SecretsListed(Vec<PluginSecretStatus>),
    SecretRemoved(bool),
    Validated(PluginValidationReport),
    Tested(PluginTestReport),
    Scaffolded(Scaffold),
    Synced(Vec<PluginSyncOutcome>),
    Migrated(String, Option<PathBuf>),
    /// The toggled plugin, or `None` when no plugin has that name.
    DashboardToggled(Option<PluginSummary>),
    Panel(Box<PanelRead>),
    Page(Box<PageSource>),
    PageCall(Box<PageCall>),
    PageAction(Box<PageAction>),
    ToolOutput(Value),
    WorkspaceEnabled(bool),
    InstalledChanged(bool),
}

/// Authorize, audit and run one plugin command.
pub fn exec(core: &Core, command: Command<'_>) -> Result<Outcome, crate::Error> {
    exec::run::<PluginApp<'_>>(core, command)
}

#[cfg(test)]
mod tests;
