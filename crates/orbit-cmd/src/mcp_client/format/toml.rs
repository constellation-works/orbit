//! Comment-preserving edits to provider TOML configs (`~/.codex/config.toml`,
//! `~/.grok/config.toml`). These are the user's own files, so only Orbit's
//! server entry changes; comments, key order, and formatting survive.

use orbit_common::EnvSnapshot;
use orbit_common::OrbitError;
use std::fs;
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table, TableLike};

use super::audit::orbit_server_args;
use super::target::resolve_config_target;
use super::write_or_remove_config;

pub(in crate::mcp_client) fn load_toml_document(path: &Path) -> Result<DocumentMut, OrbitError> {
    if !path.exists() {
        return Ok(DocumentMut::new());
    }
    let raw = fs::read_to_string(path)
        .map_err(|err| OrbitError::Io(format!("failed to read '{}': {err}", path.display())))?;
    raw.parse::<DocumentMut>().map_err(|err| {
        OrbitError::InvalidInput(format!("invalid TOML '{}': {err}", path.display()))
    })
}

/// Write `doc` atomically, so a failed write leaves the previous config
/// intact. A config symlinked from a dotfiles repository stays a symlink: the
/// file it resolves to is the one replaced.
#[track_caller]
pub(in crate::mcp_client) fn write_toml_document(
    path: &Path,
    doc: &DocumentMut,
    env: &EnvSnapshot,
) -> Result<(), OrbitError> {
    write_toml(path, doc, false, env)
}

/// Delete an empty config, retaining symlinks and emptying their targets.
#[track_caller]
pub(in crate::mcp_client) fn write_or_remove_toml_document(
    path: &Path,
    doc: &DocumentMut,
    env: &EnvSnapshot,
) -> Result<(), OrbitError> {
    write_toml(path, doc, doc.to_string().trim().is_empty(), env)
}

#[track_caller]
fn write_toml(
    path: &Path,
    doc: &DocumentMut,
    remove: bool,
    env: &EnvSnapshot,
) -> Result<(), OrbitError> {
    write_or_remove_config(
        path,
        remove,
        env,
        || {
            let target = resolve_config_target(path)?;
            Ok((target, doc.to_string()))
        },
        |rendered| {
            let parsed: toml::Value = toml::from_str(rendered).map_err(|err| {
                OrbitError::InvalidInput(format!("invalid TOML '{}': {err}", path.display()))
            })?;
            let root = serde_json::to_value(parsed).map_err(|err| {
                OrbitError::Execution(format!("serialize TOML '{}': {err}", path.display()))
            })?;
            Ok(orbit_server_args(&root))
        },
    )
}

/// The table at top-level `key`, created (as an implicit `[key.*]` parent)
/// when absent. An inline table is accepted as-is.
pub(in crate::mcp_client) fn ensure_toml_table<'a>(
    doc: &'a mut DocumentMut,
    key: &str,
) -> Result<&'a mut dyn TableLike, OrbitError> {
    let item = doc.entry(key).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    item.as_table_like_mut()
        .ok_or_else(|| OrbitError::InvalidInput(format!("expected '{key}' to be a TOML table")))
}
