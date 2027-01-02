//! Pin the base, inspect the landing checkout and open an owned worktree.
//! Admission decides which checks are required before opening the checkout.

use orbit_common::OrbitError;
use orbit_types::workflow::{ConventionTemplate, DeliveryRefusal};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::cleanup::{remove_unregistered_directory, remove_worktree};
use super::gc::prune_worktrees;
use super::local_base::advance_local_base_for_admission;
use super::merge::{checkout_holding_branch, ensure_base_checkout_ready};
use super::{WorktreeIdentity, is_registered_worktree};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    BaseSyncMode, GitOutcome, commit_sha, git_command_success, git_failure_error, git_output,
    git_run, git_timeout_error, normalize_base_branch, resolve_worktree_start_point_for_admission,
    timeout_recovery_error, worktree_directory_root,
};

pub(in crate::executor::automation::vcs) struct PinnedBase {
    pub(in crate::executor::automation::vcs) start_point: String,
    pub(in crate::executor::automation::vcs) sha: String,
}

pub(in crate::executor::automation::vcs) struct PreparedCheckout {
    pub(in crate::executor::automation::vcs) path: PathBuf,
    pub(in crate::executor::automation::vcs) branch: String,
}

pub(in crate::executor::automation::vcs) struct Setup<'a> {
    process_env: &'a dyn VcsEnvironment,
    repo_root: &'a Path,
}

impl<'a> Setup<'a> {
    pub(in crate::executor::automation::vcs) fn new(
        process_env: &'a dyn VcsEnvironment,
        repo_root: &'a Path,
    ) -> Self {
        Self {
            process_env,
            repo_root,
        }
    }

    /// Resolve a moving name once, before dependency checks. Sibling fetches
    /// can move the ref while the run is checking evidence or creating the checkout.
    pub(in crate::executor::automation::vcs) fn pin(
        &self,
        base: &str,
        mode: BaseSyncMode,
    ) -> Result<PinnedBase, OrbitError> {
        // Pin the fetched commit without advancing the owner's checkout.
        let local_start = if mode == BaseSyncMode::Local {
            advance_local_base_for_admission(self.process_env, self.repo_root, base)?
        } else {
            None
        };
        let start_point = resolve_worktree_start_point_for_admission(
            self.process_env,
            self.repo_root,
            base,
            mode,
        )?;
        let sha = match local_start {
            Some(commit) => commit,
            None => commit_sha(self.process_env, self.repo_root, &start_point)?,
        };
        Ok(PinnedBase { start_point, sha })
    }

    pub(in crate::executor::automation::vcs) fn check_local_base(
        &self,
        base: &str,
    ) -> Result<(), OrbitError> {
        // As at merge, origin/<branch> names the local landing branch.
        let branch = normalize_base_branch(base)?;
        let checkout = checkout_holding_branch(self.process_env, self.repo_root, &branch)?
            .unwrap_or_else(|| self.repo_root.to_path_buf());
        ensure_base_checkout_ready(self.process_env, &checkout, None)
    }

    /// Reuse requires a registered checkout whose HEAD still equals the pin.
    pub(in crate::executor::automation::vcs) fn open(
        &self,
        identity: &WorktreeIdentity,
        base: &PinnedBase,
        branch: &str,
    ) -> Result<PreparedCheckout, OrbitError> {
        let path = identity.path(self.process_env, self.repo_root)?;
        let branch = ensure_worktree(self.process_env, self.repo_root, &path, &base.sha, branch)?;
        preflight_worktree_metadata(self.process_env, &path)?;
        orbit_common::fs::path::ensure_orbit_scratch_dir(&path)?;
        Ok(PreparedCheckout { path, branch })
    }

