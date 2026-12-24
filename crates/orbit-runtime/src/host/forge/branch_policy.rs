//! A base branch's required-check policy as auto-fix and external-merge
//! settlement read it: the same sources landing reads.

use orbit_types::workflow::RequiredGate;
use std::path::Path;

use super::FORGE_QUOTA_CALLER;

/// The checks REST classic protection requires on `base_branch`. GitHub's 404
/// answer, read from its status, is no classic protection; any other failure
/// or unreadable document is an error, never an empty requirement.
pub(super) fn rest_classic_gates(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    base_branch: &str,
) -> Result<Vec<RequiredGate>, String> {
    const LABEL: &str = "gh api branches/protection";
    let mut request = orbit_tools::github_cli::branch_classic_protection_request(base_branch);
    request.current_dir = Some(repo_root.to_string_lossy().into_owned());
    let result = orbit_tools::github_quota::run_gh_request(env, FORGE_QUOTA_CALLER, &request)
        .map_err(|error| error.to_string())?;
    if orbit_tools::github_cli::classic_protection_absent(&result) {
        return Ok(Vec::new());
    }
    orbit_tools::github_cli::check_gh_read_result(&result, LABEL)
        .map_err(|error| error.to_string())?;
    let body = orbit_tools::github_cli::parse_gh_json(&result.stdout, LABEL)
        .map_err(|error| error.to_string())?;
    orbit_tools::github_cli::classic_protection_checks(base_branch, &body)
}
