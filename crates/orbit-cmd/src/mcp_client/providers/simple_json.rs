use orbit_common::Env;
use orbit_common::OrbitError;
use serde_json::Value as JsonValue;

use super::common::{
    ServerLaunch, mcp_server_json_value, preserve_json_operator, server_id, supply_json_root,
};
use crate::mcp_client::dispatch::ConfigTarget;
use crate::mcp_client::format::*;

pub(in crate::mcp_client) fn apply_simple_json_init(
    target: &ConfigTarget,
    top_level_key: &str,
    launch: ServerLaunch<'_>,
    env: &Env,
) -> Result<(), OrbitError> {
    let mut root = load_json_object(&target.mcp_path)?;
    let servers = ensure_json_object(&mut root, top_level_key)?;
    let preserved = servers
        .get(server_id(launch))
        .is_some_and(preserve_json_operator);
    if preserved {
        let changed = servers
            .get_mut(server_id(launch))
            .is_some_and(|entry| supply_json_root(entry, launch));
        if changed {
            return write_json_object(&target.mcp_path, &root, env);
        }
        return Ok(());
    }
    servers.insert(server_id(launch).to_string(), mcp_server_json_value(launch));
    write_json_object(&target.mcp_path, &root, env)
}

pub(in crate::mcp_client) fn apply_simple_json_remove(
    target: &ConfigTarget,
    top_level_key: &str,
    server_id: &str,
    env: &Env,
) -> Result<(), OrbitError> {
    let mut root = load_json_object(&target.mcp_path)?;
    if let Some(servers) = root
        .get_mut(top_level_key)
        .and_then(JsonValue::as_object_mut)
    {
        servers.remove(server_id);
        if servers.is_empty() {
            root.remove(top_level_key);
        }
    }
    write_or_remove_json_object(&target.mcp_path, &root, env)
}
