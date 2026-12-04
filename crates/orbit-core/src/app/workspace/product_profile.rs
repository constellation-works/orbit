//! Application-owned bootstrap identity. This is not a workspace setting.
//!
//! A directory marker protects supported composition/bootstrap paths; it is
//! not an authorization boundary against raw filesystem/store access.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use orbit_common::OrbitError;

// Shared with the plugin sandbox, which grants a confined `orbit tool run`
// read on each marker this check visits.
use orbit_tools::plugin::ORBIT_PRODUCT_MARKER as PRODUCT_MARKER;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

const PRODUCT_IDENTITY: &str = "orbit:v1\n";

struct StagingCleanup<'a>(&'a Path);

impl Drop for StagingCleanup<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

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
/// marker. The public name appears only with the complete identity, and a
/// failed publication removes its staging file instead of leaving an empty
/// or partial marker. Composition-only opens validate without claiming;
/// bootstrap initialization records ownership when the root is writable.
pub(crate) fn claim_root(root: &Path) -> Result<(), OrbitError> {
    validate_root(root)?;
    orbit_common::fs::io::create_private_dir_all(root).map_err(OrbitError::from)?;
    // A peer may have published a complete marker while this root was
    // being created. Accept that identity; do not stage a replacement.
    if validate_marker(root)? {
        return Ok(());
    }
    let marker = root.join(PRODUCT_MARKER);
    match publish_complete_marker(&marker, PRODUCT_IDENTITY) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => validate_root(root),
        Err(error) => Err(error.into()),
    }
}

/// Install `identity` at `marker` without ever exposing a short write.
///
/// Bytes land in a sibling staging file and are fsynced before `hard_link`
/// adds the public directory entry. `hard_link` fails when that name is
/// already occupied — a regular file, a partial file, a directory, or a
/// symlink — so this does not replace a marker it did not publish. On every
/// exit the staging name is removed; the linked inode remains.
fn publish_complete_marker(marker: &Path, identity: &str) -> io::Result<()> {
    let staging = staging_path(marker)?;
    let _cleanup = StagingCleanup(&staging);
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::other(format!(
                        "product marker staging name collided at {}",
                        staging.display()
                    ))
                } else {
                    error
                }
            })?;
        file.write_all(identity.as_bytes())?;
        orbit_common::fs::io::sync_file(&file)?;
    }
    fs::hard_link(&staging, marker)?;
    let parent = marker.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "product marker has no parent directory: {}",
                marker.display()
            ),
        )
    })?;
    let parent_dir = File::open(parent)?;
    orbit_common::fs::io::sync_parent_dir(&parent_dir)?;
    Ok(())
}

fn staging_path(marker: &Path) -> io::Result<PathBuf> {
    let file_name = marker.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("product marker path has no file name: {}", marker.display()),
        )
    })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut staging_name = std::ffi::OsString::from(".");
    staging_name.push(file_name);
    staging_name.push(format!(".{nanos}.{counter}.tmp"));
    Ok(marker.with_file_name(staging_name))
}
