use orbit_common::OrbitError;
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::resolve_shared_worktree_path;
use crate::context::VcsEnvironment;
use crate::executor::automation::input::{canonicalize_existing_dir, input_string_field};
use crate::executor::automation::vcs::git::{
    BaseSyncMode, Integration, base_sync_mode_from_input, git_command_success, git_failure_error,
    git_output, git_output_paths, git_output_raw, git_timeout_error, git_worktrees, is_ancestor,
    normalize_base_branch, rebase_in_progress, resolve_worktree_start_point,
    timeout_recovery_error,
};

const DEFAULT_BASE: &str = "main";

const MAX_REBASE_RETRY_ATTEMPTS: usize = 2;

/// Base tip before a successful fast-forward, and the commit the base is at
/// afterwards. They match when Git moved nothing, including an ancestor
/// candidate. `after` reflects any rebase retry.
pub(in crate::executor::automation::vcs) enum BatchResult {
    Landed { before: String, after: String },
    NotContained,
}

/// One inspected batch checkout and the linked checkout holding its base.
pub(in crate::executor::automation::vcs) struct Batch {
    repo_root: PathBuf,
    base_checkout: PathBuf,
    pub(in crate::executor::automation::vcs) workspace_path: PathBuf,
    pub(in crate::executor::automation::vcs) base: String,
    pub(in crate::executor::automation::vcs) workspace_branch: String,
    base_sync_mode: BaseSyncMode,
}

