use orbit_common::OrbitError;
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::resolve_shared_worktree_path;
use crate::context::VcsEnvironment;
use crate::executor::automation::input::{canonicalize_existing_dir, input_string_field};
use crate::executor::automation::merge_clearance::MergeClearance;
use crate::executor::automation::vcs::git::{
    BaseSyncMode, Integration, base_sync_mode_from_input, git_command_success, git_output,
    git_output_paths, git_output_raw, git_worktrees, is_ancestor, normalize_base_branch,
    rebase_in_progress, resolve_worktree_start_point,
};

const DEFAULT_BASE: &str = "main";

const MAX_REBASE_RETRY_ATTEMPTS: usize = 2;

/// Base tips before and after a batch lands. They match when the base
/// already contains the candidate. `after` reflects any rebase retry.
pub(in crate::executor::automation::vcs) struct BatchResult {
    pub(in crate::executor::automation::vcs) before: String,
    pub(in crate::executor::automation::vcs) after: String,
}

/// What surrounds the move of a base branch: its intent is recorded first, the
/// clearance is the last read before the move, and a refusal withdraws the
/// intent.
pub(in crate::executor::automation::vcs) struct MergeGate<'a> {
    pub(in crate::executor::automation::vcs) pin: Option<&'a str>,
    pub(in crate::executor::automation::vcs) record_intent:
        &'a dyn Fn(String, String) -> Result<(), OrbitError>,
    pub(in crate::executor::automation::vcs) clear:
        &'a dyn Fn() -> Result<MergeClearance, OrbitError>,
    pub(in crate::executor::automation::vcs) withdraw_intent: &'a dyn Fn(String, String),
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

    /// Check for a previously landed candidate without applying it or recording intent.
    pub(in crate::executor::automation::vcs) fn verify_contained(
        &self,
        integration: &Integration<'_>,
    ) -> Result<Option<BatchResult>, OrbitError> {
        let (before, candidate) = self.prepare_heads(integration)?;
        if !is_ancestor(
            integration.environment(),
            &self.repo_root,
            &candidate,
            &before,
        )? {
            return Ok(None);
        }
        Ok(Some(BatchResult {
            before: before.clone(),
            after: before,
        }))
    }

    pub(in crate::executor::automation::vcs) fn integrate(
        &self,
        integration: &Integration<'_>,
        gate: &MergeGate<'_>,
    ) -> Result<BatchResult, OrbitError> {
        let env = integration.environment();
        for attempt in 0..=MAX_REBASE_RETRY_ATTEMPTS {
            let (before, candidate) = self.prepare_heads(integration)?;
            if gate.pin.is_some_and(|pin| pin != candidate) {
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: orbit_types::workflow::DeliveryRefusal::HeadChanged,
                    message: "the local candidate changed while the delivery was held".into(),
                });
            }
            // A hold cannot keep back what the base already contains.
            if is_ancestor(env, &self.repo_root, &candidate, &before)? {
                ensure_base_checkout_ready(env, &self.base_checkout, Some(&candidate))?;
                return Ok(BatchResult {
                    before: before.clone(),
                    after: before,
                });
            }
            let intended = is_ancestor(env, &self.repo_root, &before, &candidate)?;
            if intended {
                (gate.record_intent)(before.clone(), candidate.clone())?;
            }
            // Recheck on every attempt, after base synchronization and intent
            // recording: operator files can appear while the candidate is built.
            let clearance =
                match ensure_base_checkout_ready(env, &self.base_checkout, Some(&candidate))
                    .and_then(|()| (gate.clear)())
                {
                    Ok(clearance) => clearance,
                    Err(error) => {
                        if intended {
                            (gate.withdraw_intent)(before, candidate);
                        }
                        return Err(error);
                    }
                };
            if integration.fast_forward(&self.base_checkout, &candidate, clearance)? {
                let after = git_output(env, &self.base_checkout, &["rev-parse", "HEAD"])?;
                if after != before && after != candidate {
                    return Err(OrbitError::Execution(
                        "merge_batch_worktree_into_base: base moved to an unexpected \
                         commit during merge"
                            .into(),
                    ));
                }
                return Ok(BatchResult { before, after });
            }
            if gate.pin.is_some() {
                if intended {
                    (gate.withdraw_intent)(before, candidate);
                }
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                    message: "the held candidate needs validation on the new base".into(),
                });
            }
            if attempt == MAX_REBASE_RETRY_ATTEMPTS {
                break;
            }
            self.rebase_for_retry(integration)?;
        }

        Err(OrbitError::Execution(format!(
            "merge_batch_worktree_into_base: failed to fast-forward merge '{}' into '{}' after {} rebase retry attempts",
            self.workspace_branch, self.base, MAX_REBASE_RETRY_ATTEMPTS
        )))
    }

    /// Synchronize the base and read both tips again on every retry.
    fn prepare_heads(&self, integration: &Integration<'_>) -> Result<(String, String), OrbitError> {
        let env = integration.environment();
        let start_point =
            resolve_worktree_start_point(env, &self.repo_root, &self.base, self.base_sync_mode)?;
        if self.base_checkout == self.repo_root {
            checkout_base_branch(
                integration,
                &self.repo_root,
                &self.base,
                &start_point,
                self.base_sync_mode,
            )?;
        } else {
            let checked_out = git_output(
                env,
                &self.base_checkout,
                &["rev-parse", "--abbrev-ref", "HEAD"],
            )?;
            if checked_out != self.base {
                return Err(OrbitError::Execution(format!(
                    "linked base worktree '{}' moved from branch '{}' to '{checked_out}'",
                    self.base_checkout.display(),
                    self.base
                )));
            }
            if self.base_sync_mode == BaseSyncMode::Remote {
                fast_forward_local_base_to_remote(
                    integration,
                    &self.base_checkout,
                    &self.base,
                    &start_point,
                )?;
            }
        }
        let before = git_output(env, &self.base_checkout, &["rev-parse", "HEAD"])?;
        let candidate = git_output(env, &self.workspace_path, &["rev-parse", "HEAD"])?;
        Ok((before, candidate))
    }

    fn rebase_for_retry(&self, integration: &Integration<'_>) -> Result<(), OrbitError> {
        let env = integration.environment();
        let workspace = &self.workspace_path;
        let updated_base =
            resolve_worktree_start_point(env, &self.repo_root, &self.base, self.base_sync_mode)?;
        let pre_existing = rebase_in_progress(env, workspace)?;
        let outcome = integration.rebase(workspace, &updated_base)?;
        if let Err(failure) = outcome.checked(workspace, &["rebase", &updated_base]) {
            if pre_existing {
                return Err(failure.with_message_suffix(
                    ". No abort was attempted because a pre-existing rebase was detected.",
                ));
            }
            return Err(match rebase_in_progress(env, workspace) {
                Ok(false) => failure,
                Ok(true) => match integration.abort_rebase(workspace) {
                    Ok(()) if matches!(failure, OrbitError::ExecutionTimeout { .. }) => failure
                        .with_message_suffix(
                            ". The rebase started by this attempt was aborted during timeout recovery.",
                        ),
                    Ok(()) => failure,
                    Err(abort) => failure.with_message_suffix(&format!(
                        ". Failed to abort the rebase: {abort}. Inspect '{}' before retrying.",
                        workspace.display()
                    )),
                },
                Err(state_error) => failure.with_message_suffix(&format!(
                    ". Failed to inspect rebase state before aborting: {state_error}. Inspect '{}' before retrying.",
                    workspace.display()
                )),
            });
        }
        ensure_clean_checkout(env, workspace, "shared batch worktree")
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
