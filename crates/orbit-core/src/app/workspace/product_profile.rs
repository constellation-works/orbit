//! Application-owned bootstrap identity. This is not a workspace setting.
//!
//! A directory marker protects supported composition/bootstrap paths; it is
//! not an authorization boundary against raw filesystem/store access.

use orbit_common::OrbitError;
use std::fs;
use std::io;
use std::path::Path;
// Shared with the plugin sandbox, which grants a confined `orbit tool run`
// read on each marker this check visits.
use orbit_tools::plugin::ORBIT_PRODUCT_MARKER as PRODUCT_MARKER;

const PRODUCT_IDENTITY: &str = "orbit:v1\n";

/// Read every supplied root before any caller starts generation admission,
/// layout upgrades, forced deletion, config seeding, or reconciliation.
pub(crate) fn validate_roots(roots: &[&Path]) -> Result<(), OrbitError> {
    for root in roots {
        validate_root(root)?;
    }
    Ok(())
}

fn validate_root(root: &Path) -> Result<(), OrbitError> {
    // Check physical ancestry as well as the selected directory: a fresh
    // child of another product root is not an independent storage root.
    for ancestor in root.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(physical) => {
                for parent in physical.ancestors() {
                    validate_marker(parent)?;
                }
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }

    validate_marker(root)?;
    Ok(())
}

fn validate_marker(root: &Path) -> Result<bool, OrbitError> {
    let marker = root.join(PRODUCT_MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(OrbitError::InvalidInput(format!(
                    "product marker must be a regular file: {}",
                    marker.display()
                )));
            }
            let identity = fs::read_to_string(&marker).map_err(OrbitError::from)?;
            if identity != PRODUCT_IDENTITY {
                return Err(OrbitError::InvalidInput(format!(
                    "product ownership mismatch at {}: expected {}",
                    root.display(),
                    PRODUCT_IDENTITY.trim()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    Ok(true)
}

/// Claim an explicitly initialized root, without replacing an existing
/// marker. `write_new_private_text` publishes the marker name only with the
/// complete identity and removes its staging file on every failure, so a
/// partial marker is never visible here. Composition-only opens validate
/// without claiming; bootstrap initialization records ownership when the root
/// is writable.
pub(crate) fn claim_root(root: &Path) -> Result<(), OrbitError> {
    validate_root(root)?;
    orbit_common::fs::io::create_private_dir_all(root).map_err(OrbitError::from)?;
    // A peer may have published a complete marker while this root was
    // being created. Accept that identity; do not stage a replacement.
    if validate_marker(root)? {
        return Ok(());
    }
    let marker = root.join(PRODUCT_MARKER);
    match orbit_common::fs::io::write_new_private_text(&marker, PRODUCT_IDENTITY) {
        Ok(()) => Ok(()),
        // A taken name is accepted only when it holds a valid marker. A
        // staging-name collision also reports AlreadyExists, with no marker
        // there, and that failure must stand.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if validate_marker(root)? {
                Ok(())
            } else {
                Err(error.into())
            }
        }
        Err(error) => Err(error.into()),
    }
}
