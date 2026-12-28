use orbit_common::OrbitError;
use orbit_types::task::TASK_ARTIFACTS_DIR_NAME;
use std::path::{Path, PathBuf};

use crate::driver::file::task_bundle::artifact_blob;

pub(crate) fn normalize_v2_artifact_path(raw: &str) -> Result<String, OrbitError> {
    Ok(orbit_types::task::canonical_artifact_path(raw)?)
}

pub(crate) fn resolve_v2_artifact_file_path(
    bundle_dir: &Path,
    blob: &str,
) -> Result<Option<PathBuf>, OrbitError> {
    artifact_blob::resolve_contained_artifact_blob(&bundle_dir.join(TASK_ARTIFACTS_DIR_NAME), blob)
        .map_err(Into::into)
}
