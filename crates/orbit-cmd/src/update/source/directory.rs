use orbit_common::OrbitError;
use orbit_core::app::update::source::{asset_limit, read_bounded, too_large};
use std::path::{Path, PathBuf};

use super::{MAX_METADATA_BYTES, MIRROR_LATEST_FILE, ReleaseSource, unpack};

/// A local mirror laid out as `<root>/latest-version.txt` plus
/// `<root>/v<version>/<asset>`.
#[derive(Debug, Clone)]
pub struct DirectoryReleaseSource {
    root: PathBuf,
}

impl DirectoryReleaseSource {
    /// Read releases from the mirror rooted at `root`.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn read(path: &Path, what: &str, limit: u64) -> Result<Vec<u8>, OrbitError> {
        let file = std::fs::File::open(path).map_err(|error| {
            OrbitError::Execution(format!(
                "failed to read {what} from the release mirror at '{}': {error}",
                path.display()
            ))
        })?;
        if file
            .metadata()
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to inspect {what} in the release mirror at '{}': {error}",
                    path.display()
                ))
            })?
            .len()
            > limit
        {
            return Err(too_large(what, limit));
        }
        read_bounded(file, what, limit)
    }
}

impl ReleaseSource for DirectoryReleaseSource {
    fn unpack(&self, archive: &[u8], asset: &str) -> Result<Vec<u8>, OrbitError> {
        unpack::extract_release_executable(archive, asset)
    }

    fn describe(&self) -> String {
        format!("release mirror {}", self.root.display())
    }

    fn latest_version(&self) -> Result<String, OrbitError> {
        let path = self.root.join(MIRROR_LATEST_FILE);
        let body = Self::read(&path, MIRROR_LATEST_FILE, MAX_METADATA_BYTES)?;
        let version = String::from_utf8(body)
            .map_err(|error| {
                OrbitError::Execution(format!("{MIRROR_LATEST_FILE} is not UTF-8: {error}"))
            })?
            .trim()
            .trim_start_matches('v')
            .to_string();
        if version.is_empty() {
            return Err(OrbitError::Execution(format!(
                "{} is empty; the mirror publishes no latest version",
                path.display()
            )));
        }
        Ok(version)
    }

    fn fetch(&self, version: &str, asset: &str) -> Result<Vec<u8>, OrbitError> {
        // Both segments are Orbit-generated (a parsed version, a built asset
        // name), but joining unvalidated components onto a mirror root is
        // exactly the shape that escapes it, so reject separators outright.
        for segment in [version, asset] {
            if segment.contains('/') || segment.contains('\\') || segment.contains("..") {
                return Err(OrbitError::InvalidInput(format!(
                    "release mirror path segment '{segment}' must not contain a path separator"
                )));
            }
        }
        Self::read(
            &self.root.join(format!("v{version}")).join(asset),
            asset,
            asset_limit(asset),
        )
    }
}
