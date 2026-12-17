//! Git paths changed by the candidate.

use orbit_common::OrbitError;
use std::collections::BTreeSet;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::git_output_paths;

/// Exact paths changed by the candidate, including both sides of renames.
pub(super) fn candidate_changed_paths(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base: &str,
    head: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    git_output_paths(
        process_env,
        workspace,
        &["diff", "--name-only", "-z", "--no-renames", base, head],
    )
    .map(|paths| paths.into_iter().collect())
}
