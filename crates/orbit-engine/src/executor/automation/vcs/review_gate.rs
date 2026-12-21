//! Git mechanics for the before-PR review gate [ORB-11333].
//!
//! The engine collects candidate identity (base and head commits and trees,
//! the implementation commits with the attribution Git recorded) and appends
//! reviewer-authored repair commits with the reviewer's own agent-family
//! identity. Whether a gate applies, who may review, what the verdict means
//! and where the evidence is persisted are Core decisions.

use orbit_common::OrbitError;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{CommitEmails, CommitIdentity, RequiredValidationFailureKind};
use std::path::Path;

use super::commit::{
    commit_reviewer_repairs_in, reviewer_repair_identities, stage_everything, staged_paths,
};
use super::git::{
    BaseSyncMode, git_failure_error, git_output, git_output_raw, git_run_bytes, git_success,
    git_timeout_error, resolve_worktree_start_point,
};
use crate::context::{HostEnvironment, VcsEnvironment};

pub use super::base::claim::{
    BaseFailureCheck, BaseFailureVerdict, BaseReplay, ReplayBudget, verify_base_failure,
};
pub use super::claim::implementer_summary;
pub use super::commit::reviewer_repair_message;
pub use super::host_evidence::{HostEvidenceRun, run_host_sandbox_test};
pub use super::interrupted_review::{
    INTERRUPTED_REVIEW_KEY, PreservedRescueCandidate, PreservedReviewRepair, RESCUE_CANDIDATE_KEY,
    ReviewInFlight, carry_interrupted_review, interrupted_review_ref, preserve_interrupted_review,
    preserve_rescue_candidate, rescue_candidate_ref, review_in_flight,
};
pub use super::scratch_target::{
    ScratchHostTarget, ScratchHostTargetLease, lease_scratch_host_target,
};

/// Commit-message trailer naming the review attempt a repair commit belongs to.
pub const REVIEW_ATTEMPT_TRAILER: &str = "Orbit-Review-Attempt";

/// The catalog activity a before-PR reviewer runs as.
pub const REVIEWER_ACTIVITY: &str = "agent_review_repair";

/// The pinned candidate a reviewer is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateIdentity {
    pub base: SourceRevision,
    pub head: SourceRevision,
    /// Commits in `base..head`, oldest first.
    pub commits: Vec<CommitIdentity>,
}

/// What a managed landing looks like against the reviewed candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedFacts {
    /// The integration branch immediately before the landing span.
    pub base_at_landing: SourceRevision,
    pub is_candidate_commit: bool,
    pub parents: usize,
    pub span_commits: usize,
}

/// One required validation command's result, run exactly as the delivery
/// validation steps run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredValidationRun {
    pub command: String,
    pub passed: bool,
    pub exit_code: i32,
    pub timed_out: bool,
    /// The raw command failure classification, absent when it passed without
    /// deferring execution.
    pub failure_kind: Option<RequiredValidationFailureKind>,
    pub output: String,
    /// How the validation environment was resolved.
    pub environment: serde_json::Value,
}

/// Resolve a commit-ish to its commit and tree ids.
pub fn revision(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    spec: &str,
) -> Result<SourceRevision, OrbitError> {
    let commit = git_output(
        process_env,
        workspace_path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{spec}^{{commit}}"),
        ],
    )?;
    let tree = git_output(
        process_env,
        workspace_path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{commit}^{{tree}}"),
        ],
    )?;
    Ok(SourceRevision { commit, tree })
}

/// The base the checked-out candidate was synchronized onto: the merge base
/// of HEAD and the configured base ref under the run's sync mode. After the
/// pipeline's rebase step this is the base tip the candidate sits on.
pub fn synchronized_base(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base: &str,
    base_sync: BaseSyncMode,
) -> Result<SourceRevision, OrbitError> {
    let base_ref = resolve_worktree_start_point(process_env, workspace_path, base, base_sync)?;
    let merge_base = git_output(
        process_env,
        workspace_path,
        &["merge-base", "HEAD", &base_ref],
    )?;
    revision(process_env, workspace_path, &merge_base)
}

/// The candidate currently checked out, pinned against `base_sha`.
pub fn candidate_identity(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base_sha: &str,
) -> Result<CandidateIdentity, OrbitError> {
    candidate_identity_at(process_env, workspace_path, base_sha, "HEAD")
}

/// The candidate at commit-ish `head`, pinned against `base_sha`.
pub fn candidate_identity_at(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base_sha: &str,
    head: &str,
) -> Result<CandidateIdentity, OrbitError> {
    let base = revision(process_env, workspace_path, base_sha)?;
    let head = revision(process_env, workspace_path, head)?;
    let commits = commits_between(process_env, workspace_path, &base.commit, &head.commit)?;
    Ok(CandidateIdentity {
        base,
        head,
        commits,
    })
}