impl Batch {
    pub(in crate::executor::automation::vcs) fn open(
        env: &dyn VcsEnvironment,
        repo_root: PathBuf,
        run_id: &str,
        input: &Value,
    ) -> Result<Self, OrbitError> {
        let workspace_path = match input_string_field(input, "workspace_path") {
            Some(path) => canonicalize_existing_dir(&path, "workspace_path")?,
            None => resolve_shared_worktree_path(env, &repo_root, run_id)?,
        };

        ensure_clean_checkout(env, &workspace_path, "shared batch worktree")?;

        let workspace_branch =
            git_output(env, &workspace_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let workspace_branch = workspace_branch.trim().to_string();
        if workspace_branch == "HEAD" {
            return Err(OrbitError::Execution(
                "merge_batch_worktree_into_base: shared worktree is in detached HEAD state"
                    .to_string(),
            ));
        }

        // Same spelling rule as the worktree start point: `origin/main` names the
        // local `main` branch this step lands on, not a detached remote ref.
        let base = normalize_base_branch(
            &input_string_field(input, "base").unwrap_or_else(|| DEFAULT_BASE.to_string()),
        )?;
        let base_sync_mode = base_sync_mode_from_input(input)?;
        let base_checkout =
            checkout_holding_branch(env, &repo_root, &base)?.unwrap_or(repo_root.clone());
        ensure_base_checkout_ready(env, &base_checkout, None)?;
        Ok(Self {
            repo_root,
            base_checkout,
            workspace_path,
            base,
            workspace_branch,
            base_sync_mode,
        })
    }

    pub(in crate::executor::automation::vcs) fn integrate(
        &self,
        integration: &Integration<'_>,
        contained_only: bool,
        record_intent: &dyn Fn(String, String) -> Result<(), OrbitError>,
    ) -> Result<BatchResult, OrbitError> {
        let process_env = integration.environment();
        let Self {
            repo_root,
            base_checkout,
            workspace_path,
            base,
            workspace_branch,
            base_sync_mode,
        } = self;
        let base_sync_mode = *base_sync_mode;
        for attempt in 0..=MAX_REBASE_RETRY_ATTEMPTS {
            let start_point =
                resolve_worktree_start_point(process_env, repo_root, base, base_sync_mode)?;
            if base_checkout == repo_root {
                checkout_base_branch(integration, repo_root, base, &start_point, base_sync_mode)?;
            } else {
                let checked_out = git_output(
                    process_env,
                    base_checkout,
                    &["rev-parse", "--abbrev-ref", "HEAD"],
                )?;
                if checked_out.trim() != base {
                    return Err(OrbitError::Execution(format!(
                        "linked base worktree '{}' moved from branch '{base}' to '{}'",
                        base_checkout.display(),
                        checked_out.trim()
                    )));
                }
                if base_sync_mode == BaseSyncMode::Remote {
                    fast_forward_local_base_to_remote(
                        integration,
                        base_checkout,
                        base,
                        &start_point,
                    )?;
                }
            }
            let before = git_output(process_env, base_checkout, &["rev-parse", "HEAD"])?;
            let after = git_output(process_env, workspace_path, &["rev-parse", "HEAD"])?;
            if contained_only {
                if !is_ancestor(process_env, repo_root, after.trim(), before.trim())? {
                    return Ok(BatchResult::NotContained);
                }
                return Ok(BatchResult::Landed {
                    before: before.trim().to_string(),
                    after: before.trim().to_string(),
                });
            }
            if before.trim() != after.trim()
                && is_ancestor(process_env, repo_root, before.trim(), after.trim())?
            {
                record_intent(before.trim().into(), after.trim().into())?;
            }
            // Recheck on every attempt, after base synchronization and intent
            // recording: operator files can appear while the candidate is built.
            ensure_base_checkout_ready(process_env, base_checkout, Some(after.trim()))?;
            if integration.fast_forward(base_checkout, after.trim())? {
                let actual = git_output(process_env, base_checkout, &["rev-parse", "HEAD"])?;
                let actual = actual.trim();
                if actual != before.trim() && actual != after.trim() {
                    return Err(OrbitError::Execution(
                    "merge_batch_worktree_into_base: base moved to an unexpected commit during merge".to_string(),
                ));
                }
                return Ok(BatchResult::Landed {
                    before: before.trim().to_string(),
                    after: actual.to_string(),
                });
            }
            if attempt == MAX_REBASE_RETRY_ATTEMPTS {
                return Err(OrbitError::Execution(format!(
                    "merge_batch_worktree_into_base: failed to fast-forward merge '{workspace_branch}' into '{base}' after {} rebase retry attempts",
                    MAX_REBASE_RETRY_ATTEMPTS
                )));
            }

            let updated_base =
                resolve_worktree_start_point(process_env, repo_root, base, base_sync_mode)?;
            let rebase_already = rebase_in_progress(process_env, workspace_path)?;
            let rebase_outcome = integration.rebase(workspace_path, &updated_base)?;
            if rebase_outcome.timed_out || !rebase_outcome.success {
                if !rebase_already {
                    let _ = integration.abort_rebase(workspace_path);
                }
                if rebase_outcome.timed_out {
                    return Err(timeout_recovery_error(
                        rebase_outcome.timeout_ms,
                        format!(
                            "{}; merge_batch_worktree_into_base: Git rebase timed out. {} This is timeout recovery, not conflict or failure-handoff recovery.",
                            git_timeout_error(
                                workspace_path,
                                &["rebase", &updated_base],
                                rebase_outcome.timeout_ms,
                                &rebase_outcome.stderr,
                            ),
                            if rebase_already {
                                "Pre-existing rebase state was left intact."
                            } else {
                                "The rebase started by this attempt was aborted."
                            }
                        ),
                    ));
                }
                if rebase_already {
                    return Err(OrbitError::Execution(format!(
                        "merge_batch_worktree_into_base: a pre-existing rebase is in progress; not aborting. {}",
                        git_failure_error(
                            workspace_path,
                            &["rebase", &updated_base],
                            rebase_outcome.exit_code,
                            &rebase_outcome.stderr,
                        )
                    )));
                }
                return Err(git_failure_error(
                    workspace_path,
                    &["rebase", &updated_base],
                    rebase_outcome.exit_code,
                    &rebase_outcome.stderr,
                ));
            }
            ensure_clean_checkout(process_env, workspace_path, "shared batch worktree")?;
        }

        Err(OrbitError::Execution(
            "merge_batch_worktree_into_base: fast-forward ended without a landed commit"
                .to_string(),
        ))
    }
}

fn checkout_base_branch(
    integration: &Integration<'_>,
    repo_root: &Path,
    base: &str,
    start_point: &str,
    base_sync_mode: BaseSyncMode,
) -> Result<(), OrbitError> {
    let process_env = integration.environment();
    if git_command_success(
        process_env,
        repo_root,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )? {
        integration.checkout(repo_root, base, None)?;
        if base_sync_mode == BaseSyncMode::Remote {
            fast_forward_local_base_to_remote(integration, repo_root, base, start_point)?;
        }
        return Ok(());
    }

    integration.checkout(repo_root, base, Some(start_point))?;
    Ok(())
}

/// Locate the linked worktree that already has `base` checked out. Git refuses
/// to check the same branch out in the primary checkout, so stacked local
/// pipelines must merge directly in the owning worktree.
pub(super) fn checkout_holding_branch(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    base: &str,
) -> Result<Option<PathBuf>, OrbitError> {
    let expected_branch = format!("refs/heads/{base}");
    Ok(git_worktrees(process_env, repo_root)?
        .into_iter()
        .find(|record| record.branch.as_deref() == Some(OsStr::new(expected_branch.as_str())))
        .map(|record| record.path))
}

fn fast_forward_local_base_to_remote(
    integration: &Integration<'_>,
    repo_root: &Path,
    base: &str,
    remote_base: &str,
) -> Result<(), OrbitError> {
    let process_env = integration.environment();
    let divergence = git_output(
        process_env,
        repo_root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{remote_base}...{base}"),
        ],
    )?;
    let mut parts = divergence.split_whitespace();
    let remote_only = parse_divergence_count(parts.next(), "remote-only", remote_base, base)?;
    let local_only = parse_divergence_count(parts.next(), "local-only", remote_base, base)?;
    if parts.next().is_some() {
        return Err(OrbitError::Execution(format!(
            "unexpected git divergence output while comparing '{base}' to '{remote_base}': {divergence}"
        )));
    }

