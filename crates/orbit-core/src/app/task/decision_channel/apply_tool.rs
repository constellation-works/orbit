//! The operator's apply-tool allowlist (design
//! `docs/design/human-decision-channel/2_design.md` §12.5).
//!
//! A human answer to a plugin's request is consent to one effect, not
//! consent for the plugin to run its apply tool at operator ceiling. That
//! consent is the operator's, given once per tool from the interactive CLI
//! and pinned to the plugin's manifest digest at allow time. It lives in
//! `apply-tools.json` beside the channel store, so the same sandbox mask
//! hides it from agents and plugin children. A missing file is an empty
//! allowlist, and an entry whose plugin's installed digest has changed is
//! suspended until it is allowed again.

use chrono::{DateTime, Utc};
use orbit_common::{DecisionRefusalCode as Refusal, OrbitError};
use orbit_store::Store;
use orbit_types::plugin::{
    InstalledPlugin, PluginExecutionKind, PluginMcpScope, namespace_collides_with_tool,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::store;
use crate::runtime::plugin::cache::load_installed_plugin;
use crate::runtime::plugin::grants::verify_install_path;

const STORE_FILE: &str = "apply-tools.json";

const LOCK_FILE: &str = "apply-tools.lock";

const STORE_SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct ApplyToolStoreFile {
    schema_version: u32,
    #[serde(default)]
    tools: BTreeMap<String, ApplyToolEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ApplyToolEntry {
    tool: String,
    plugin: String,
    manifest_digest: String,
    allowed_by: String,
    allowed_at: DateTime<Utc>,
}

/// Whether an allowlisted apply tool may currently be raised and applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionApplyToolState {
    /// The installed plugin's manifest digest matches the one allowed.
    Allowed,
    /// The plugin was upgraded or removed since the allow; it must be
    /// allowed again.
    Suspended,
}

/// One allowlist entry as the operator surfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionApplyTool {
    /// The apply tool, `<ns>.<verb>`.
    pub tool: String,
    /// The plugin namespace that owns the tool.
    pub plugin: String,
    /// The plugin's manifest digest when the tool was allowed.
    pub manifest_digest: String,
    /// The installed plugin's manifest digest now, when it is installed.
    pub installed_manifest_digest: Option<String>,
    /// The operator who allowed it.
    pub allowed_by: String,
    /// When it was allowed.
    pub allowed_at: DateTime<Utc>,
    /// Whether it is allowed or suspended.
    pub state: DecisionApplyToolState,
}

/// This host's allowlist: the store under `global_root` and the host's
/// installed-plugin records it checks entries against.
pub(crate) struct ApplyToolAllowlist<'a> {
    global_root: PathBuf,
    host: &'a Store,
}

impl<'a> ApplyToolAllowlist<'a> {
    pub(crate) fn new(global_root: &Path, host: &'a Store) -> Self {
        Self {
            global_root: global_root.to_path_buf(),
            host,
        }
    }