/// Commits in `base..head` with the attribution Git recorded, oldest first.
pub fn commits_between(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base: &str,
    head: &str,
) -> Result<Vec<CommitIdentity>, OrbitError> {
    let raw = git_output_raw(
        process_env,
        workspace_path,
        &[
            "log",
            "--reverse",
            "--first-parent",
            "--format=%H%x1f%T%x1f%an <%ae>%x1f%cn <%ce>%x1f%s%x1e",
            &format!("{base}..{head}"),
        ],
    )?;
    raw.split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut fields = record.split('\u{1f}');
            let mut next = |name: &str| {
                fields.next().map(str::to_string).ok_or_else(|| {
                    OrbitError::Execution(format!(
                        "git log omitted the {name} field for a candidate commit"
                    ))
                })
            };
            Ok(CommitIdentity {
                commit: next("commit")?,
                tree: next("tree")?,
                author: next("author")?,
                committer: next("committer")?,
                subject: next("subject")?,
            })
        })
        .collect()
}

/// Paths the reviewer changed in the worktree and has not committed,
/// including new files.
pub fn uncommitted_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    let status = git_output_raw(
        process_env,
        workspace_path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut paths = Vec::new();
    let mut fields = status.split('\0');
    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            continue;
        }
        let mut codes = entry.chars();
        let (Some(index_state), Some(worktree_state)) = (codes.next(), codes.next()) else {
            continue;
        };
        // A rename or copy is followed by a second NUL-terminated field holding
        // the source path, which belongs to the record before it rather than
        // starting a new record. An intent-to-add rename is reported with only
        // the worktree column set (` R`), so either column marks it. Both names
        // changed, so both are reported.
        let renamed = matches!(index_state, 'R' | 'C') || matches!(worktree_state, 'R' | 'C');
        let source = if renamed {
            fields.next().filter(|source| !source.is_empty())
        } else {
            None
        };
        let Some(path) = entry.get(3..) else {
            continue;
        };
        if !path.is_empty() {
            paths.push(path.to_string());
        }
        if let Some(source) = source {
            paths.push(source.to_string());
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Commit every uncommitted change as one reviewer-attributed repair commit.
/// Returns `None` when the worktree was clean.
pub fn commit_reviewer_repairs(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    reviewer_model: &str,
    message: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<CommitIdentity>, OrbitError> {
    stage_everything(process_env, workspace_path)?;
    if staged_paths(process_env, workspace_path)?.is_empty() {
        return Ok(None);
    }
    commit_reviewer_repairs_in(
        process_env,
        workspace_path,
        reviewer_model,
        message,
        commit_emails,
    )?;
    let head = revision(process_env, workspace_path, "HEAD")?;
    let mut commits = commits_between(
        process_env,
        workspace_path,
        &format!("{}^", head.commit),
        &head.commit,
    )?;
    commits
        .pop()
        .map(Some)
        .ok_or_else(|| OrbitError::Execution("reviewer repair commit was not recorded".into()))
}

/// The repair commit a settlement already made for `attempt_id`, when HEAD
/// is exactly that commit.
///
/// A settlement interrupted after committing reviewer repairs leaves HEAD
/// one commit past the admitted candidate. That commit is the gate's own
/// only when its sole parent is the admitted candidate, its message carries
/// the attempt's [`REVIEW_ATTEMPT_TRAILER`], and Git recorded the reviewer's
/// author and Orbit's committer. Anything else is someone else's change and
/// yields `None`.
pub fn review_repair_at_head(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    candidate_commit: &str,
    attempt_id: &str,
    reviewer_model: &str,
    commit_emails: &CommitEmails,
) -> Result<Option<CommitIdentity>, OrbitError> {
    let head = revision(process_env, workspace_path, "HEAD")?;
    let lineage = git_output(
        process_env,
        workspace_path,
        &["rev-list", "--parents", "-n", "1", &head.commit],
    )?;
    let parents = lineage.split_whitespace().skip(1).collect::<Vec<_>>();
    if parents != [candidate_commit] {
        return Ok(None);
    }
    let message = git_output_raw(
        process_env,
        workspace_path,
        &["log", "-1", "--format=%B", "--end-of-options", &head.commit],
    )?;
    let trailer = format!("{REVIEW_ATTEMPT_TRAILER}: {attempt_id}");
    if !message.lines().any(|line| line.trim() == trailer) {
        return Ok(None);
    }
    let Some(commit) =
        commits_between(process_env, workspace_path, candidate_commit, &head.commit)?.pop()
    else {
        return Ok(None);
    };
    let owned = reviewer_repair_identities(reviewer_model, commit_emails)
        .into_iter()
        .any(|(author, committer)| commit.author == author && commit.committer == committer);
    Ok(owned.then_some(commit))
}

/// Paths `commit` changed against its first parent, reported the way
/// [`uncommitted_paths`] reports them before the commit: a rename or copy
/// by both its source and destination.
pub fn committed_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    commit: &str,
) -> Result<Vec<String>, OrbitError> {
    let raw = git_output_raw(
        process_env,
        workspace_path,
        &[
            "diff-tree",
            "-r",
            "-M",
            "--no-commit-id",
            "--name-status",
            "-z",
            "--end-of-options",
            commit,
        ],
    )?;
    let mut paths = Vec::new();
    let mut fields = raw.split('\0').filter(|field| !field.is_empty());
    while let Some(status) = fields.next() {
        // A rename or copy names its source before the destination; both
        // names changed, so both are reported.
        if status.starts_with(['R', 'C'])
            && let Some(source) = fields.next()
        {
            paths.push(source.to_string());
        }
        if let Some(path) = fields.next() {
            paths.push(path.to_string());
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// [ORB-14632] Whether the repository-relative `path` differs between
/// commits `from` and `to`: its content or mode changed, or it was added or
/// deleted. Rename detection stays off, so a file moved away reads as deleted
/// at `path`, and `path` is a literal pathspec, never a pattern.
pub fn path_changed_between(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    from: &str,
    to: &str,
    path: &str,
) -> Result<bool, OrbitError> {
    let raw = git_output_raw(
        process_env,
        workspace_path,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "--end-of-options",
            from,
            to,
            "--",
            path,
        ],
    )?;
    Ok(raw.split('\0').any(|changed| !changed.is_empty()))
}

/// [ORB-16447] The blob id the repository-relative `path` names in `commit`,
/// or `None` when `commit` holds no file there. `path` is a literal
/// pathspec, never a pattern, and a directory is no file.
pub fn path_blob_at(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    commit: &str,
    path: &str,
) -> Result<Option<String>, OrbitError> {
    let raw = git_output_raw(
        process_env,
        workspace_path,
        &[
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            "--full-tree",
            "--end-of-options",
            commit,
            "--",
            path,
        ],
    )?;
    // Each entry reads `<mode> <type> <object>\t<path>`.
    Ok(raw.split('\0').find_map(|entry| {
        let (meta, entry_path) = entry.split_once('\t')?;
        let mut fields = meta.split_whitespace();
        let (_, kind, object) = (fields.next()?, fields.next()?, fields.next()?);
        (entry_path == path && kind == "blob").then(|| object.to_string())
    }))
}

/// [ORB-25096] The content of the repository-relative `path` in `commit`,
/// decoded lossily as UTF-8, or `None` when `commit` holds no file there.
/// `path` is a literal pathspec, never a pattern.
pub fn path_text_at(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    commit: &str,
    path: &str,
) -> Result<Option<String>, OrbitError> {
    let Some(blob) = path_blob_at(process_env, workspace_path, commit, path)? else {
        return Ok(None);
    };
    let args = ["cat-file", "blob", blob.as_str()];
    let outcome = git_run_bytes(process_env, workspace_path, &args, None)?;
    if outcome.timed_out {
        return Err(git_timeout_error(
            workspace_path,
            &args,
            outcome.timeout_ms,
            &outcome.stderr,
        ));
    }
    if !outcome.success {
        return Err(git_failure_error(
            workspace_path,
            &args,
            outcome.exit_code,
            &outcome.stderr,
        ));
    }
    Ok(Some(String::from_utf8_lossy(&outcome.stdout).into_owned()))
}

/// Whether `ancestor` is `descendant` or in its history. An object the
/// checkout does not hold is not contained.
pub fn contains_commit(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, OrbitError> {
    crate::executor::automation::vcs::git::is_ancestor(
        process_env,
        workspace_path,
        ancestor,
        descendant,
    )
}

/// Publish a held candidate `commit` on `origin` as
/// `orbit-evidence/<branch>`, where `<branch>` is the worktree's current
/// branch, and return that ref. The candidate otherwise exists only in this
/// worktree, and another machine fetches it from `origin` to run a named check
/// at it. The ref is apart from the delivery branch, so a later delivery of
/// the task pushes its own history unhindered, and the task's next hold
/// replaces it.
pub fn publish_held_candidate(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    commit: &str,
) -> Result<String, OrbitError> {
    let branch = git_output(
        process_env,
        workspace_path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?
    .trim()
    .to_string();
    if branch.is_empty() || branch.starts_with('-') {
        return Err(OrbitError::Execution(
            "the worktree is not on a named branch".to_string(),
        ));
    }
    let target = format!("refs/heads/orbit-evidence/{branch}");
    git_success(
        process_env,
        workspace_path,
        &["push", "--quiet", "origin", &format!("+{commit}:{target}")],
    )?;
    Ok(target)
}

/// Preserve a claimed evidence hold at the same durable ref as a failed leaf.
/// A refused push still names the local candidate and its diagnostic.
pub fn carry_evidence_candidate<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    commit: &str,
    task_id: &str,
    run_id: &str,
    published_sha: Option<String>,
) -> Result<orbit_types::workflow::ReviewEvidenceCandidateCarry, OrbitError> {
    let branch = git_output(
        &host.run_settings().execution.delivery,
        workspace_path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    let carried =
        super::claim::carry_to_durable_ref(host, workspace_path, &branch, commit, task_id, run_id);
    Ok(orbit_types::workflow::ReviewEvidenceCandidateCarry {
        branch,
        published_sha,
        durable_ref: carried.as_ref().ok().cloned(),
        carry_failure: carried.err(),
    })
}

/// [ORB-14450] The stable patch id of the whole change from `base` to
/// `head`, taken as one diff so a squash or a rebase of the same change
/// yields the same id; `None` when the range changes nothing.
pub fn patch_id(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base: &str,
    head: &str,
) -> Result<Option<String>, OrbitError> {
    let run = |args: &[&str], stdin: Option<&[u8]>| {
        let outcome = git_run_bytes(process_env, workspace_path, args, stdin)?;
        if outcome.timed_out {
            return Err(git_timeout_error(
                workspace_path,
                args,
                outcome.timeout_ms,
                &outcome.stderr,
            ));
        }
        if !outcome.success {
            return Err(git_failure_error(
                workspace_path,
                args,
                outcome.exit_code,
                &outcome.stderr,
            ));
        }
        Ok(outcome.stdout)
    };
    let diff = run(
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--full-index",
            "--binary",
            "--end-of-options",
            base,
            head,
        ],
        None,
    )?;
    if diff.is_empty() {
        return Ok(None);
    }
    let id = run(&["patch-id", "--stable"], Some(&diff))?;
    Ok(String::from_utf8_lossy(&id)
        .split_whitespace()
        .next()
        .map(ToOwned::to_owned))
}

/// Fetch the landed commit from `origin` so it can be read locally. A
/// failure is reported, never masked: an unreadable landing is uncovered.
pub fn fetch_landed_commit(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    landed_commit: &str,
) -> Result<(), OrbitError> {
    if revision(process_env, workspace_path, landed_commit).is_ok() {
        return Ok(());
    }
    git_success(
        process_env,
        workspace_path,
        &[
            "fetch",
            "--quiet",
            "--end-of-options",
            "origin",
            landed_commit,
        ],
    )
}

/// Read the landing span for a certificate with `candidate_commit_count`
/// commits: a fast-forward keeps the candidate commit, a merge commit has
/// two parents, replayed commits sit on the reviewed base tree, and anything
/// else is one squash commit on its first parent.
pub fn landed_candidate_facts(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    landed: &SourceRevision,
    candidate_commit: &str,
    candidate_base_tree: &str,
    candidate_commit_count: usize,
) -> Result<LandedFacts, OrbitError> {
    let parents = git_output(
        process_env,
        workspace_path,
        &["rev-list", "--parents", "-n", "1", &landed.commit],
    )?
    .split_whitespace()
    .count()
    .saturating_sub(1);
    let is_candidate_commit = landed.commit == candidate_commit;
    let replayed = candidate_commit_count.max(1);
    let base_after_span = format!("{}~{replayed}", landed.commit);
    let span_base = revision(process_env, workspace_path, &base_after_span).ok();
    let replayed_on_reviewed_base = (is_candidate_commit || (parents <= 1 && replayed > 1))
        && span_base
            .as_ref()
            .is_some_and(|base| base.tree == candidate_base_tree);
    let (base_at_landing, span_commits) = if replayed_on_reviewed_base {
        (
            span_base.ok_or_else(|| {
                OrbitError::Execution("landing span base vanished while reading it".into())
            })?,
            replayed,
        )
    } else {
        (
            revision(process_env, workspace_path, &format!("{}^1", landed.commit))?,
            1,
        )
    };
    Ok(LandedFacts {
        base_at_landing,
        is_candidate_commit,
        parents,
        span_commits,
    })
}

/// Run one required validation command in `workspace_path` with the shared
/// validation runner: the same shell, environment, timeout and failure
/// classification as delivery validation.
pub fn run_required_validation<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    command: &str,
) -> Result<RequiredValidationRun, OrbitError> {
    let run = super::required::command::run_required_command(
        host,
        workspace_path,
        command,
        None,
        super::required::command::VALIDATION_TIMEOUT_MS,
    )?;
    let failure_kind = run.failure_kind();
    let environment = run.environment_record();
    Ok(RequiredValidationRun {
        command: run.command,
        passed: run.passed,
        exit_code: run.exit_code,
        timed_out: run.timed_out,
        failure_kind,
        output: run.output,
        environment,
    })
}
