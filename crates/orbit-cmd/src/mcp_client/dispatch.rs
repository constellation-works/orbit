//! Reconcile Orbit's server entry into each selected client's config.

use orbit_common::EnvSnapshot;
use orbit_common::OrbitError;
use orbit_common::fs::path::home_dir;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::format::{load_toml_document, write_or_remove_toml_document};
use super::providers::*;
use super::workspace::embedded_launch_root;
use super::{
    McpClient, McpClientScope, ORBIT_MCP_SERVER_ID, client_config_paths, vscode_home_user_dir,
};

/// Resolved file targets for a single client and scope.
///
/// `mcp_path` is the active registry, `legacy_mcp_path` is a migration source,
/// and `settings_path` is Claude's optional permissions file. Scope determines
/// whether they live in HOME or in the repo.
pub(super) struct ConfigTarget {
    pub(super) mcp_path: PathBuf,
    pub(super) legacy_mcp_path: Option<PathBuf>,
    pub(super) settings_path: Option<PathBuf>,
    pub(super) scope: McpClientScope,
}

impl ConfigTarget {
    /// `repo_root` is `None` only for a run that never resolved a checkout
    /// (federated home scope); workspace scope cannot be targeted without one.
    fn resolve(
        scope: McpClientScope,
        client: McpClient,
        repo_root: Option<&Path>,
        home_dir: Option<&Path>,
        env: &EnvSnapshot,
    ) -> Result<Self, OrbitError> {
        let repo_root = match (scope, repo_root) {
            (_, Some(repo_root)) => repo_root,
            // Home-scope paths are derived from `home_dir` alone.
            (McpClientScope::Home, None) => Path::new(""),
            (McpClientScope::Workspace, None) => {
                return Err(OrbitError::InvalidInput(
                    "workspace-scope MCP config needs a resolved checkout".to_string(),
                ));
            }
        };
        let paths = client_config_paths(scope, client, repo_root, home_dir, env)?;
        Ok(Self {
            mcp_path: paths.mcp_path,
            legacy_mcp_path: paths.legacy_mcp_path,
            settings_path: paths.settings_path,
            scope,
        })
    }
}

/// What an `orbit mcp init`/`remove` run does to each selected client.
#[derive(Debug, Clone, Copy)]
pub enum McpAction<'a> {
    /// [`ServerLaunch`] is the argv identity written into the generated server
    /// entry: its authority flag and its workspace binding. Carrying it on the
    /// variant (rather than as separate `run_action` parameters) makes every
    /// call site state both explicitly instead of inheriting a default.
    Init(ServerLaunch<'a>),
    Remove,
    RemoveFederated,
}

impl McpAction<'_> {
    /// The verb a report names the action by.
    pub fn label(self) -> &'static str {
        match self {
            Self::Init(_) => "init",
            Self::Remove | Self::RemoveFederated => "remove",
        }
    }
}

/// Which clients a run targets.
pub enum ProviderSelection {
    /// Every client `auto_detected_clients` finds.
    Auto,
    Explicit(Vec<McpClient>),
}

/// Target paths and scope for an `orbit mcp init`/`remove` action.
pub struct McpActionContext<'a> {
    pub repo_root: Option<&'a Path>,
    pub orbit_root: &'a Path,
    pub home_dir: Option<&'a Path>,
    pub scope: McpClientScope,
    pub global_orbit_dir: Option<&'a Path>,
}

