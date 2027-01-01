//! The backend a plugin's tools share, and the registry tools built on it.

use orbit_common::OrbitError;
use orbit_tools::plugin::{
    DeliveredPluginSecret, LoadedPlugin, McpBackend, McpExpectedTool, PluginBackend,
    PluginBackendSpec, PluginConfigSection, PluginFileGuardRef, PluginProgramGrants,
    PluginSecretDelivery, PluginSecretRotation, PluginSecretSource, PluginTool, PluginToolBinding,
    ProgramGrantStore,
};
use orbit_types::plugin::{
    InstalledPlugin, PluginBackendType, PluginGrantSet, PluginProvenance, parse_stored_grants,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::content::InstalledFileGuard;
use super::grants::{HostProgramGrants, recorded_program_grants};
use super::paths::plugin_state_dir;
use super::secrets::{PluginSecretStore, PluginSecretSwap, PluginSecretValue};

/// Host context for building a plugin's shared [`PluginBackend`].
///
/// `secrets` is where the manifest's declared secrets are read from on each
/// call: the host store for an installed plugin, a golden's fixtures for
/// `orbit plugin test`, and `None` for a backend that never runs (validate),
/// whose calls would carry no secrets.
pub struct PluginBackendContext {
    pub provenance: PluginProvenance,
    pub state_dir: PathBuf,
    pub global_root: PathBuf,
    pub grants: PluginGrantSet,
    pub config: PluginConfigSection,
    pub program_grants: PluginProgramGrants,
    pub program_grant_store: ProgramGrantStore,
    pub file_guard: PluginFileGuardRef,
    pub secrets: Option<Arc<dyn PluginSecretSource>>,
}

/// The host's secret store as one installed plugin's secret source: the
/// plugin's own file under the store and nothing else, read on every call and
/// written back only through the store's compare-and-swap.
struct HostPluginSecrets {
    store: PluginSecretStore,
    plugin: String,
}

impl PluginSecretSource for HostPluginSecrets {
    fn read(
        &self,
        names: &[String],
    ) -> Result<BTreeMap<String, DeliveredPluginSecret>, OrbitError> {
        let mut delivered = BTreeMap::new();
        for name in names {
            if let Some(secret) = self.store.get(&self.plugin, name)? {
                delivered.insert(
                    name.clone(),
                    DeliveredPluginSecret {
                        value: secret.value.expose().to_string(),
                        version: secret.version,
                    },
                );
            }
        }
        Ok(delivered)
    }

    fn compare_and_swap(
        &self,
        name: &str,
        value: &str,
        expected_version: Option<&str>,
    ) -> Result<PluginSecretRotation, OrbitError> {
        // The operator's limits apply to a backend's value too; the refusal
        // never quotes it.
        let value = PluginSecretValue::new(value.to_string())?;
        Ok(
            match self
                .store
                .compare_and_swap(&self.plugin, name, &value, expected_version)?
            {
                PluginSecretSwap::Applied { version } => PluginSecretRotation::Applied { version },
                PluginSecretSwap::Stale { .. } => PluginSecretRotation::Stale,
            },
        )
    }
}

/// The backend every tool of this plugin shares: the spec for `exec`, or one
/// long-lived server proxy for `mcp` (design §4.2).
pub fn plugin_backend(
    global_root: &Path,
    installed: &InstalledPlugin,
    plugin: &LoadedPlugin,
    plugin_config: &BTreeMap<String, Value>,
) -> PluginBackend {
    installed_plugin_backend(global_root, installed, plugin, plugin_config, None)
}

pub(super) fn installed_plugin_backend(
    global_root: &Path,
    installed: &InstalledPlugin,
    plugin: &LoadedPlugin,
    plugin_config: &BTreeMap<String, Value>,
    store: Option<&orbit_store::Store>,
) -> PluginBackend {
    let program_grants = recorded_program_grants(global_root, &installed.name);
    let mut program_grant_store = ProgramGrantStore::default();
    if !program_grants.followed_programs.is_empty()
        && let Some(store) = store
    {
        program_grant_store.0 = Some(Arc::new(HostProgramGrants {
            store: store.clone(),
        }));
    }
    // A row reaching this point either parsed cleanly, or is on the
    // register-inactive-tools path where the grant set no longer matters
    // (`unknown_grant_diagnostic` already refused it); either way there is no
    // error to surface here.
    let grants = parse_stored_grants(&installed.grants).unwrap_or_default();
    // `{{config.<key>}}` resolves against the effective section: what the
    // operator configured in `[plugins.<ns>]`, over what the manifest
    // defaults (§1).
    let config = super::config::plugin_config_section(plugin, plugin_config);
    build_plugin_backend(
        plugin,
        PluginBackendContext {
            provenance: PluginProvenance {
                name: installed.name.clone(),
                version: installed.version.clone(),
                manifest_digest: plugin.manifest_digest.clone(),
                // The audit row carries the set as recorded, scopes included:
                // "ran with `fs`" and "ran with `fs` narrowed to one directory"
                // are different facts about the same call (design §4.4).
                grants: grants.to_recorded(),
            },
            state_dir: plugin_state_dir(global_root, &installed.name),
            global_root: global_root.to_path_buf(),
            grants,
            config,
            // The paths the enabling command resolved, never this caller's
            // `PATH`: which process spawns the backend must not change what it
            // may execute (design §4.3).
            program_grants,
            program_grant_store,
            file_guard: PluginFileGuardRef(Some(Arc::new(InstalledFileGuard))),
            // The installed row's name keys the store, so a plugin reads its own
            // file and no other plugin's, whatever its manifest declares.
            secrets: Some(Arc::new(HostPluginSecrets {
                store: PluginSecretStore::new(global_root),
                plugin: installed.name.clone(),
            })),
        },
    )
}

/// Construct the backend shared by runtime registration and conformance.
pub fn build_plugin_backend(plugin: &LoadedPlugin, context: PluginBackendContext) -> PluginBackend {
    let PluginBackendContext {
        provenance,
        state_dir,
        global_root,
        grants,
        config,
        program_grants,
        program_grant_store,
        file_guard,
        secrets,
    } = context;
    let declared = plugin
        .manifest
        .spec
        .secrets
        .iter()
        .map(|secret| secret.name.clone())
        .collect();
    let rotatable = plugin
        .manifest
        .spec
        .secrets
        .iter()
        .filter(|secret| secret.rotatable)
        .map(|secret| secret.name.clone())
        .collect();
    let spec = Arc::new(PluginBackendSpec {
        provenance,
        plugin_root: plugin.root.clone(),
        state_dir,
        global_root,
        command: plugin.backend_command.clone(),
        args: plugin.manifest.spec.backend.args.clone(),
        timeout_ms: plugin.manifest.spec.backend.timeout_ms,
        sandbox: plugin.manifest.spec.backend.sandbox,
        permissions: plugin.manifest.spec.permissions.clone(),
        programs: plugin.manifest.spec.requires.programs.clone(),
        program_paths: program_grants.programs,
        followed_programs: program_grants.followed_programs,
        program_grant_store,
        file_guard,
        config,
        grants,
        secrets: secrets
            .map(|source| PluginSecretDelivery::new(declared, source).with_rotatable(rotatable))
            .unwrap_or_default(),
    });
    match plugin.manifest.spec.backend.backend_type {
        PluginBackendType::Exec => PluginBackend::Exec(spec),
        PluginBackendType::Mcp => {
            let expected = plugin
                .tools
                .iter()
                .map(|tool| McpExpectedTool {
                    verb: tool.verb.clone(),
                    input_schema: tool
                        .input_schema_declared
                        .then(|| tool.input_schema.clone()),
                })
                .collect();
            PluginBackend::Mcp(Arc::new(McpBackend::new(spec, expected)))
        }
    }
}

pub(super) fn plugin_tool(
    plugin: &LoadedPlugin,
    tool: &orbit_tools::plugin::ResolvedPluginTool,
    name: &str,
    binding: Arc<PluginToolBinding>,
    backend: PluginBackend,
) -> PluginTool {
    PluginTool {
        name: name.to_string(),
        verb: tool.verb.clone(),
        description: plugin_tool_description(plugin, tool),
        parameters: tool.parameters.clone(),
        input_schema: tool
            .input_schema_declared
            .then(|| tool.input_schema.clone()),
        execution_kind: tool.execution_kind,
        compiled_input_schema: tool.compiled_input_schema.clone(),
        output_schema: tool.output_schema.clone(),
        binding,
        backend,
    }
}

/// A plugin tool's own description, with the plugin named so an agent
/// reading `tools/list` can tell where the tool came from.
fn plugin_tool_description(
    plugin: &LoadedPlugin,
    tool: &orbit_tools::plugin::ResolvedPluginTool,
) -> String {
    let attribution = format!(
        "Provided by the '{}' plugin v{}.",
        plugin.namespace(),
        plugin.manifest.metadata.version
    );
    if tool.description.trim().is_empty() {
        attribution
    } else {
        format!("{} {attribution}", tool.description.trim())
    }
}
