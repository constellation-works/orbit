//! Resolve one publication destination for both branch and durable claim pushes.

use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use super::git_output;
use crate::context::VcsEnvironment;

/// The effective push URLs of `origin`: every destination
/// `git push -- origin <branch>` would write, after `pushurl`,
/// `pushInsteadOf` and `insteadOf` resolution. `get-url --push --all`
/// performs that resolution; reading `remote.origin.url` or probing
/// `ls-remote origin` observes only the fetch destination, which can be
/// a different repository [ORB-17671].
fn effective_push_urls(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    branch: &str,
) -> Result<Vec<String>, OrbitError> {
    let output = git_output(
        process_env, workspace_path,
        &["remote", "get-url", "--push", "--all", "origin"],
    )
    .map_err(|error| {
        OrbitError::Execution(format!(
            "git_push: workspace '{}' has no usable 'origin' remote to publish '{branch}' to: {error}",
            workspace_path.display()
        ))
    })?;
    let mut urls: Vec<String> = Vec::new();
    for url in output.lines().map(str::trim).filter(|url| !url.is_empty()) {
        if !urls.iter().any(|seen| seen == url) {
            urls.push(url.to_string());
        }
    }
    if urls.is_empty() {
        return Err(OrbitError::Execution(format!(
            "git_push: workspace '{}' has no usable 'origin' remote to publish '{branch}' to: \
             no effective push URL",
            workspace_path.display()
        )));
    }
    Ok(urls)
}

/// The single effective publication destination, refusing a split
/// configuration. With several distinct push URLs a lease or a
/// `reused_current` observation cannot name the one destination the
/// candidate must reach, so publication is refused rather than reported
/// from any single destination's state.
fn single_effective_push_url(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    branch: &str,
) -> Result<String, OrbitError> {
    let urls = effective_push_urls(process_env, workspace_path, branch)?;
    if urls.len() > 1 {
        return Err(OrbitError::Execution(format!(
            "git_push: remote 'origin' has {} distinct effective push URLs, so pushing \
             '{branch}' would publish to several destinations; refusing to report \
             publication from any one of them — configure a single effective push URL \
             for 'origin'",
            urls.len()
        )));
    }
    match urls.into_iter().next() {
        Some(url) => Ok(url),
        None => Err(OrbitError::Execution(format!(
            "git_push: remote 'origin' has no effective push URL to publish '{branch}' to"
        ))),
    }
}

/// Refuse to push into the repository we are pushing from, and resolve
/// the single destination publication must reach.
///
/// A push step proves publication only when the effective push
/// destination is some other repository. When it points back at this
/// checkout — the primary checkout a linked worktree shares its `.git`
/// with, for instance — `ls-remote` echoes the local branch straight
/// back, and the step would report `reused_current` for a branch that
/// reached no publication target at all. Failing here keeps a failed push
/// distinguishable from a successful one even if something outside the pipeline
/// wrote that remote into the repository's configuration [ORB-12103].
/// The check inspects the effective push URLs, not the fetch URL: a
/// self-pointing `pushurl` or `pushInsteadOf` rewrite is refused even
/// when the fetch URL names a real remote [ORB-17671].
pub(in crate::executor::automation::vcs) fn ensure_origin_publishes_elsewhere(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    branch: &str,
) -> Result<String, OrbitError> {
    let push_url = single_effective_push_url(process_env, workspace_path, branch)?;
    let Some(local_remote) = local_remote_path(workspace_path, &push_url) else {
        return Ok(push_url);
    };
    let (Some(remote_repository), Some(local_repository)) = (
        repository_identity(process_env, &local_remote),
        repository_identity(process_env, workspace_path),
    ) else {
        return Ok(push_url);
    };
    if remote_repository != local_repository {
        return Ok(push_url);
    }
    Err(OrbitError::Execution(format!(
        "git_push: remote 'origin' push URL ('{push_url}') is this same repository ('{}'), so pushing '{branch}' \
         there publishes nothing; point 'origin' at a real publication remote",
        local_repository.display()
    )))
}

/// The filesystem path `url` names, when it names one. A transport URL or an
/// `scp`-style address resolves to no existing directory and yields `None`.
fn local_remote_path(workspace_path: &Path, url: &str) -> Option<PathBuf> {
    let candidate = url.strip_prefix("file://").unwrap_or(url);
    let resolved = workspace_path.join(candidate);
    resolved.is_dir().then_some(resolved)
}

/// The repository a path belongs to, identified by its common Git directory so
/// that a linked worktree and its primary checkout compare equal.
fn repository_identity(process_env: &dyn VcsEnvironment, path: &Path) -> Option<PathBuf> {
    let common_dir = git_output(process_env, path, &["rev-parse", "--git-common-dir"]).ok()?;
    let resolved = path.join(common_dir);
    Some(std::fs::canonicalize(&resolved).unwrap_or(resolved))
}