fn server_id_for_action(action: McpAction<'_>) -> &'static str {
    match action {
        McpAction::Init(ServerLaunch::Federated { .. }) | McpAction::RemoveFederated => {
            ORBIT_FEDERATED_MCP_SERVER_ID
        }
        McpAction::Init(ServerLaunch::Local { .. }) | McpAction::Remove => ORBIT_MCP_SERVER_ID,
    }
}

fn shared_grok_target(target: &ConfigTarget) -> ConfigTarget {
    ConfigTarget {
        mcp_path: target.mcp_path.clone(),
        legacy_mcp_path: None,
        settings_path: None,
        scope: target.scope,
    }
}

/// Remove only the exact Grok TOML shape emitted by older Orbit versions.
/// A user's own server with the same name but a different launch or extra
/// settings is left alone, since Orbit has no ownership marker in old files.
fn cleanup_legacy_grok_path(
    target: &ConfigTarget,
    server_id: &str,
    env: &EnvSnapshot,
) -> Result<(), OrbitError> {
    let Some(path) = target.legacy_mcp_path.as_ref().filter(|path| path.exists()) else {
        return Ok(());
    };
    let mut doc = load_toml_document(path)?;
    if doc.to_string().trim().is_empty() {
        return Ok(());
    }
    if doc
        .get("mcp_servers")
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|servers| servers.get(server_id))
        .is_none()
    {
        return Ok(());
    }
    let parsed: toml::Value = toml::from_str(&doc.to_string()).map_err(|err| {
        OrbitError::InvalidInput(format!("invalid TOML '{}': {err}", path.display()))
    })?;
    let owned = parsed
        .get("mcp_servers")
        .and_then(|servers| servers.get(server_id))
        .is_some_and(|entry| is_legacy_orbit_grok_entry(entry, server_id));
    if !owned {
        return Ok(());
    }
    if let Some(servers) = doc
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        servers.remove(server_id);
        if servers.is_empty() {
            doc.remove("mcp_servers");
        }
    }
    write_or_remove_toml_document(path, &doc, env)?;
    if !path.exists()
        && let Some(parent) = path.parent()
        && parent
            .read_dir()
            .map_err(|error| {
                OrbitError::Io(format!("failed to read '{}': {error}", parent.display()))
            })?
            .next()
            .is_none()
    {
        fs::remove_dir(parent).map_err(|error| {
            OrbitError::Io(format!("failed to remove '{}': {error}", parent.display()))
        })?;
    }
    Ok(())
}

fn is_legacy_orbit_grok_entry(entry: &toml::Value, server_id: &str) -> bool {
    let Some(table) = entry.as_table() else {
        return false;
    };
    if table.len() != 3
        || table.get("command").and_then(toml::Value::as_str) != Some("orbit")
        || table.get("enabled").and_then(toml::Value::as_bool) != Some(true)
    {
        return false;
    }
    let Some(args) = table.get("args").and_then(toml::Value::as_array) else {
        return false;
    };
    let args = args
        .iter()
        .map(toml::Value::as_str)
        .collect::<Option<Vec<_>>>();
    let Some(args) = args else {
        return false;
    };
    match (server_id, args.as_slice()) {
        (ORBIT_MCP_SERVER_ID, ["mcp", "serve"])
        | (ORBIT_MCP_SERVER_ID, ["mcp", "serve", "--operator"])
        | (ORBIT_FEDERATED_MCP_SERVER_ID, ["mcp", "serve", "--mode", "federated"])
        | (ORBIT_FEDERATED_MCP_SERVER_ID, ["mcp", "serve", "--mode", "federated", "--operator"]) => {
            true
        }
        (ORBIT_MCP_SERVER_ID, ["mcp", "serve", "--workspace", workspace])
        | (ORBIT_MCP_SERVER_ID, ["mcp", "serve", "--operator", "--workspace", workspace]) => {
            !workspace.is_empty()
        }
        _ => false,
    }
}

/// Carry the old Grok launch into the shared JSON registry before cleanup.
/// Only the exact legacy shape is migrated, just as it is for removal.
fn legacy_grok_entry(
    target: &ConfigTarget,
    server_id: &str,
) -> Result<Option<serde_json::Value>, OrbitError> {
    let Some(path) = target.legacy_mcp_path.as_ref().filter(|path| path.exists()) else {
        return Ok(None);
    };
    let doc = load_toml_document(path)?;
    let parsed: toml::Value = toml::from_str(&doc.to_string()).map_err(|err| {
        OrbitError::InvalidInput(format!("invalid TOML '{}': {err}", path.display()))
    })?;
    parsed
        .get("mcp_servers")
        .and_then(|servers| servers.get(server_id))
        .filter(|entry| is_legacy_orbit_grok_entry(entry, server_id))
        .map(|entry| {
            serde_json::to_value(entry)
                .map_err(|err| OrbitError::Execution(format!("serialize legacy Grok entry: {err}")))
        })
        .transpose()
}