    /// The local branch this run already named for `task_id`, if exactly one
    /// carries the run's hash and matches the template for the task.
    pub(in crate::executor::automation::vcs) fn existing_run_branch(
        &self,
        template: &ConventionTemplate,
        branch_prefix: &str,
        task_id: &str,
        run_hash: &str,
    ) -> Result<Option<String>, OrbitError> {
        let listed = git_output(
            self.process_env,
            self.repo_root,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        )?;
        let mut matching = listed.lines().map(str::trim).filter(|branch| {
            branch.contains(run_hash) && template.branch_names_task(branch, branch_prefix, task_id)
        });
        Ok(match (matching.next(), matching.next()) {
            (Some(branch), None) => Some(branch.to_string()),
            _ => None,
        })
    }
}

enum RegisteredWorktree {
    Usable {
        branch: String,
        head: String,
    },
    Incomplete {
        retained_work: bool,
        evidence: String,
    },
}

struct WorktreeAddAttempt<'a> {
    worktree_path: &'a Path,
    branch_name: &'a str,
    start_point: &'a str,
    path_absent_before_add: bool,
}

pub(super) fn ensure_worktree(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    worktree_path: &Path,
    start_point: &str,
    branch_name: &str,
) -> Result<String, OrbitError> {
    let target = commit_sha(process_env, repo_root, start_point)?;

    if let Some(metadata) = symlink_metadata_if_present(worktree_path)? {
        // Inspect the final path component without following symlinks before
        // registration lookup, which canonicalizes across symlinks for
        // ancestor-directory tolerance (e.g. `/var` -> `/private/var`).
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            let detail = if metadata.file_type().is_symlink() {
                " (final path component is a symlink)"
            } else {
                ""
            };
            return Err(OrbitError::Execution(format!(
                "worktree path '{}' exists but is not a worktree of this repository{detail}; move it aside or remove it before retrying",
                worktree_path.display()
            )));
        }
        // Only a worktree this repository registered is ours to reuse or
        // remove. "Is some git work tree" would also match an unrelated
        // checkout that happens to sit at the resolved path.
        if is_registered_worktree(process_env, repo_root, worktree_path)? {
            match inspect_registered_worktree(
                process_env,
                repo_root,
                worktree_path,
                &target,
                branch_name,
            )? {
                RegisteredWorktree::Usable { branch, head } => {
                    refuse_stale_branch(&branch, &head, &target, worktree_path)?;
                    return Ok(branch);
                }
                RegisteredWorktree::Incomplete {
                    retained_work,
                    evidence,
                } => {
                    if retained_work {
                        return Err(OrbitError::Execution(format!(
                            "worktree path '{}' is an incomplete checkout of this repository and retains work; refusing to admit or reset it. {evidence}",
                            worktree_path.display()
                        )));
                    }
                    remove_worktree(process_env, repo_root, worktree_path, None, true)?;
                }
            }
        } else if is_empty_dir(worktree_path)? {
            std::fs::remove_dir(worktree_path).map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to remove empty invalid worktree path '{}': {error}",
                    worktree_path.display()
                ))
            })?;
        } else if is_real_dir_under_worktree_root(process_env, repo_root, worktree_path)? {
            let quarantined = quarantine_unregistered_directory(worktree_path)?;
            tracing::warn!(
                worktree_path = %worktree_path.display(),
                quarantined_path = %quarantined.display(),
                "quarantined unregistered non-empty directory under worktree root before creating worktree"
            );
        } else {
            return Err(OrbitError::Execution(format!(
                "worktree path '{}' exists but is not a worktree of this repository; move it aside or remove it before retrying",
                worktree_path.display()
            )));
        }
    }

    if let Some(parent) = worktree_path.parent() {
        orbit_common::fs::io::create_private_dir_all(parent).map_err(|error| {
            OrbitError::Execution(format!(
                "failed to create worktree directory '{}': {error}",
                parent.display()
            ))
        })?;
    }

    prune_worktrees(process_env, repo_root)?;
    let path_absent_before_add = matches!(
        std::fs::symlink_metadata(worktree_path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    add_worktree(
        process_env,
        repo_root,
        worktree_path,
        &target,
        branch_name,
        path_absent_before_add,
    )
}

/// Check the native pipeline's access, independently of the agent sandbox.
/// A private temporary directory exercises the same parent directory used by
/// Git's index lock and rebase state without touching either of them.
fn preflight_worktree_metadata(
    process_env: &dyn VcsEnvironment,
    worktree: &Path,
) -> Result<(), OrbitError> {
    let git_dir = git_output(process_env, worktree, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = Path::new(&git_dir);
    let failure = |error: std::io::Error| {
        OrbitError::WorktreeMetadataUnavailable(format!(
            "native delivery cannot write linked-worktree Git metadata at `{}`: {error}; \
             restore write access for the pipeline process before retrying. Agent sandbox \
             Git metadata restrictions are separate and must remain in place",
            git_dir.display()
        ))
    };
    let probe = tempfile::Builder::new()
        .prefix("orbit-delivery-probe-")
        .tempdir_in(git_dir)
        .map_err(failure)?;
    probe.close().map_err(failure)
}

/// Read-only completeness check. Deleted tracked files, dirty files, and extra
/// commits are retained work on a usable checkout — they do not prove the
/// checkout is incomplete and must not be restored or deleted here.
fn inspect_registered_worktree(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    worktree_path: &Path,
    start_point: &str,
    branch_name: &str,
) -> Result<RegisteredWorktree, OrbitError> {
    let inside = git_command_success(
        process_env,
        worktree_path,
        &["rev-parse", "--is-inside-work-tree"],
    )?;
    let head_ok = git_command_success(
        process_env,
        worktree_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    let git_dir = git_output(
        process_env,
        worktree_path,
        &["rev-parse", "--absolute-git-dir"],
    )
    .ok();
    let index_ok = git_dir
        .as_ref()
        .map(|dir| Path::new(dir).join("index").is_file())
        .unwrap_or(false);
    let branch = git_output(
        process_env,
        worktree_path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .ok();
    let head = git_output(
        process_env,
        worktree_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
    .ok();
    let status = git_output(process_env, worktree_path, &["status", "--porcelain"]).ok();
    let unique_commits = branch_has_unique_commits(
        process_env,
        repo_root,
        branch.as_deref().unwrap_or(branch_name),
        start_point,
    )
    .unwrap_or(true);
    let evidence = format!(
        "HEAD={}, branch={}, gitdir={}, index={}, status={}, unique_commits={unique_commits}. Completeness does not treat deleted tracked files as an incomplete checkout (they may be intended edits). Timeout recovery is not conflict or failure-handoff recovery. Stale-branch provenance refuses a complete checkout whose HEAD is not the requested base without resetting it.",
        head.as_deref().unwrap_or("missing"),
        branch.as_deref().unwrap_or("missing"),
        git_dir.as_deref().unwrap_or("missing"),
        if index_ok { "present" } else { "missing" },
        status
            .as_deref()
            .map(|value| if value.trim().is_empty() {
                "clean"
            } else {
                "dirty"
            })
            .unwrap_or("unreadable")
    );

    if inside && head_ok && index_ok {
        let Some(branch) = branch else {
            return Ok(RegisteredWorktree::Incomplete {
                retained_work: true,
                evidence,
            });
        };
        let Some(head) = head else {
            return Ok(RegisteredWorktree::Incomplete {
                retained_work: true,
                evidence,
            });
        };
        return Ok(RegisteredWorktree::Usable { branch, head });
    }

    // An unreadable status proves nothing about the working tree, so it is
    // treated as retained work rather than as a clean checkout.
    let retained_work = unique_commits
        || status
            .as_deref()
            .is_none_or(|value| !value.trim().is_empty());
    Ok(RegisteredWorktree::Incomplete {
        retained_work,
        evidence,
    })
}

fn branch_has_unique_commits(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    branch_name: &str,
    start_point: &str,
) -> Result<bool, OrbitError> {
    let branch_ref = format!("refs/heads/{branch_name}");
    if !git_command_success(
        process_env,
        repo_root,
        &["show-ref", "--verify", "--quiet", &branch_ref],
    )? {
        return Ok(false);
    }
    let tip = git_output(
        process_env,
        repo_root,
        &[
            "rev-parse",
            "--verify",
            &format!("{branch_name}^{{commit}}"),
        ],
    )?;
    Ok(tip.trim() != start_point.trim())
}

fn add_worktree(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    worktree_path: &Path,
    target: &str,
    branch_name: &str,
    path_absent_before_add: bool,
) -> Result<String, OrbitError> {
    let worktree_path_arg = worktree_path.to_string_lossy().into_owned();
    let branch_ref = format!("refs/heads/{branch_name}");
    let args = if git_command_success(
        process_env,
        repo_root,
        &["show-ref", "--verify", "--quiet", &branch_ref],
    )? {
        let tip = git_output(
            process_env,
            repo_root,
            &[
                "rev-parse",
                "--verify",
                &format!("{branch_name}^{{commit}}"),
            ],
        )?;
        refuse_stale_branch(branch_name, &tip, target, Path::new(&branch_ref))?;
        vec![
            "worktree".to_string(),
            "add".to_string(),
            worktree_path_arg,
            branch_name.to_string(),
        ]
    } else {
        vec![
            "worktree".to_string(),
            "add".to_string(),
            "-b".to_string(),
            branch_name.to_string(),
            worktree_path_arg,
            target.to_string(),
        ]
    };
    let arg_refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let outcome = git_run(process_env, repo_root, &arg_refs)?;
    if outcome.timed_out {
        let attempt = WorktreeAddAttempt {
            worktree_path,
            branch_name,
            start_point: target,
            path_absent_before_add,
        };
        return Err(recover_worktree_add_timeout(
            process_env,
            repo_root,
            &attempt,
            &outcome,
            &arg_refs,
        ));
    }
    if !outcome.success {
        return Err(git_failure_error(
            repo_root,
            &arg_refs,
            outcome.exit_code,
            &outcome.stderr,
        ));
    }
    let head = git_output(
        process_env,
        worktree_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;
    refuse_stale_branch(branch_name, &head, target, worktree_path)?;
    Ok(branch_name.to_string())
}

/// ORB-11639: a reused branch or checkout may be admitted only when its actual
/// HEAD already equals the freshly resolved base. Setup never resets, cleans,
/// or republishes unexplained history as a new `base_sha`.
fn refuse_stale_branch(
    branch: &str,
    tip: &str,
    base: &str,
    location: &Path,
) -> Result<(), OrbitError> {
    if tip.trim() == base.trim() {
        return Ok(());
    }
    Err(OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::StaleBranch,
        message: format!(
            "worktree setup refusing stale branch '{branch}' at tip {tip}; requested base {base}. \
             Left '{}' untouched. Setup does not reset or discard a retained candidate, and does not \
             publish a new base_sha for unexplained history. Inspect the leftover, then move the \
             branch aside or delete it only after confirming no retained work is needed; retrying \
             setup without that recovery will refuse again.",
            location.display()
        ),
    })
}

fn remove_owned_incomplete_worktree(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    worktree_path: &Path,
) -> Result<(), OrbitError> {
    match remove_worktree(process_env, repo_root, worktree_path, None, true) {
        Ok(()) => Ok(()),
        Err(error) => {
            if path_exists_without_following(worktree_path)? {
                std::fs::remove_dir_all(worktree_path).map_err(|fs_error| {
                    OrbitError::Execution(format!(
                        "{error}; also failed to delete '{}': {fs_error}",
                        worktree_path.display()
                    ))
                })?;
            }
            prune_worktrees(process_env, repo_root)?;
            Ok(())
        }
    }
}

fn recover_worktree_add_timeout(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    attempt: &WorktreeAddAttempt<'_>,
    outcome: &GitOutcome,
    args: &[&str],
) -> OrbitError {
    let WorktreeAddAttempt {
        worktree_path,
        branch_name,
        start_point,
        path_absent_before_add,
    } = *attempt;
    let timeout = git_timeout_error(repo_root, args, outcome.timeout_ms, &outcome.stderr);
    // Inspect the final path component before registration lookup so a symlink
    // targeting a registered worktree cannot bypass the `!registered` guard
    // via `path_is_registered`'s canonicalize fallback. Ancestor symlinks are
    // still followed by `symlink_metadata`.
    let path_metadata = std::fs::symlink_metadata(worktree_path);
    if let Ok(metadata) = &path_metadata
        && (!metadata.is_dir() || metadata.file_type().is_symlink())
    {
        return timeout_recovery_error(
            outcome.timeout_ms,
            format!(
                "{timeout}; leaving checkout '{}' in place (path={}, not a directory). Retry will not admit an incomplete checkout. This is timeout recovery, not conflict or failure-handoff recovery.",
                worktree_path.display(),
                worktree_path.display()
            ),
        );
    }
    // A registration lookup that fails (notably the bounded `git worktree
    // list` capture-limit inconclusive error) verifies neither presence nor
    // absence: fail closed with the inventory cause instead of reporting a
    // verified `registered=false` or `before registration` outcome, and run
    // no owned-worktree cleanup.
    let registered = match is_registered_worktree(process_env, repo_root, worktree_path) {
        Ok(registered) => registered,
        Err(registration_error) => {
            return timeout_recovery_error(
                outcome.timeout_ms,
                format!(
                    "{timeout}; worktree registration is inconclusive: {registration_error}. Leaving checkout '{}' in place without owned-worktree cleanup; retry will not admit an incomplete checkout. This is timeout recovery, not conflict or failure-handoff recovery.",
                    worktree_path.display()
                ),
            );
        }
    };
    let path_metadata = if !registered {
        match path_metadata {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return timeout_recovery_error(
                    outcome.timeout_ms,
                    format!(
                        "{timeout}; worktree add timed out before registration. This is timeout recovery, not conflict or failure-handoff recovery."
                    ),
                );
            }
            Err(error) => {
                return timeout_recovery_error(
                    outcome.timeout_ms,
                    format!(
                        "{timeout}; failed to inspect leftover '{}': {error}. Leaving checkout '{}' in place (registered=false). Retry will not admit an incomplete checkout. This is timeout recovery, not conflict or failure-handoff recovery.",
                        worktree_path.display(),
                        worktree_path.display()
                    ),
                );
            }
        }
    } else {
        None
    };

    if !registered
        && path_absent_before_add
        && path_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    {
        if let Err(error) = remove_unregistered_directory(worktree_path) {
            return timeout_recovery_error(
                outcome.timeout_ms,
                format!(
                    "{timeout}; failed to remove unregistered leftover '{}': {error}. Leave it in place and inspect before retrying. This is timeout recovery, not conflict or failure-handoff recovery.",
                    worktree_path.display()
                ),
            );
        }
        return timeout_recovery_error(
            outcome.timeout_ms,
            format!(
                "{timeout}; removed unregistered leftover '{}' created by this timed-out add. Retry must create a complete checkout; this is timeout recovery, not conflict or failure-handoff recovery.",
                worktree_path.display()
            ),
        );
    }

    let inspection = if registered {
        inspect_registered_worktree(
            process_env,
            repo_root,
            worktree_path,
            start_point,
            branch_name,
        )
        .ok()
    } else {
        None
    };
    let can_remove = matches!(
        &inspection,
        Some(RegisteredWorktree::Incomplete {
            retained_work: false,
            ..
        })
    );

    if registered && can_remove {
        if let Err(error) = remove_owned_incomplete_worktree(process_env, repo_root, worktree_path)
        {
            return timeout_recovery_error(
                outcome.timeout_ms,
                format!(
                    "{timeout}; failed to remove incomplete owned worktree '{}': {error}. Leave it in place and inspect before retrying. This is timeout recovery, not conflict or failure-handoff recovery.",
                    worktree_path.display()
                ),
            );
        }
        return timeout_recovery_error(
            outcome.timeout_ms,
            format!(
                "{timeout}; removed incomplete owned worktree '{}'. Retry must create a complete checkout; this is timeout recovery, not conflict or failure-handoff recovery.",
                worktree_path.display()
            ),
        );
    }

    let evidence = match &inspection {
        Some(RegisteredWorktree::Incomplete { evidence, .. }) => evidence.clone(),
        Some(RegisteredWorktree::Usable { branch, head }) => {
            format!("usable attached branch '{branch}' at {head}")
        }
        None => format!("registered={registered}, path={}", worktree_path.display()),
    };
    timeout_recovery_error(
        outcome.timeout_ms,
        format!(
            "{timeout}; leaving checkout '{}' in place ({evidence}). Retry will not admit an incomplete checkout. This is timeout recovery, not conflict or failure-handoff recovery.",
            worktree_path.display()
        ),
    )
}

fn symlink_metadata_if_present(path: &Path) -> Result<Option<std::fs::Metadata>, OrbitError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(OrbitError::Execution(format!(
            "failed to inspect worktree path '{}': {error}",
            path.display()
        ))),
    }
}

fn path_exists_without_following(path: &Path) -> Result<bool, OrbitError> {
    Ok(symlink_metadata_if_present(path)?.is_some())
}

fn is_empty_dir(path: &Path) -> Result<bool, OrbitError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        OrbitError::Execution(format!(
            "failed to inspect worktree path '{}': {error}",
            path.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Ok(false);
    }

    let mut entries = std::fs::read_dir(path).map_err(|error| {
        OrbitError::Execution(format!(
            "failed to read worktree path '{}': {error}",
            path.display()
        ))
    })?;
    Ok(entries.next().is_none())
}

/// Whether `worktree_path` is a real directory (not a symlink or file) placed
/// directly under the repository's managed worktree root.
fn is_real_dir_under_worktree_root(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    worktree_path: &Path,
) -> Result<bool, OrbitError> {
    let metadata = std::fs::symlink_metadata(worktree_path).map_err(|error| {
        OrbitError::Execution(format!(
            "failed to inspect worktree path '{}': {error}",
            worktree_path.display()
        ))
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Ok(false);
    }
    let Some(parent) = worktree_path.parent() else {
        return Ok(false);
    };
    let Some(name) = worktree_path.file_name() else {
        return Ok(false);
    };
    if name == "." || name == ".." {
        return Ok(false);
    }
    let Ok(root) = worktree_directory_root(process_env, repo_root) else {
        return Ok(false);
    };
    let (Ok(canonical_parent), Ok(canonical_root)) =
        (std::fs::canonicalize(parent), std::fs::canonicalize(&root))
    else {
        return Ok(false);
    };
    Ok(canonical_parent == canonical_root)
}

/// Move an unregistered non-empty run directory aside as a `.quarantine-*`
/// sibling under the same parent directory so its contents remain intact and
/// worktree GC treats it as unrecognized rather than `.trash-*`.
fn quarantine_unregistered_directory(worktree_path: &Path) -> Result<PathBuf, OrbitError> {
    let parent = worktree_path.parent().ok_or_else(|| {
        OrbitError::Execution(format!(
            "worktree path '{}' has no parent directory to quarantine into",
            worktree_path.display()
        ))
    })?;
    let name = worktree_path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "worktree path '{}' has no usable file name to quarantine",
                worktree_path.display()
            ))
        })?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut candidate = parent.join(format!(".quarantine-{name}-{pid}-{nanos}"));
    let mut attempt = 1u64;
    while path_exists_without_following(&candidate)? {
        candidate = parent.join(format!(".quarantine-{name}-{pid}-{nanos}-{attempt}"));
        attempt = attempt.saturating_add(1);
    }
    std::fs::rename(worktree_path, &candidate).map_err(|error| {
        OrbitError::Execution(format!(
            "failed to quarantine unregistered worktree directory '{}' to '{}': {error}",
            worktree_path.display(),
            candidate.display()
        ))
    })?;
    Ok(candidate)
}
