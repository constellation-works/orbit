//! Runs `git status --porcelain=v1 -z` under the engine's Git environment and
//! time budget. [`orbit_common::fs::git::parse_status_porcelain_z`] reads it.

use orbit_common::OrbitError;
use std::path::Path;

use super::git_output_bytes;
use crate::context::VcsEnvironment;

/// Raw `git status --porcelain=v1 -z --untracked-files=all` output, for
/// [`orbit_common::fs::git::parse_status_porcelain_z`].
pub(crate) fn git_status_porcelain_z(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
) -> Result<Vec<u8>, OrbitError> {
    git_output_bytes(
        process_env,
        workspace,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
}