/// Apply `action` to every selected client's config and return the clients
/// it touched.
pub fn run_action(
    action: McpAction<'_>,
    selection: ProviderSelection,
    context: &McpActionContext<'_>,
    env: &EnvSnapshot,
) -> Result<Vec<McpClient>, OrbitError> {
    let clients = match selection {
        ProviderSelection::Explicit(clients) => clients,
        ProviderSelection::Auto => auto_detected_clients(context.repo_root, context.home_dir),
    };
    // Local launches carry a non-default catalog. Federated launches ignore
    // it inside `ServerLaunch::with_orbit_root`.
    let embedded = embedded_launch_root(context.orbit_root, context.global_orbit_dir);
    for &client in &clients {
        let target = ConfigTarget::resolve(
            context.scope,
            client,
            context.repo_root,
            context.home_dir,
            env,
        )?;
        match action {
            McpAction::Init(launch) => {
                let launch = launch.with_orbit_root(embedded.as_deref());
                match client {
                    McpClient::Claude => apply_claude_init(&target, launch, env)?,
                    McpClient::Codex => apply_toml_init(&target, launch, true, env)?,
                    McpClient::Gemini
                    | McpClient::Antigravity
                    | McpClient::Cursor
                    | McpClient::Windsurf => {
                        apply_simple_json_init(&target, "mcpServers", launch, env)?
                    }
                    McpClient::Grok => {
                        if target.legacy_mcp_path.is_some() {
                            // Claude's handler provides the ~/.claude.json lock.
                            // Reconcile even when Claude was selected: Grok's old
                            // operator entry may still need migrating. Equal writes
                            // are no-ops at the file boundary.
                            let inherited =
                                legacy_grok_entry(&target, server_id_for_action(action))?;
                            apply_claude_init_with_legacy(
                                &shared_grok_target(&target),
                                launch,
                                inherited.as_ref(),
                                env,
                            )?;
                            cleanup_legacy_grok_path(&target, server_id_for_action(action), env)?;
                        } else {
                            apply_toml_init(&target, launch, false, env)?;
                        }
                    }
                    McpClient::Vscode => apply_simple_json_init(&target, "servers", launch, env)?,
                }
            }
            McpAction::Remove | McpAction::RemoveFederated => {
                let server_id = server_id_for_action(action);
                match client {
                    McpClient::Claude => apply_claude_remove(&target, server_id, env)?,
                    McpClient::Codex => apply_toml_remove(&target, server_id, env)?,
                    McpClient::Gemini
                    | McpClient::Antigravity
                    | McpClient::Cursor
                    | McpClient::Windsurf => {
                        apply_simple_json_remove(&target, "mcpServers", server_id, env)?
                    }
                    McpClient::Grok => {
                        if target.legacy_mcp_path.is_some() {
                            apply_claude_remove(&shared_grok_target(&target), server_id, env)?;
                            cleanup_legacy_grok_path(&target, server_id, env)?;
                        } else {
                            apply_toml_remove(&target, server_id, env)?;
                        }
                    }
                    McpClient::Vscode => {
                        apply_simple_json_remove(&target, "servers", server_id, env)?
                    }
                }
            }
        }
    }
    Ok(clients)
}

/// The clients whose own config files show they are installed for this
/// checkout or home directory, in [`McpClient::ALL`] order.
fn auto_detected_clients(repo_root: Option<&Path>, home_dir: Option<&Path>) -> Vec<McpClient> {
    let mut clients = Vec::new();
    let claude_repo = repo_root.is_some_and(|root| root.join(".claude").is_dir());
    // A bare `~/.claude` directory is not evidence that Claude Code is
    // installed: `orbit init` creates `~/.claude/skills/` for its own skill
    // links (orbit-core's workspace init), so a directory test would detect
    // Claude on every host Orbit has ever touched. Require a config file
    // Claude Code itself writes, the way every other home probe below does.
    let claude_home = home_dir
        .map(|home| {
            home.join(".claude.json").is_file()
                || home.join(".claude").join("settings.json").is_file()
        })
        .unwrap_or(false);
    if claude_repo || claude_home {
        clients.push(McpClient::Claude);
    }
    if home_dir
        .map(|home| home.join(".codex").join("config.toml").is_file())
        .unwrap_or(false)
    {
        clients.push(McpClient::Codex);
    }
    let gemini_repo = repo_root.is_some_and(|root| root.join(".gemini").is_dir());
    let gemini_home = home_dir
        .map(|home| home.join(".gemini").join("settings.json").is_file())
        .unwrap_or(false);
    if gemini_repo || gemini_home {
        clients.push(McpClient::Gemini);
    }
    let antigravity_repo =
        repo_root.is_some_and(|root| root.join(".agents").join("mcp_config.json").is_file());
    let antigravity_home = home_dir
        .map(|home| {
            home.join(".gemini")
                .join("config")
                .join("mcp_config.json")
                .is_file()
                || home.join(".gemini").join("antigravity-cli").is_dir()
        })
        .unwrap_or(false);
    if antigravity_repo || antigravity_home {
        clients.push(McpClient::Antigravity);
    }
    let grok_repo = repo_root.is_some_and(|root| root.join(".grok").is_dir());
    let grok_home = home_dir
        .map(|home| home.join(".grok").join("config.toml").is_file())
        .unwrap_or(false);
    if grok_repo || grok_home {
        clients.push(McpClient::Grok);
    }
    let cursor_repo = repo_root.is_some_and(|root| root.join(".cursor").is_dir());
    let cursor_home = home_dir
        .map(|home| home.join(".cursor").join("mcp.json").is_file())
        .unwrap_or(false);
    if cursor_repo || cursor_home {
        clients.push(McpClient::Cursor);
    }
    let vscode_repo = repo_root.is_some_and(|root| root.join(".vscode").is_dir());
    let vscode_home = home_dir
        .map(|home| vscode_home_user_dir(home).join("mcp.json").is_file())
        .unwrap_or(false);
    if vscode_repo || vscode_home {
        clients.push(McpClient::Vscode);
    }
    let windsurf_home = home_dir
        .map(|home| {
            home.join(".codeium")
                .join("windsurf")
                .join("mcp_config.json")
                .is_file()
        })
        .unwrap_or(false);
    if windsurf_home {
        clients.push(McpClient::Windsurf);
    }
    clients
}

