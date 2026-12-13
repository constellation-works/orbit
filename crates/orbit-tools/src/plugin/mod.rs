//! Plugin loading and execution: read a `plugin.yaml` v2 directory, resolve
//! its schemas, apply the namespace rules, and turn each declared tool into
//! a registry entry backed by the plugin's `exec` or `mcp` backend running
//! under the granted sandbox profile.
//!
//! Design: `docs/design/plugins/2_design.md`. Lifecycle (install, enable,
//! grants, pin file) lives in `orbit-core`; this module owns everything that
//! needs a plugin directory and a tool registry and nothing that needs a
//! store.

mod backend;
mod build;
mod callback;
mod envelope;
mod lifecycle;
mod line_queue;
mod loader;
mod mcp;
mod mcp_result;
mod migrate;
mod schema;
mod source;
mod tool;

pub use backend::{
    BrokeredCaller, DECISION_CHANNEL_STORE_DIR, DeliveredPluginSecret, DroppedFsRoot,
    ORBIT_PRODUCT_MARKER, PLUGIN_GRANT_WITNESS_DIR, PLUGIN_SECRET_STORE_DIR,
    PLUGIN_TIMEOUT_CEILING_MS, PluginBackendSpec, PluginConfigSection, PluginProgramGrantStore,
    PluginProgramGrants, PluginProgramStatus, PluginSandboxProfile, PluginSecretDelivery,
    PluginSecretRotation, PluginSecretSource, ProgramGrantStore, RenderedFsRoots,
    mark_resolution_drift, orbit_product_markers_above_roots, plugin_grant_witness_relative,
    program_statuses, render_fs_roots, resolve_declared_programs, resolve_program_with_link,
};
pub use build::{
    PLUGIN_BUILD_DENIED_ENV, PLUGIN_BUILD_DENIED_ENV_PREFIXES, PLUGIN_BUILD_DIR_PREFIX,
    PLUGIN_BUILD_TOOLCHAIN_LOCATORS, PluginBuildDir, PluginBuildHostEnv, PluginBuildPhase,
    PluginBuildPlan, PluginBuildResult, PluginBuildRun, ResolvedBuildProgram,
    install_plugin_build_outputs, installed_artifact_digest, is_denied_build_env,
    is_live_plugin_build_dir, plan_plugin_build, plugin_artifact_digest, plugin_build_environment,
    prebuilt_outputs_present, run_plugin_build,
};
pub use callback::{
    CallbackResolution, HostRouteOutcome, ORBIT_PLUGIN_CALLBACK_ENV, ORBIT_PLUGIN_CALLBACK_FD_ENV,
    ORBIT_PLUGIN_ENV, PLUGIN_CALLBACK_FD, PLUGIN_HOST_ROUTE_FD, PluginCallbackIdentity,
    PluginCallbackSession, RUN_BINDING_RECHECK_CALLBACK, forward_host_routed_callback,
    is_host_routed_callback_tool, recheck_run_binding_on_host_route, resolve_plugin_callback,
    resolve_plugin_callback_session, retired_callback_credential,
    stale_plugin_callback_session_count, unidentified_plugin_child,
};
pub use envelope::{
    PLUGIN_ENVELOPE_SCHEMA_VERSION, parse_response, take_delivered_plugin_secret_names,
    take_plugin_secret_updates, validate_output,
};
pub use lifecycle::{BrokerCall, BrokerSessions};
pub use loader::{
    FIRST_PARTY_MANIFEST_DIGESTS, LoadedPlugin, LoadedPluginPage, LoadedPluginTestFile,
    MAX_PLUGIN_PAGE_BYTES, MAX_PLUGIN_PAGE_FILES, MAX_PLUGIN_PAGE_NAME_BYTES,
    PluginDefinitionFiles, PluginLoadError, PluginPageBundle, PluginPageError, PluginPageFile,
    PluginValidationPolicy, ResolvedPluginTool, first_party_source, fs_write_root_covers,
    load_plugin_dir, load_plugin_dir_without_tests, manifest_digest, manifest_refusal, page_digest,
    page_digest_diagnostic, physical_with_missing_tail, plugin_pages_unchanged,
    plugin_symlink_refusal, refuse_covering_fs_write_roots, refuse_plugin_tree_symlinks,
    resolve_plugin_definitions, validate_loaded_plugin,
};
pub use mcp::McpBackend;
pub use mcp_result::McpExpectedTool;
pub use migrate::{SidecarManifest, load_sidecar_manifest, migrate_sidecars};
pub use schema::{CompiledSchema, input_schema_from_params, params_from_input_schema};
pub use source::{
    PluginSourceRequest, ResolvedCommit, ResolvedSource, resolve_plugin_root, resolve_plugin_source,
};
pub use tool::{PluginBackend, PluginTool, PluginToolBinding};

#[cfg(test)]
mod tests;
