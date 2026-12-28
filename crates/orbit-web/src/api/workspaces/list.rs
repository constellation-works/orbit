//! `GET /api/workspaces` and the workspace ownership and path helpers the
//! aggregate endpoints share.

use axum::extract::State;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::security::release::sha256_hex;
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde_json::{Value, json};
use std::path::Path;

use crate::api::blocking;
use crate::state::{DashboardState, WsEntry};

/// `GET /api/workspaces` — list every workspace the dashboard can serve, with
/// the currently-selected default flagged.
///
/// Filesystem paths (`root`, `orbit_dir`) are home-abbreviated to `~` so the
/// frontend can render the selected workspace's location directly, without
/// needing to know the server's home directory (ORB-00037).
pub(in crate::api) async fn list_workspaces(State(state): State<DashboardState>) -> Response {
    match blocking("list workspaces", move || Ok(list_workspaces_json(&state))).await {
        Ok(values) => Json(Value::Array(values)).into_response(),
        Err(response) => *response,
    }
}

/// Whether this host owns the checkout for `entry`. A row with no recorded
/// role (single-host installs, older registrations) counts as owned. The role
/// is registry metadata, so an unavailable replica checkout is still a replica.
pub(crate) fn entry_is_owned(entry: &crate::state::WsEntry) -> bool {
    entry.checkout_role != Some(WorkspaceCheckoutRole::Replica)
}

/// Content identity of the exact registered destination, stable across server
/// restarts. Snapshot generation is checked separately within each request.
pub(in crate::api) fn binding_token(entry: &WsEntry) -> Option<String> {
    let binding = entry.binding.as_ref()?;
    let bytes = serde_json::to_vec(&json!({
        "workspace": binding.logical_workspace_id,
        "partition": binding.task_partition_id,
        "owner": binding.owner_machine_id,
        "role": binding.checkout_role,
        "repo_root": binding.repo_root,
        "orbit_dir": entry.orbit_dir,
        "ship_mode": binding.ship_mode,
        "base_branch": binding.base_branch,
    }))
    .ok()?;
    Some(sha256_hex(&bytes))
}

fn list_workspaces_json(state: &DashboardState) -> Vec<Value> {
    // Refresh and pin one snapshot so the listing and its `is_default` flags all
    // reflect the same generation (add/remove/rebind observed atomically).
    let pinned = state.pin();
    let default = pinned.default_workspace();
    let home = orbit_common::fs::path::home_dir(state.env()).ok();
    let entries = pinned.entries();
    entries
        .iter()
        .map(|entry| {
            let mut workspace = json!({
                "id": entry.id,
                "creation_binding": binding_token(entry),
                "name": entry.name,
                "root": abbreviate_home(&entry.repo_root, home.as_deref()),
                "orbit_dir": abbreviate_home(&entry.orbit_dir, home.as_deref()),
                "status": if entry.active { "active" } else { "invalid" },
                "is_default": default == Some(entry.id.as_str()),
                "checkout_role": entry.checkout_role.map(|role| role.as_str()),
                "owner_machine_id": entry.owner_machine_id,
            });
            if let Some(remote) = &entry.git_remote {
                workspace["git_remote"] = json!(remote);
            }
            workspace
        })
        .collect()
}

/// Render a filesystem path for display, collapsing the user's home directory
/// to `~` (e.g. `/home/dan/ws/orbit` → `~/ws/orbit`). Paths outside `home`, an
/// unset `home`, or an empty path (the single-mode synthetic entry) are rendered
/// verbatim. ORB-00037.
pub(in crate::api) fn abbreviate_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if path == home {
            return "~".to_string();
        }
        if let Ok(rest) = path.strip_prefix(home) {
            return format!("~/{}", rest.display());
        }
        if let Ok(resolved_home) = home.canonicalize() {
            if path == resolved_home {
                return "~".to_string();
            }
            if let Ok(rest) = path.strip_prefix(&resolved_home) {
                return format!("~/{}", rest.display());
            }
        }
    }
    path.display().to_string()
}
