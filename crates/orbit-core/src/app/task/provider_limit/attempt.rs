//! Per-account timestamps of direct provider refresh attempts shared by the sweep and usage view.

use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Host-local state file recording the last direct usage read attempt per
/// provider account.
const USAGE_READ_STATE_FILE: &str = "provider-usage-reads.json";

fn usage_read_state_path(global_root: &Path) -> PathBuf {
    global_root.join("state").join(USAGE_READ_STATE_FILE)
}

pub(crate) fn load_last_reads(global_root: &Path) -> BTreeMap<String, DateTime<Utc>> {
    let path = &usage_read_state_path(global_root);
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.sweep",
                path = %path.display(),
                error = %error,
                "could not read sweep provider usage timestamp state"
            );
            return BTreeMap::new();
        }
    };
    serde_json::from_str(&raw).unwrap_or_else(|error| {
        tracing::warn!(
            target: "orbit.core.sweep",
            path = %path.display(),
            error = %error,
            "could not parse sweep provider usage timestamp state"
        );
        BTreeMap::new()
    })
}

pub(crate) fn save_last_reads(global_root: &Path, last_reads: &BTreeMap<String, DateTime<Utc>>) {
    let path = &usage_read_state_path(global_root);
    let Ok(payload) = serde_json::to_string(last_reads) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(error) = orbit_common::fs::io::create_private_dir_all(parent)
    {
        tracing::warn!(
            target: "orbit.core.sweep",
            path = %path.display(),
            error = %error,
            "could not create sweep provider usage state directory"
        );
        return;
    }
    if let Err(error) = orbit_common::fs::io::atomic_write_private_text(path, &payload) {
        tracing::warn!(
            target: "orbit.core.sweep",
            path = %path.display(),
            error = %error,
            "could not persist sweep provider usage timestamp state"
        );
    }
}
