//! The report an `orbit mcp init`/`remove` run prints.

use orbit_cmd::mcp_client::{
    McpAction, McpClient, McpClientScope, client_config_paths, require_home_dir,
};
use orbit_common::EnvSnapshot;
use orbit_common::OrbitError;
use std::path::Path;

use crate::command::{CommandOutput, Payload};

/// Print which providers were touched and, crucially, where — resolution now
/// goes through the workspace registry (ORB-12121) rather than always
/// matching cwd, so the write can land in a linked worktree's primary
/// checkout or in a `--root`-selected checkout the operator isn't standing
/// in. Naming the path (and, when known, the bound `ws_*` id) turns that
/// into an audit line instead of a silent no-op.
///
/// Workspace scope writes land under `repo_root`, so naming it is accurate.
/// Home scope (ORB-12139) writes under `home_dir` instead — each provider's
/// resolved config path is named there so the line still points at the file
/// the run actually touched, not the unrelated checkout.
pub(super) fn action_payload(
    action: McpAction<'_>,
    providers: &[McpClient],
    repo_root: Option<&Path>,
    home_dir: Option<&Path>,
    scope: McpClientScope,
    workspace_id: Option<&str>,
    env: &EnvSnapshot,
) -> Result<CommandOutput, OrbitError> {
    let text = format_action_summary(
        action,
        providers,
        repo_root,
        home_dir,
        scope,
        workspace_id,
        env,
    )?;
    let scope_label = match scope {
        McpClientScope::Workspace => "workspace",
        McpClientScope::Home => "home",
    };
    let doc = serde_json::json!({
        "action": action.label(),
        "scope": scope_label,
        "workspace_id": workspace_id,
        "repo_root": repo_root.map(|root| root.display().to_string()),
        "providers": providers.iter().map(|provider| provider.label()).collect::<Vec<_>>(),
    });
    Ok(Payload::detail(doc, text).into())
}

fn format_action_summary(
    action: McpAction<'_>,
    providers: &[McpClient],
    repo_root: Option<&Path>,
    home_dir: Option<&Path>,
    scope: McpClientScope,
    workspace_id: Option<&str>,
    env: &EnvSnapshot,
) -> Result<String, OrbitError> {
    if providers.is_empty() {
        return Ok(format!("mcp {}: no providers selected", action.label()));
    }

    match scope {
        McpClientScope::Workspace => {
            let repo_root = repo_root.ok_or_else(|| {
                OrbitError::InvalidInput(
                    "workspace-scope MCP config needs a resolved checkout".to_string(),
                )
            })?;
            let labels = providers
                .iter()
                .map(|provider| provider.label())
                .collect::<Vec<_>>()
                .join(", ");
            Ok(match workspace_id {
                Some(id) => format!(
                    "mcp {}: {} -> {} ({})",
                    action.label(),
                    labels,
                    repo_root.display(),
                    id
                ),
                None => format!(
                    "mcp {}: {} -> {}",
                    action.label(),
                    labels,
                    repo_root.display()
                ),
            })
        }
        McpClientScope::Home => {
            // `run_action` already succeeded with this scope, which requires
            // `require_home_dir` to have resolved a home directory; resolving
            // it again here for display should not hit the missing-HOME case,
            // but the error is still propagated rather than assumed away.
            let home = require_home_dir(home_dir)?;
            // Home-scope paths are derived from `home_dir` alone.
            let repo_root = repo_root.unwrap_or(Path::new(""));
            let mut targets = Vec::with_capacity(providers.len());
            for &provider in providers {
                let paths = client_config_paths(scope, provider, repo_root, Some(home), env)?;
                targets.push(format!(
                    "{} -> {}",
                    provider.label(),
                    paths.mcp_path.display()
                ));
            }
            let targets = targets.join(", ");
            Ok(match workspace_id {
                Some(id) => format!("mcp {}: {} (bound to {})", action.label(), targets, id),
                None => format!("mcp {}: {}", action.label(), targets),
            })
        }
    }
}
