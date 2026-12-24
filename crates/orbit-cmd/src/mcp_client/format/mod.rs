mod audit;
mod json;
mod target;
mod toml;

use orbit_common::EnvSnapshot;
use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_text;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) use self::json::*;
pub(super) use self::toml::*;

#[track_caller]
fn write_or_remove_config(
    path: &Path,
    remove_if_empty: bool,
    env: &EnvSnapshot,
    prepare: impl FnOnce() -> Result<(PathBuf, String), OrbitError>,
    audit_args: impl FnOnce(&str) -> Result<serde_json::Value, OrbitError>,
) -> Result<(), OrbitError> {
    if remove_if_empty {
        if !path.exists() {
            return Ok(());
        }
        if !target::is_config_symlink(path) {
            fs::remove_file(path).map_err(|err| {
                OrbitError::Io(format!("failed to remove '{}': {err}", path.display()))
            })?;
            audit::record_config_write(path, path, "remove", serde_json::json!({}), env);
            return Ok(());
        }
    }
    let (target, rendered) = prepare()?;
    if fs::read_to_string(&target).is_ok_and(|current| current == rendered) {
        return Ok(());
    }
    let args = audit_args(&rendered)?;
    atomic_write_text(&target, &rendered).map_err(|err| {
        OrbitError::Io(format!(
            "failed to atomically write '{}': {err}",
            path.display()
        ))
    })?;
    audit::record_config_write(path, &target, "write", args, env);
    Ok(())
}