/// Register an operator server bound to `workspace_id` in every auto-detected
/// client's workspace-scope config, for `orbit workspace init --mcp`.
///
/// Returns the configured client labels and the checkout files the run wrote.
pub fn init_auto_for_workspace(
    repo_root: &Path,
    orbit_root: &Path,
    workspace_id: &str,
    global_orbit_dir: Option<&Path>,
    env: &EnvSnapshot,
) -> Result<(Vec<String>, Vec<PathBuf>), OrbitError> {
    // `orbit workspace init` is a per-workspace setup, so its auto-MCP path
    // writes repo-local files. `orbit mcp init` defaults to workspace scope
    // as well; pass `--scope home` for a user-level registration.
    //
    // This is the operator-facing orchestrator connection (ORB-10960): the
    // explicit `--mcp` request from `orbit workspace init` is treated as
    // deliberate operator setup, so the registered server is authorized for
    // governed operations such as `orbit.workflow` ship and `orbit.command.exec`.
    //
    // The workspace being registered is known here, so the generated server is
    // bound to it directly rather than re-derived from the checkout.
    let home_dir = home_dir(env).ok();
    let clients = auto_detected_clients(Some(repo_root), home_dir.as_deref());
    let mut files = BTreeSet::new();
    let mut legacy_before = Vec::new();
    for &client in &clients {
        let target = ConfigTarget::resolve(
            McpClientScope::Workspace,
            client,
            Some(repo_root),
            home_dir.as_deref(),
            env,
        )?;
        files.insert(target.mcp_path);
        if let Some(settings_path) = target.settings_path {
            files.insert(settings_path);
        }
        if let Some(legacy_path) = target.legacy_mcp_path.filter(|path| path.exists()) {
            let before = fs::read(&legacy_path).map_err(|error| {
                OrbitError::Io(format!(
                    "failed to read '{}': {error}",
                    legacy_path.display()
                ))
            })?;
            legacy_before.push((legacy_path, before));
        }
    }
    let configured = run_action(
        McpAction::Init(ServerLaunch::local(true, Some(workspace_id))),
        ProviderSelection::Explicit(clients),
        &McpActionContext {
            repo_root: Some(repo_root),
            orbit_root,
            home_dir: home_dir.as_deref(),
            scope: McpClientScope::Workspace,
            global_orbit_dir,
        },
        env,
    )?;
    // Legacy paths are reported only when reconciliation actually changed a
    // surviving file. A deleted Orbit-only file is no longer a checkout file.
    for (path, before) in legacy_before {
        if path.exists() {
            let after = fs::read(&path).map_err(|error| {
                OrbitError::Io(format!("failed to read '{}': {error}", path.display()))
            })?;
            if after != before {
                files.insert(path);
            }
        }
    }
    Ok((
        configured
            .into_iter()
            .map(|client| client.label().to_string())
            .collect(),
        files.into_iter().collect(),
    ))
}