    if local_only > 0 {
        return Err(OrbitError::Execution(format!(
            "local base branch '{base}' has {local_only} commit(s) not present in '{remote_base}'; reconcile it or run with base_sync=local"
        )));
    }

    if remote_only > 0 {
        ensure_base_checkout_ready(process_env, repo_root, Some(remote_base))?;
        integration.advance_base(repo_root, remote_base)?;
    }

    Ok(())
}

fn parse_divergence_count(
    value: Option<&str>,
    label: &str,
    left: &str,
    right: &str,
) -> Result<u64, OrbitError> {
    let raw = value.ok_or_else(|| {
        OrbitError::Execution(format!(
            "missing {label} divergence count while comparing '{left}' to '{right}'"
        ))
    })?;
    raw.parse::<u64>().map_err(|error| {
        OrbitError::Execution(format!(
            "invalid {label} divergence count '{raw}' while comparing '{left}' to '{right}': {error}"
        ))
    })
}

/// Uses [`git_output_raw`] rather than [`git_output`]: the latter trims the
/// whole output, which would misalign the index/worktree columns of a
/// single-line result by one byte (see `git_output`'s doc comment).
pub(super) fn ensure_clean_checkout(
    process_env: &dyn VcsEnvironment,
    path: &Path,
    label: &str,
) -> Result<(), OrbitError> {
    let status = git_output_raw(
        process_env,
        path,
        &["status", "--porcelain", "--untracked-files=all"],
    )?;
    ensure_clean_status(path, label, &status)
}

/// Setup has no candidate yet, so it checks tracked work only. Landing also
/// checks untracked paths against the incoming tree's changes, without
/// requiring the operator to remove unrelated notes from the base checkout.
pub(super) fn ensure_base_checkout_ready(
    process_env: &dyn VcsEnvironment,
    path: &Path,
    incoming: Option<&str>,
) -> Result<(), OrbitError> {
    let status = git_output_raw(
        process_env,
        path,
        &["status", "--porcelain", "--untracked-files=no"],
    )?;
    ensure_clean_status(path, "base branch checkout", &status)?;
    let Some(incoming) = incoming else {
        return Ok(());
    };
    let changed = git_output_paths(
        process_env,
        path,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "HEAD",
            incoming,
            "--",
        ],
    )?;
    // Scan incoming paths and any non-directory parent obstructing them.
    // Avoid enumerating unrelated ignored files beneath parent directories.
    let mut selectors = std::collections::BTreeSet::new();
    for name in &changed {
        let incoming = Path::new(name);
        selectors.insert(format!(":(literal){name}"));
        for ancestor in incoming
            .ancestors()
            .skip(1)
            .take_while(|p| !p.as_os_str().is_empty())
        {
            if std::fs::symlink_metadata(path.join(ancestor)).is_ok_and(|m| m.file_type().is_dir())
            {
                continue;
            }
            selectors.insert(format!(":(literal){}", ancestor.to_string_lossy()));
        }
    }
    let mut untracked = Vec::new();
    for chunk in selectors.into_iter().collect::<Vec<_>>().chunks(100) {
        let mut args = vec!["ls-files", "--others", "-z", "--"];
        args.extend(chunk.iter().map(String::as_str));
        untracked.extend(git_output_paths(process_env, path, &args)?);
    }
    untracked.sort();
    untracked.dedup();
    let conflicts: Vec<_> = untracked
        .iter()
        .filter(|untracked| {
            let untracked = Path::new(untracked);
            changed.iter().any(|changed| {
                let changed = Path::new(changed);
                untracked.starts_with(changed) || changed.starts_with(untracked)
            })
        })
        // Debug quoting keeps embedded newlines and other unusual characters
        // from masquerading as additional entries in the diagnostic.
        .map(|path| format!("{path:?}"))
        .collect();
    if conflicts.is_empty() {
        return Ok(());
    }
    Err(OrbitError::Execution(format!(
        "base branch checkout '{}' has untracked paths conflicting with the incoming changes:\n{}\nMove or commit these conflicting paths, then retry shipping.",
        path.display(),
        conflicts.join("\n"),
    )))
}

fn ensure_clean_status(path: &Path, label: &str, status: &str) -> Result<(), OrbitError> {
    if status.trim().is_empty() {
        return Ok(());
    }

    let has_unmerged = status.lines().any(|line| {
        let bytes = line.as_bytes();
        if bytes.len() < 2 {
            return false;
        }
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D')
    });
    if has_unmerged {
        return Err(OrbitError::Execution(format!(
            "{label} '{}' has unresolved merge conflicts:\n{status}\nResolve and commit the conflicts before shipping.",
            path.display(),
        )));
    }

    Err(OrbitError::Execution(format!(
        "{label} '{}' must be clean before merge_batch_worktree_into_base. Dirty paths (git status --short):\n{status}\nCommit or stash these changes, and remove unwanted untracked files, then retry shipping.",
        path.display(),
    )))
}