    /// Allow `tool` as a decision apply tool on this host, pinned to its
    /// plugin's installed manifest digest. Re-allowing a suspended entry
    /// pins it to the new digest. Operator-surface only: the CLI refuses
    /// agent envelopes before reaching here, and no tool maps to it.
    pub(crate) fn allow(
        &self,
        tool: &str,
        operator: &str,
    ) -> Result<DecisionApplyTool, OrbitError> {
        let tool = tool.trim();
        let installed = self.owner(tool)?.ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "no installed plugin declares `{tool}`; install it with `orbit plugin add` first"
            ))
        })?;
        self.verify_installed(&installed, tool)?;
        let _lock = store::lock_store_file(&self.global_root, LOCK_FILE, "decision apply tools")?;
        let mut file = self.read()?;
        let entry = ApplyToolEntry {
            tool: tool.to_string(),
            plugin: installed.name.clone(),
            manifest_digest: installed.manifest_digest.clone(),
            allowed_by: operator.to_string(),
            allowed_at: Utc::now(),
        };
        file.tools.insert(entry.tool.clone(), entry.clone());
        self.write(&file)?;
        Ok(info(entry, Some(installed.manifest_digest)))
    }

    /// Remove `tool` from this host's allowlist immediately.
    /// Operator-surface only, like [`Self::allow`].
    pub(crate) fn revoke(&self, tool: &str) -> Result<DecisionApplyTool, OrbitError> {
        let tool = tool.trim();
        let _lock = store::lock_store_file(&self.global_root, LOCK_FILE, "decision apply tools")?;
        let mut file = self.read()?;
        let entry = file.tools.remove(tool).ok_or_else(|| {
            OrbitError::InvalidInput(format!("`{tool}` is not an allowed decision apply tool"))
        })?;
        self.write(&file)?;
        let installed = self.installed_digest(&entry.plugin)?;
        Ok(info(entry, installed))
    }

    /// This host's allowlisted apply tools, each with its current state.
    pub(crate) fn list(&self) -> Result<Vec<DecisionApplyTool>, OrbitError> {
        let mut digests: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut tools = Vec::new();
        for entry in self.read()?.tools.into_values() {
            let installed = match digests.get(&entry.plugin) {
                Some(digest) => digest.clone(),
                None => {
                    let digest = self.installed_digest(&entry.plugin)?;
                    digests.insert(entry.plugin.clone(), digest.clone());
                    digest
                }
            };
            tools.push(info(entry, installed));
        }
        Ok(tools)
    }

    /// Refuse an apply tool absent from the allowlist (including when the
    /// store does not exist yet), or one allowed under another manifest
    /// digest than `manifest_digest`, the plugin's installed one.
    pub(crate) fn require_allowed(
        &self,
        tool: &str,
        manifest_digest: &str,
    ) -> Result<(), OrbitError> {
        let file = self.read()?;
        let Some(entry) = file.tools.get(tool) else {
            return Err(OrbitError::decision_refused(
                Refusal::CallerNotAllowed,
                format!(
                    "the apply tool is not allowed on this host; the operator allows it with `orbit decision apply-tool allow {tool}`"
                ),
            ));
        };
        if entry.manifest_digest != manifest_digest {
            return Err(OrbitError::decision_refused(
                Refusal::PluginUnavailable,
                format!(
                    "the apply tool is suspended because its plugin changed since it was allowed; the operator re-allows it with `orbit decision apply-tool allow {tool}`"
                ),
            ));
        }
        Ok(())
    }

    /// Check that `installed`'s manifest still loads at its recorded digest
    /// and declares `tool` in the apply shape: mutating, not agent-callable,
    /// with no MCP scope, so no agent can call the effect directly.
    pub(crate) fn verify_installed(
        &self,
        installed: &InstalledPlugin,
        tool: &str,
    ) -> Result<(), OrbitError> {
        verify_install_path(&self.global_root, installed).map_err(|_| {
            OrbitError::decision_refused(
                Refusal::PluginUnavailable,
                "the recorded plugin install path is unavailable",
            )
        })?;
        let manifest = load_installed_plugin(installed)
            .ok()
            .filter(|manifest| manifest.manifest_digest == installed.manifest_digest)
            .ok_or_else(|| {
                OrbitError::decision_refused(
                    Refusal::PluginUnavailable,
                    "the installed plugin manifest is unavailable or has changed",
                )
            })?;
        if !manifest.tools.iter().any(|declared| {
            manifest.tool_name(&declared.verb, installed.first_party) == tool
                && declared.execution_kind == PluginExecutionKind::Mutating
                && !declared.agent_callable
                && declared.mcp_scope == PluginMcpScope::None
        }) {
            return Err(OrbitError::decision_refused(
                Refusal::AnswerNotApplicable,
                "the apply tool must be declared mutating, agent_callable: false and mcp_scope: none",
            ));
        }
        Ok(())
    }

    /// The installed plugin whose namespace owns `tool`: `<ns>.<verb>`, or
    /// `orbit.<ns>.<verb>` for a first-party plugin.
    fn owner(&self, tool: &str) -> Result<Option<InstalledPlugin>, OrbitError> {
        let Some((prefix, verb)) = tool.rsplit_once('.') else {
            return Err(invalid_tool(tool));
        };
        if prefix.is_empty() || verb.is_empty() {
            return Err(invalid_tool(tool));
        }
        let host = self.host.read()?;
        let plugins = host.plugin();
        let mut candidates = vec![prefix];
        candidates.extend(prefix.strip_prefix("orbit."));
        for namespace in candidates {
            if let Some(installed) = plugins.get(namespace)?
                && namespace_collides_with_tool(&installed.name, installed.first_party, tool)
            {
                return Ok(Some(installed));
            }
        }
        Ok(None)
    }

    fn installed_digest(&self, plugin: &str) -> Result<Option<String>, OrbitError> {
        Ok(self
            .host
            .read()?
            .plugin()
            .get(plugin)?
            .map(|installed| installed.manifest_digest))
    }

    fn read(&self) -> Result<ApplyToolStoreFile, OrbitError> {
        let Some((path, body)) = store::read_store_file(&self.global_root, STORE_FILE)? else {
            return Ok(ApplyToolStoreFile {
                schema_version: STORE_SCHEMA_VERSION,
                tools: BTreeMap::new(),
            });
        };
        serde_json::from_str(&body).map_err(|error| {
            OrbitError::Execution(format!(
                "decision apply-tool allowlist at {} is unreadable: {error}",
                path.display()
            ))
        })
    }

    /// Callers hold the allowlist lock across their read-modify-write.
    fn write(&self, file: &ApplyToolStoreFile) -> Result<(), OrbitError> {
        let body = serde_json::to_string(file).map_err(|error| {
            OrbitError::Execution(format!("serialize decision apply tools: {error}"))
        })?;
        store::write_store_file(&self.global_root, STORE_FILE, &body)
    }
}

fn info(entry: ApplyToolEntry, installed: Option<String>) -> DecisionApplyTool {
    let state = if installed.as_deref() == Some(entry.manifest_digest.as_str()) {
        DecisionApplyToolState::Allowed
    } else {
        DecisionApplyToolState::Suspended
    };
    DecisionApplyTool {
        tool: entry.tool,
        plugin: entry.plugin,
        manifest_digest: entry.manifest_digest,
        installed_manifest_digest: installed,
        allowed_by: entry.allowed_by,
        allowed_at: entry.allowed_at,
        state,
    }
}

fn invalid_tool(tool: &str) -> OrbitError {
    OrbitError::InvalidInput(format!("`{tool}` is not a plugin tool name `<ns>.<verb>`"))
}
