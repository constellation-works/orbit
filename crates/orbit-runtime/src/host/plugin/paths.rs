//! Where plugins live on this host, and the workspace's pin file.

use orbit_common::OrbitError;
use orbit_types::plugin::PluginPinFile;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Where a plugin lives on this host: `<global>/plugins/<ns>/<version>`.
pub fn plugin_install_root(global_root: &Path) -> PathBuf {
    global_root.join("plugins")
}

/// The one directory this host installs every version of `name` into.
///
/// Trusted layout: it is derived from the namespace and the global root, never
/// from the `plugins` row, so a lifecycle verb can clean up after a row whose
/// recorded `install_path` it refuses to touch [ORB-12800].
pub fn plugin_namespace_dir(global_root: &Path, name: &str) -> PathBuf {
    plugin_install_root(global_root).join(name)
}

pub fn plugin_install_path(global_root: &Path, name: &str, version: &str) -> PathBuf {
    plugin_namespace_dir(global_root, name).join(version)
}

/// The tree holding every plugin's state directory.
pub fn plugin_state_root(global_root: &Path) -> PathBuf {
    global_root.join("state").join("plugins")
}

/// Per-plugin state directory handed to the backend as `ORBIT_PLUGIN_STATE`.
pub fn plugin_state_dir(global_root: &Path, name: &str) -> PathBuf {
    plugin_state_root(global_root).join(name)
}

/// The host-owned secret store (`runtime::plugin::secrets`). No plugin child
/// can read it: it is on the plugin sandbox's unreadable list.
pub fn plugin_secret_store_dir(global_root: &Path) -> PathBuf {
    global_root.join(orbit_tools::plugin::PLUGIN_SECRET_STORE_DIR)
}

/// Core's decision-channel store, which mirrors every channel's token key.
/// No plugin child can read it, and an agent sandbox masks it.
pub fn decision_channel_store_dir(global_root: &Path) -> PathBuf {
    global_root.join(orbit_tools::plugin::DECISION_CHANNEL_STORE_DIR)
}

/// The workspace's pin file, when it has one.
///
/// `Ok(None)` means the pin file or its root does not exist. Every other
/// failure (an unreadable or non-regular file, a symlinked leaf, a bad root)
/// is an error naming the path: an unknown pin set is never an empty one.
pub fn read_pin_file(orbit_dir: &Path) -> Result<Option<PluginPinFile>, OrbitError> {
    let Some(path) = validated_pin_file_path(orbit_dir)? else {
        return Ok(None);
    };
    let unreadable = |what: &str, error: &dyn std::fmt::Display| {
        OrbitError::Io(format!(
            "cannot {what} plugin pin file {}: {error}",
            path.display()
        ))
    };
    let mut file = match orbit_common::fs::io::open_read_only_no_follow(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable("open", &error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| unreadable("inspect", &error))?;
    if !metadata.is_file() {
        return Err(unreadable("read", &"not a regular file"));
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|error| unreadable("read", &error))?;
    let pins: PluginPinFile = serde_yaml::from_str(&raw).map_err(|error| {
        OrbitError::InvalidInput(format!("invalid {}: {error}", path.display()))
    })?;
    pins.validate()
        .map_err(|error| OrbitError::InvalidInput(format!("{}: {error}", path.display())))?;
    Ok(Some(pins))
}

/// Resolve the runtime-selected `.orbit` directory before appending the fixed
/// pin filename. The leaf is opened with no-follow semantics by the caller.
/// `None` means the root does not exist.
fn validated_pin_file_path(orbit_dir: &Path) -> Result<Option<PathBuf>, OrbitError> {
    let requested_pin_path = orbit_dir.join(orbit_types::plugin::PIN_FILE_NAME);
    let Some(root) =
        crate::base::config::validated_existing_config_root(orbit_dir).map_err(|error| {
            OrbitError::Io(format!(
                "cannot resolve plugin pin file {}: {error}",
                requested_pin_path.display()
            ))
        })?
    else {
        return Ok(None);
    };
    let pin_path = root.join(orbit_types::plugin::PIN_FILE_NAME);
    match std::fs::metadata(&root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(OrbitError::Io(format!(
                "plugin pin file {} cannot be used because plugin pin root {} is not a directory",
                pin_path.display(),
                root.display(),
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "cannot inspect plugin pin file {} at plugin pin root {}: {error}",
                pin_path.display(),
                root.display(),
            )));
        }
    }
    Ok(Some(pin_path))
}
